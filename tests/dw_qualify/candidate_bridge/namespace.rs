//! Mountinfo, pinned mount-namespace custody, pidfd signaling, and disposal deadline tests.

use super::super::super::input::{DRes, DeployError, DeployStatus};
use super::super::tests::fixture::create_ns_link;
use super::{
    OsPidfdSignaler, PidSignaler, dispose_namespace_processes, dispose_namespace_processes_with,
    find_pids_in_mnt_ns, kill_verified_ns_pid_with, parse_proc_stat_start_ticks, pid_ns_match,
    pin_child_mnt_ns, read_pid_start_ticks, validate_mnt_ns_id, verify_all_private_propagation,
    verify_no_mount_at_target, verify_readonly_private_bind,
};
use std::fs;
use std::os::unix::fs::symlink;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use uuid::Uuid;

const CHILD_NS: &str = "mnt:[4026532632]";

fn mk_tmp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "dw_cb_ns_{tag}_{}_{}",
        std::process::id(),
        Uuid::new_v4()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_fake_pid(proc_dir: &Path, pid: u32, ns: &str, ticks: u64) {
    let p = proc_dir.join(pid.to_string());
    fs::create_dir_all(p.join("ns")).unwrap();
    let link = p.join("ns/mnt");
    let _ = fs::remove_file(&link);
    symlink(ns, &link).unwrap();
    fs::write(
        p.join("stat"),
        format!("{pid} (core) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 {ticks} 19\n"),
    )
    .unwrap();
}

#[test]
fn mountinfo_and_proc_stat_parsers_fail_closed() {
    let priv_mi = "29 1 8:1 / / rw,relatime - ext4 /dev/sda1 rw\n\
                   99 29 8:1 /srv/cand /etc/duskweave/m1/deployment.json ro,nosuid - ext4 /dev/sda1 rw\n";
    assert!(verify_all_private_propagation(priv_mi).is_ok());
    assert!(verify_readonly_private_bind(priv_mi, "/etc/duskweave/m1/deployment.json").is_ok());
    assert!(verify_no_mount_at_target(priv_mi, "/etc/duskweave/m1/deployment.json").is_err());
    assert!(
        verify_no_mount_at_target(
            "29 1 8:1 / / rw - ext4 /dev/sda1 rw\n",
            "/etc/duskweave/m1/deployment.json"
        )
        .is_ok()
    );

    let shared_mi = "29 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw\n";
    assert_eq!(
        verify_all_private_propagation(shared_mi)
            .unwrap_err()
            .reason,
        "mount_propagation_not_private"
    );
    let rw_bind = "29 1 8:1 / / rw - ext4 /dev/sda1 rw\n\
                   99 29 8:1 /srv/cand /etc/duskweave/m1/deployment.json rw - ext4 /dev/sda1 rw\n";
    assert_eq!(
        verify_readonly_private_bind(rw_bind, "/etc/duskweave/m1/deployment.json")
            .unwrap_err()
            .reason,
        "bind_mount_not_readonly_private"
    );

    assert!(validate_mnt_ns_id(CHILD_NS).is_ok());
    assert!(validate_mnt_ns_id("mnt:[abc]").is_err());
    assert!(validate_mnt_ns_id(&format!("mnt:[{}]", "1".repeat(80))).is_err());

    let stat = "123 (dw ) worker) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 987654 19";
    assert_eq!(parse_proc_stat_start_ticks(stat).unwrap(), 987_654);
    assert!(parse_proc_stat_start_ticks("123 (short) S 1 2").is_err());
}

