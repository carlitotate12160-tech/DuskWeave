//! Protocol framing/bounds, UnixStream handshake, mountinfo, PID/ns failure integrity, and spawn cleanup.

use super::super::super::input::{DeployEnv, DeployError, DeployStatus};
use super::super::super::process::CommandWindow;
use super::super::context::{drive_spawned_context, verify_peer_credentials};
use super::super::custody::{HostFileIdentity, HostSnapshot};
use super::super::evidence::BridgePins;
use super::super::namespace::{
    dispose_namespace_processes, find_pids_in_mnt_ns, parse_proc_stat_start_ticks, pid_ns_match,
    validate_mnt_ns_id, verify_all_private_propagation, verify_no_mount_at_target,
    verify_readonly_private_bind,
};
use super::super::protocol::{
    BRIDGE_CONTROL_VERSION, BridgeCase, ControlFrame, ControlPayload, MAX_CONTROL_FRAME_BYTES,
    drive_parent_handshake, encode_frame, expect_channel_eof, read_frame, validate_child_run,
    write_frame,
};
use rustix::net::UCred;
use rustix::process::{Gid, Pid, Uid, test_kill_process};
use std::collections::BTreeMap;
use std::fs;
use std::io::Cursor;
use std::net::Shutdown;
use std::os::unix::fs::symlink;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use uuid::Uuid;

const OP_ID: &str = "22222222-3333-4444-8555-666666666666";
const PARENT_NS: &str = "mnt:[4026531841]";
const CHILD_NS: &str = "mnt:[4026532632]";

fn sample_pins() -> BridgePins {
    BridgePins {
        commit: "1".repeat(40),
        tree: "2".repeat(40),
        sha256: "3".repeat(64),
    }
}

fn sample_run(case: BridgeCase) -> ControlFrame {
    ControlFrame::new(
        OP_ID,
        case,
        ControlPayload::Run {
            prep_sha: "a".repeat(64),
            bridge_pins: sample_pins(),
            parent_ns: PARENT_NS.into(),
        },
    )
}

fn mk_tmp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "dw_cb_ctx_{tag}_{}_{}",
        std::process::id(),
        Uuid::new_v4()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn protocol_frames_measure_exact_bytes_and_reject_overflow_or_malformed() {
    let frames = [
        sample_run(BridgeCase::Positive),
        ControlFrame::new(
            OP_ID,
            BridgeCase::Positive,
            ControlPayload::ViewReady {
                child_ns: CHILD_NS.into(),
                manifest_sha: "b".repeat(64),
                ro: true,
                private: true,
            },
        ),
        ControlFrame::new(
            OP_ID,
            BridgeCase::Positive,
            ControlPayload::Proceed {
                host_unchanged: true,
            },
        ),
        ControlFrame::new(
            OP_ID,
            BridgeCase::Positive,
            ControlPayload::Result {
                disposition: "positive_missing_database_url_file".into(),
                exit_code: 1,
                pid: 4242,
                ticks: 99_999,
            },
        ),
    ];
    for f in &frames {
        let encoded = encode_frame(f).unwrap();
        let body_len = encoded.len() - 4;
        assert!(body_len <= MAX_CONTROL_FRAME_BYTES);
        assert!(body_len < 1_024, "unexpected frame size {body_len}");
        let mut cur = Cursor::new(encoded);
        assert_eq!(read_frame(&mut cur).unwrap(), *f);
        expect_channel_eof(&mut cur).unwrap();
    }

    let huge = ControlFrame::new(
        OP_ID,
        BridgeCase::Positive,
        ControlPayload::Result {
            disposition: "x".repeat(MAX_CONTROL_FRAME_BYTES + 16),
            exit_code: 1,
            pid: 1,
            ticks: 1,
        },
    );
    assert_eq!(
        encode_frame(&huge).unwrap_err().reason,
        "control_frame_exceeds_limit"
    );

    let zero_hdr = 0u32.to_be_bytes();
    assert_eq!(
        read_frame(&mut Cursor::new(&zero_hdr)).unwrap_err().reason,
        "control_frame_length_invalid"
    );
    let over_hdr = ((MAX_CONTROL_FRAME_BYTES + 1) as u32).to_be_bytes();
    assert_eq!(
        read_frame(&mut Cursor::new(&over_hdr)).unwrap_err().reason,
        "control_frame_length_invalid"
    );
    let mut bad_utf8 = (2u32.to_be_bytes()).to_vec();
    bad_utf8.extend_from_slice(&[0xff, 0xfe]);
    assert_eq!(
        read_frame(&mut Cursor::new(&bad_utf8)).unwrap_err().reason,
        "control_frame_non_utf8"
    );
    assert_eq!(
        expect_channel_eof(&mut Cursor::new(b"x"))
            .unwrap_err()
            .reason,
        "control_channel_extra_frame"
    );

    assert!(validate_child_run(sample_run(BridgeCase::Positive)).is_ok());
    let mut swap = sample_run(BridgeCase::Positive);
    if let ControlPayload::Run {
        ref mut bridge_pins,
        ..
    } = swap.payload
    {
        bridge_pins.tree = bridge_pins.commit.clone();
    }
    assert_eq!(
        validate_child_run(swap).unwrap_err().reason,
        "child_run_frame_invalid"
    );
}