#[test]
fn pin_child_mnt_ns_correlates_inode_and_rejects_parent_or_forged_ns() {
    let proc_dir = mk_tmp("pin_ns");
    let (parent_ns, _) = create_ns_link(&proc_dir.join("self/ns"));
    let (child_ns, _) = create_ns_link(&proc_dir.join("555/ns"));
    fs::write(
        proc_dir.join("555/stat"),
        "555 (child) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 12345 19\n",
    )
    .unwrap();

    let pinned = pin_child_mnt_ns(&proc_dir, 555, 12345, &child_ns, &parent_ns).unwrap();
    assert_eq!(pinned.ns_id(), child_ns);
    drop(pinned);

    // Rejects parent's own namespace.
    assert_eq!(
        pin_child_mnt_ns(&proc_dir, 555, 12345, &parent_ns, &parent_ns)
            .err()
            .unwrap()
            .reason,
        "child_mnt_ns_custody_mismatch"
    );
    // Rejects wrong start ticks.
    assert_eq!(
        pin_child_mnt_ns(&proc_dir, 555, 99999, &child_ns, &parent_ns)
            .err()
            .unwrap()
            .reason,
        "child_mnt_ns_custody_mismatch"
    );
    // Rejects forged symlink whose readlink inode != fstat inode.
    fs::create_dir_all(proc_dir.join("556/ns")).unwrap();
    fs::write(proc_dir.join("556/ns/mnt:[1]"), b"").unwrap();
    symlink("mnt:[1]", proc_dir.join("556/ns/mnt")).unwrap();
    fs::write(
        proc_dir.join("556/stat"),
        "556 (fake) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 12345 19\n",
    )
    .unwrap();
    assert_eq!(
        pin_child_mnt_ns(&proc_dir, 556, 12345, "mnt:[1]", &parent_ns)
            .err()
            .unwrap()
            .reason,
        "child_mnt_ns_custody_mismatch"
    );
    let _ = fs::remove_dir_all(&proc_dir);
}

#[test]
fn pid_ns_match_and_disposal_preserve_fail_closed_unknown_limits() {
    let proc_dir = mk_tmp("proc_fail");
    let dl = Instant::now() + Duration::from_secs(2);

    write_fake_pid(&proc_dir, 111, CHILD_NS, 424_242);
    assert_eq!(
        pid_ns_match(&proc_dir, 111, CHILD_NS).unwrap(),
        Some((111, 424_242))
    );
    assert_eq!(
        find_pids_in_mnt_ns(&proc_dir, CHILD_NS, Some(111), dl).unwrap(),
        vec![]
    );
    assert_eq!(
        find_pids_in_mnt_ns(&proc_dir, CHILD_NS, None, dl).unwrap(),
        vec![(111, 424_242)]
    );

    // Confirmed vanished PID dir -> benign Ok(None).
    assert_eq!(pid_ns_match(&proc_dir, 999_999, CHILD_NS).unwrap(), None);

    // Matching namespace + malformed stat -> UNKNOWN.
    let p2 = proc_dir.join("222");
    fs::create_dir_all(p2.join("ns")).unwrap();
    symlink(CHILD_NS, p2.join("ns/mnt")).unwrap();
    fs::write(p2.join("stat"), "222 (bad) S truncated").unwrap();
    assert_eq!(
        pid_ns_match(&proc_dir, 222, CHILD_NS).unwrap_err().status,
        DeployStatus::Unknown
    );

    // Present PID dir + missing ns/mnt (retained 4817693176 fail-closed limit) -> UNKNOWN.
    fs::create_dir_all(proc_dir.join("333")).unwrap();
    assert_eq!(
        pid_ns_match(&proc_dir, 333, CHILD_NS).unwrap_err().status,
        DeployStatus::Unknown
    );

    // Persistent non-existent PID entry (pidfd_open -> ESRCH) expires as unresolved UNKNOWN.
    let proc2 = mk_tmp("proc_unres");
    write_fake_pid(&proc2, 999_999_999, CHILD_NS, 777);
    let unres = dispose_namespace_processes(
        &proc2,
        CHILD_NS,
        None,
        Instant::now() + Duration::from_millis(40),
    )
    .unwrap_err();
    assert_eq!(
        (unres.status, unres.reason.as_str()),
        (
            DeployStatus::Unknown,
            "context_namespace_disposal_unresolved"
        )
    );

    let _ = fs::remove_dir_all(&proc_dir);
    let _ = fs::remove_dir_all(&proc2);
}

type OpenMutateHook = Box<dyn FnMut(&Path, u32)>;

struct MutatingSignaler {
    proc_dir: PathBuf,
    mutate_on_open: OpenMutateHook,
    fail_open: bool,
    opened: Vec<u32>,
    signaled: Vec<u32>,
}

impl PidSignaler for MutatingSignaler {
    type Handle = u32;

    fn open_handle(&mut self, pid: u32) -> DRes<Option<u32>> {
        self.opened.push(pid);
        if self.fail_open {
            return Err(DeployError::unknown("context_pidfd_open_failed"));
        }
        (self.mutate_on_open)(&self.proc_dir, pid);
        Ok(Some(pid))
    }

    fn send_kill(&mut self, handle: &u32) -> DRes<()> {
        self.signaled.push(*handle);
        Ok(())
    }
}