#[test]
fn parent_handshake_happy_and_rejection_paths_over_real_unix_socketpair() {
    let exp_sha = "c".repeat(64);
    let run = sample_run(BridgeCase::Positive);

    // 1. Happy path with concurrent verify_host callback.
    let (mut p, mut c) = UnixStream::pair().unwrap();
    let exp_clone = exp_sha.clone();
    let child_t = thread::spawn(move || {
        let got = read_frame(&mut c).unwrap();
        assert_eq!(got.version, BRIDGE_CONTROL_VERSION);
        write_frame(
            &mut c,
            &ControlFrame::new(
                OP_ID,
                BridgeCase::Positive,
                ControlPayload::ViewReady {
                    child_ns: CHILD_NS.into(),
                    manifest_sha: exp_clone,
                    ro: true,
                    private: true,
                },
            ),
        )
        .unwrap();
        let go = read_frame(&mut c).unwrap();
        assert!(matches!(
            go.payload,
            ControlPayload::Proceed {
                host_unchanged: true
            }
        ));
        write_frame(
            &mut c,
            &ControlFrame::new(
                OP_ID,
                BridgeCase::Positive,
                ControlPayload::Result {
                    disposition: "positive_missing_database_url_file".into(),
                    exit_code: 1,
                    pid: 100,
                    ticks: 555,
                },
            ),
        )
        .unwrap();
        let _ = c.shutdown(Shutdown::Write);
    });
    let mut checked = false;
    let ev = drive_parent_handshake(&mut p, &run, &exp_sha, 1036, |ns| {
        assert_eq!(ns, CHILD_NS);
        checked = true;
        Ok(())
    })
    .unwrap();
    child_t.join().unwrap();
    assert!(checked);
    assert_eq!(ev.child_mnt_ns.as_deref(), Some(CHILD_NS));
    assert!(ev.isolated_private_ro_verified);

    // 2. Concurrent host-check failure aborts BEFORE sending PROCEED.
    let (mut p2, mut c2) = UnixStream::pair().unwrap();
    let exp2 = exp_sha.clone();
    let t2 = thread::spawn(move || {
        let _ = read_frame(&mut c2).unwrap();
        write_frame(
            &mut c2,
            &ControlFrame::new(
                OP_ID,
                BridgeCase::Positive,
                ControlPayload::ViewReady {
                    child_ns: CHILD_NS.into(),
                    manifest_sha: exp2,
                    ro: true,
                    private: true,
                },
            ),
        )
        .unwrap();
        assert!(read_frame(&mut c2).is_err(), "parent must not send PROCEED");
    });
    let err = drive_parent_handshake(&mut p2, &run, &exp_sha, 1036, |_| {
        Err(DeployError::unknown("host_drift"))
    })
    .unwrap_err();
    drop(p2);
    t2.join().unwrap();
    assert_eq!(
        (err.status, err.reason.as_str()),
        (DeployStatus::Unknown, "host_drift")
    );

    // 3. Same namespace or ro=false or trailing frame rejected.
    let (mut p3, mut c3) = UnixStream::pair().unwrap();
    let exp3 = exp_sha.clone();
    let t3 = thread::spawn(move || {
        let _ = read_frame(&mut c3).unwrap();
        write_frame(
            &mut c3,
            &ControlFrame::new(
                OP_ID,
                BridgeCase::Positive,
                ControlPayload::ViewReady {
                    child_ns: PARENT_NS.into(),
                    manifest_sha: exp3,
                    ro: true,
                    private: true,
                },
            ),
        )
        .unwrap();
    });
    assert_eq!(
        drive_parent_handshake(&mut p3, &run, &exp_sha, 1036, |_| Ok(()))
            .unwrap_err()
            .reason,
        "control_view_ready_invalid"
    );
    t3.join().unwrap();

    // 4. Peer credential verification.
    let ppid = Pid::from_raw(777);
    let ok_cred = UCred {
        pid: ppid.unwrap(),
        uid: Uid::from_raw(0),
        gid: Gid::from_raw(0),
    };
    assert!(verify_peer_credentials(ok_cred, ppid).is_ok());
    let non_root = UCred {
        pid: ppid.unwrap(),
        uid: Uid::from_raw(1000),
        gid: Gid::from_raw(1000),
    };
    assert!(verify_peer_credentials(non_root, ppid).is_err());
    assert!(verify_peer_credentials(ok_cred, Pid::from_raw(778)).is_err());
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
fn pid_ns_match_and_disposal_never_mask_unreadable_or_malformed_start_ticks() {
    let proc_dir = mk_tmp("proc_fail");

    // 1. Live matching namespace + valid stat.
    let p1 = proc_dir.join("111");
    fs::create_dir_all(p1.join("ns")).unwrap();
    symlink(CHILD_NS, p1.join("ns/mnt")).unwrap();
    fs::write(
        p1.join("stat"),
        "111 (core) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 424242 19\n",
    )
    .unwrap();
    assert_eq!(
        pid_ns_match(&proc_dir, 111, CHILD_NS).unwrap(),
        Some((111, 424_242))
    );
    assert_eq!(
        find_pids_in_mnt_ns(&proc_dir, CHILD_NS, Some(111)).unwrap(),
        vec![]
    );
    assert_eq!(
        find_pids_in_mnt_ns(&proc_dir, CHILD_NS, None).unwrap(),
        vec![(111, 424_242)]
    );

    // 2. Positively vanished PID dir -> Ok(None).
    assert_eq!(pid_ns_match(&proc_dir, 999_999, CHILD_NS).unwrap(), None);

    // 3. Matching namespace + malformed stat -> UNKNOWN (never Ok(None)!).
    let p2 = proc_dir.join("222");
    fs::create_dir_all(p2.join("ns")).unwrap();
    symlink(CHILD_NS, p2.join("ns/mnt")).unwrap();
    fs::write(p2.join("stat"), "222 (bad) S truncated").unwrap();
    let bad_err = pid_ns_match(&proc_dir, 222, CHILD_NS).unwrap_err();
    assert_eq!(bad_err.status, DeployStatus::Unknown);

    // 4. Matching namespace + missing stat while pid dir exists -> UNKNOWN (never Ok(None)!).
    let p3 = proc_dir.join("333");
    fs::create_dir_all(p3.join("ns")).unwrap();
    symlink(CHILD_NS, p3.join("ns/mnt")).unwrap();
    let miss_err = pid_ns_match(&proc_dir, 333, CHILD_NS).unwrap_err();
    assert_eq!(miss_err.status, DeployStatus::Unknown);

    // 5. Disposal reinspection error propagates UNKNOWN.
    let disp_err = dispose_namespace_processes(
        &proc_dir,
        CHILD_NS,
        Some(111),
        Instant::now() + Duration::from_millis(80),
    )
    .unwrap_err();
    assert_eq!(disp_err.status, DeployStatus::Unknown);

    // 6. Persistent fake ns entry (non-existent PID 999999999 -> ESRCH) expires as unresolved UNKNOWN.
    let proc2 = mk_tmp("proc_unres");
    let p4 = proc2.join("999999999");
    fs::create_dir_all(p4.join("ns")).unwrap();
    symlink(CHILD_NS, p4.join("ns/mnt")).unwrap();
    fs::write(
        p4.join("stat"),
        "999999999 (stub) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 777 19\n",
    )
    .unwrap();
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

fn dummy_snap() -> HostSnapshot {
    HostSnapshot {
        boot_id: Uuid::new_v4(),
        parent_mnt_ns: PARENT_NS.into(),
        active_manifest: HostFileIdentity {
            sha256: "d".repeat(64),
            meta: (1, 2, 3, 0o400, 0, 0, 1),
        },
        preparation_hashes: BTreeMap::new(),
        installed_hashes: BTreeMap::new(),
        descriptor_sha256: "e".repeat(64),
    }
}

fn spawn_sh(script: &str, stdin: Stdio) -> std::process::Child {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", script])
        .process_group(0)
        .stdin(stdin)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.spawn().expect("spawn sh")
}

#[test]
fn spawn_followed_by_start_ticks_inspection_error_still_reaps_child() {
    let mut child = spawn_sh("sleep 30", Stdio::null());
    let pid = Pid::from_raw(child.id() as i32).unwrap();
    let (ps, _cs) = UnixStream::pair().unwrap();
    let win =
        CommandWindow::from_durations(Duration::from_secs(2), Duration::from_millis(500)).unwrap();
    let err = drive_spawned_context(
        &mut child,
        ps,
        &DeployEnv::production(),
        &dummy_snap(),
        &sample_run(BridgeCase::Positive),
        &"f".repeat(64),
        1036,
        win,
        |_, _| Err(DeployError::unknown("injected_start_ticks_error")),
    )
    .unwrap_err();
    assert_eq!(
        (err.status, err.reason.as_str()),
        (DeployStatus::Unknown, "injected_start_ticks_error")
    );
    assert!(matches!(
        test_kill_process(pid),
        Err(rustix::io::Errno::SRCH)
    ));
}

#[test]
fn early_child_exit_reports_eof_fast_without_waiting_socket_timeout() {
    let (ps, cs) = UnixStream::pair().unwrap();
    ps.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    ps.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut child = spawn_sh("exit 1", Stdio::from(std::os::fd::OwnedFd::from(cs)));
    let t0 = Instant::now();
    let win =
        CommandWindow::from_durations(Duration::from_secs(5), Duration::from_millis(500)).unwrap();
    let err = drive_spawned_context(
        &mut child,
        ps,
        &DeployEnv::production(),
        &dummy_snap(),
        &sample_run(BridgeCase::Positive),
        &"f".repeat(64),
        1036,
        win,
        |_, _| Ok(42),
    )
    .unwrap_err();
    assert_eq!(err.status, DeployStatus::Unknown);
    assert!(t0.elapsed() < Duration::from_secs(2));
}