#[test]
fn pidfd_identity_change_and_open_failure_never_signal_replacement_or_fallback() {
    let proc_dir = mk_tmp("pidfd_race");
    write_fake_pid(&proc_dir, 404, CHILD_NS, 1000);
    let dl = Instant::now() + Duration::from_secs(2);

    // 1. Start ticks change after open_handle -> zero signals sent.
    let mut sig1 = MutatingSignaler {
        proc_dir: proc_dir.clone(),
        mutate_on_open: Box::new(|d, p| write_fake_pid(d, p, CHILD_NS, 2000)),
        fail_open: false,
        opened: Vec::new(),
        signaled: Vec::new(),
    };
    kill_verified_ns_pid_with(&proc_dir, CHILD_NS, 404, 1000, dl, &mut sig1).unwrap();
    assert_eq!(sig1.opened, vec![404]);
    assert!(
        sig1.signaled.is_empty(),
        "replacement process must not be signaled"
    );

    // 2. Namespace change after open_handle -> zero signals sent.
    let mut sig2 = MutatingSignaler {
        proc_dir: proc_dir.clone(),
        mutate_on_open: Box::new(|d, p| write_fake_pid(d, p, "mnt:[1111111111]", 2000)),
        fail_open: false,
        opened: Vec::new(),
        signaled: Vec::new(),
    };
    kill_verified_ns_pid_with(&proc_dir, CHILD_NS, 404, 2000, dl, &mut sig2).unwrap();
    assert_eq!(sig2.opened, vec![404]);
    assert!(sig2.signaled.is_empty());

    // 3. Unsupported pidfd_open fails UNKNOWN with zero numeric fallback.
    write_fake_pid(&proc_dir, 405, CHILD_NS, 3000);
    let mut sig3 = MutatingSignaler {
        proc_dir: proc_dir.clone(),
        mutate_on_open: Box::new(|_, _| {}),
        fail_open: true,
        opened: Vec::new(),
        signaled: Vec::new(),
    };
    let err =
        dispose_namespace_processes_with(&proc_dir, CHILD_NS, None, dl, &mut sig3).unwrap_err();
    assert_eq!(
        (err.status, err.reason.as_str()),
        (DeployStatus::Unknown, "context_pidfd_open_failed")
    );
    assert!(sig3.signaled.is_empty());

    let _ = fs::remove_dir_all(&proc_dir);
}

#[test]
fn real_owned_child_pidfd_adapter_signals_exact_process_and_honors_deadlines() {
    let proc_dir = mk_tmp("pidfd_real");
    let mut child = Command::new("/bin/sh")
        .args(["-c", "sleep 30"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn owned sleep child");
    let pid = child.id();
    let ticks = read_pid_start_ticks(Path::new("/proc"), pid).unwrap();
    write_fake_pid(&proc_dir, pid, CHILD_NS, ticks);

    let mut os_sig = OsPidfdSignaler;
    let dl = Instant::now() + Duration::from_secs(2);
    kill_verified_ns_pid_with(&proc_dir, CHILD_NS, pid, ticks, dl, &mut os_sig).unwrap();
    let status = child.wait().expect("reap owned child");
    assert_eq!(status.signal(), Some(9), "owned child must die by SIGKILL");

    // Expired deadline stops before success AND before signaling.
    let expired = Instant::now() - Duration::from_millis(5);
    let empty_proc = mk_tmp("proc_expired");
    let e_empty = dispose_namespace_processes(&empty_proc, CHILD_NS, None, expired).unwrap_err();
    assert_eq!(
        (e_empty.status, e_empty.reason.as_str()),
        (
            DeployStatus::Unknown,
            "context_namespace_disposal_unresolved"
        )
    );

    let mut sig_exp = MutatingSignaler {
        proc_dir: proc_dir.clone(),
        mutate_on_open: Box::new(|_, _| {}),
        fail_open: false,
        opened: Vec::new(),
        signaled: Vec::new(),
    };
    let e_sig = dispose_namespace_processes_with(&proc_dir, CHILD_NS, None, expired, &mut sig_exp)
        .unwrap_err();
    assert_eq!(e_sig.reason, "context_namespace_disposal_unresolved");
    assert!(sig_exp.opened.is_empty() && sig_exp.signaled.is_empty());

    let _ = fs::remove_dir_all(&proc_dir);
    let _ = fs::remove_dir_all(&empty_proc);
}
