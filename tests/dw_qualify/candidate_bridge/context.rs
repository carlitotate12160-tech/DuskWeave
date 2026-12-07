//! Parent context spawn, verified namespace custody, pre-VIEW_READY cleanup, and early-EOF tests.

use super::super::super::input::{DeployEnv, DeployError, DeployStatus, system_now_ms};
use super::super::super::process::{CommandWindow, OperationBudget};
use super::super::context::{
    drive_spawned_context, run_private_context, spawn_command_with_socket,
};
use super::super::custody::observe_active_manifest_identity;
use super::super::evidence::BridgePins;
use super::super::namespace::read_pid_start_ticks;
use super::super::protocol::{
    BridgeCase, ControlFrame, ControlPayload, DeadlineSocket, encode_frame, read_frame, write_frame,
};
use super::fixture::{BridgeFixture, create_ns_link, link_pid_to_ns};
use rustix::process::{Pid, geteuid, test_kill_process};
use std::fs;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const OP_ID: &str = "22222222-3333-4444-8555-666666666666";

fn sample_run(parent_ns: &str) -> ControlFrame {
    ControlFrame::new(
        OP_ID,
        BridgeCase::Positive,
        ControlPayload::Run {
            prep_sha: "a".repeat(64),
            bridge_pins: BridgePins {
                commit: "1".repeat(40),
                tree: "2".repeat(40),
                sha256: "3".repeat(64),
            },
            parent_ns: parent_ns.into(),
        },
    )
}

fn spawn_sleep_child() -> Child {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "sleep 30"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.spawn().expect("spawn sleep child")
}

fn write_proc_pid(proc_root: &Path, pid: u32, ns_id: &str, backing: &Path, ticks: u64) {
    let pdir = proc_root.join(pid.to_string());
    link_pid_to_ns(&pdir.join("ns"), ns_id, backing);
    fs::write(
        pdir.join("stat"),
        format!("{pid} (ctx) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 {ticks} 19\n"),
    )
    .unwrap();
}

fn prepare_context_fx(tag: &str) -> (BridgeFixture, String, PathBuf) {
    let now = system_now_ms().unwrap();
    let fx = BridgeFixture::create(tag, now - 10_000, now + 60_000);
    let (child_ns, backing) = create_ns_link(&fx.root.join("ns_store"));
    (fx, child_ns, backing)
}

#[test]
fn drive_spawned_context_happy_path_pins_namespace_verifies_host_and_cleans_up() {
    let (fx, child_ns, backing) = prepare_context_fx("ctx_ok");
    let mut snap = fx.dummy_snap();
    snap.active_manifest = observe_active_manifest_identity(&fx.env).unwrap();
    let mut child = spawn_sleep_child();
    let pid = child.id();
    let ticks = read_pid_start_ticks(Path::new("/proc"), pid).unwrap();
    write_proc_pid(&fx.env.proc_root, pid, &child_ns, &backing, ticks);

    let (ps, mut cs) = UnixStream::pair().unwrap();
    let exp_sha = "f".repeat(64);
    let (cns_t, sha_t, pdir_t) = (
        child_ns.clone(),
        exp_sha.clone(),
        fx.env.proc_root.join(pid.to_string()),
    );
    let peer = thread::spawn(move || {
        let mut io = DeadlineSocket::new(&mut cs, Instant::now() + Duration::from_secs(3));
        let _ = read_frame(&mut io).unwrap();
        let nr = ControlPayload::NamespaceReady {
            child_ns: cns_t.clone(),
        };
        write_frame(&mut io, &ControlFrame::new(OP_ID, BridgeCase::Positive, nr)).unwrap();
        let ack = read_frame(&mut io).unwrap();
        assert!(matches!(ack.payload, ControlPayload::NamespaceAck { .. }));
        let vr = ControlPayload::ViewReady {
            child_ns: cns_t,
            manifest_sha: sha_t,
            ro: true,
            private: true,
        };
        write_frame(&mut io, &ControlFrame::new(OP_ID, BridgeCase::Positive, vr)).unwrap();
        let go = read_frame(&mut io).unwrap();
        assert!(matches!(
            go.payload,
            ControlPayload::Proceed {
                host_unchanged: true
            }
        ));
        let res = ControlPayload::Result {
            disposition: "positive_missing_database_url_file".into(),
            exit_code: 1,
            pid,
            ticks,
        };
        write_frame(
            &mut io,
            &ControlFrame::new(OP_ID, BridgeCase::Positive, res),
        )
        .unwrap();
        let _ = cs.shutdown(Shutdown::Write);
        // Simulate kernel clearing child's /proc/<pid> after exit.
        let _ = fs::remove_dir_all(&pdir_t);
    });

    let win =
        CommandWindow::from_durations(Duration::from_secs(3), Duration::from_millis(500)).unwrap();
    let ev = drive_spawned_context(
        &mut child,
        ps,
        &fx.env,
        &snap,
        &sample_run(&fx.parent_ns),
        &exp_sha,
        1036,
        win,
        read_pid_start_ticks,
    )
    .expect("happy spawned context");
    peer.join().unwrap();
    assert_eq!(ev.child_mnt_ns.as_deref(), Some(child_ns.as_str()));
    assert!(ev.isolated_private_ro_verified);
    assert!(matches!(
        test_kill_process(Pid::from_raw(pid as i32).unwrap()),
        Err(rustix::io::Errno::SRCH)
    ));
}

#[test]
fn failure_after_namespace_ack_before_view_ready_disposes_only_verified_namespace() {
    let (fx, child_ns, backing) = prepare_context_fx("ctx_pre_vr");
    let snap = fx.dummy_snap();
    let mut child = spawn_sleep_child();
    let mut unrelated = spawn_sleep_child();
    let (pid, un_pid) = (child.id(), unrelated.id());
    let ticks = read_pid_start_ticks(Path::new("/proc"), pid).unwrap();
    let un_ticks = read_pid_start_ticks(Path::new("/proc"), un_pid).unwrap();
    write_proc_pid(&fx.env.proc_root, pid, &child_ns, &backing, ticks);
    // Unrelated child is in parent namespace — MUST stay untouched.
    let p_backing = fx.env.proc_root.join("self/ns").join(&fx.parent_ns);
    write_proc_pid(
        &fx.env.proc_root,
        un_pid,
        &fx.parent_ns,
        &p_backing,
        un_ticks,
    );
    // Persistent unresolved entry in verified child namespace proves disposal runs after ACK!
    write_proc_pid(&fx.env.proc_root, 999_999_999, &child_ns, &backing, 888);

    let (ps, mut cs) = UnixStream::pair().unwrap();
    let cns_t = child_ns.clone();
    let peer = thread::spawn(move || {
        let mut io = DeadlineSocket::new(&mut cs, Instant::now() + Duration::from_secs(2));
        let _ = read_frame(&mut io).unwrap();
        let nr = ControlPayload::NamespaceReady { child_ns: cns_t };
        write_frame(&mut io, &ControlFrame::new(OP_ID, BridgeCase::Positive, nr)).unwrap();
        let ack = read_frame(&mut io).unwrap();
        assert!(matches!(ack.payload, ControlPayload::NamespaceAck { .. }));
        // Fail before VIEW_READY by closing socket without reply.
        drop(cs);
    });

    let win =
        CommandWindow::from_durations(Duration::from_secs(2), Duration::from_millis(80)).unwrap();
    let err = drive_spawned_context(
        &mut child,
        ps,
        &fx.env,
        &snap,
        &sample_run(&fx.parent_ns),
        &"f".repeat(64),
        1036,
        win,
        read_pid_start_ticks,
    )
    .unwrap_err();
    peer.join().unwrap();
    assert_eq!(
        (err.status, err.reason.as_str()),
        (
            DeployStatus::Unknown,
            "context_namespace_disposal_unresolved"
        )
    );
    // Owned child reaped; unrelated child in parent namespace still alive!
    assert!(matches!(
        test_kill_process(Pid::from_raw(pid as i32).unwrap()),
        Err(rustix::io::Errno::SRCH)
    ));
    assert!(test_kill_process(Pid::from_raw(un_pid as i32).unwrap()).is_ok());
    let _ = unrelated.kill();
    let _ = unrelated.wait();
}

#[test]
fn ack_write_failure_retains_namespace_custody_and_unverified_frame_never_sweeps() {
    // 1. Peer closes right after NAMESPACE_READY so writing ACK fails; custody MUST still sweep.
    let (fx, child_ns, backing) = prepare_context_fx("ctx_ack_fail");
    let mut child = spawn_sleep_child();
    let pid = child.id();
    let ticks = read_pid_start_ticks(Path::new("/proc"), pid).unwrap();
    write_proc_pid(&fx.env.proc_root, pid, &child_ns, &backing, ticks);
    write_proc_pid(&fx.env.proc_root, 999_999_998, &child_ns, &backing, 888);

    let (ps, mut cs) = UnixStream::pair().unwrap();
    let cns_t = child_ns.clone();
    let peer = thread::spawn(move || {
        let mut io = DeadlineSocket::new(&mut cs, Instant::now() + Duration::from_secs(2));
        let _ = read_frame(&mut io).unwrap();
        let nr = ControlPayload::NamespaceReady { child_ns: cns_t };
        write_frame(&mut io, &ControlFrame::new(OP_ID, BridgeCase::Positive, nr)).unwrap();
        drop(cs);
    });
    let win =
        CommandWindow::from_durations(Duration::from_secs(2), Duration::from_millis(80)).unwrap();
    let err = drive_spawned_context(
        &mut child,
        ps,
        &fx.env,
        &fx.dummy_snap(),
        &sample_run(&fx.parent_ns),
        &"f".repeat(64),
        1036,
        win,
        read_pid_start_ticks,
    )
    .unwrap_err();
    peer.join().unwrap();
    assert_eq!(err.reason, "context_namespace_disposal_unresolved");

    // 2. Forged unverified NAMESPACE_READY fails pin check and does NOT sweep forged namespace.
    let (fx2, real_ns, backing2) = prepare_context_fx("ctx_forged");
    let mut child2 = spawn_sleep_child();
    let pid2 = child2.id();
    let ticks2 = read_pid_start_ticks(Path::new("/proc"), pid2).unwrap();
    write_proc_pid(&fx2.env.proc_root, pid2, &real_ns, &backing2, ticks2);
    let (forged_ns, f_backing) = create_ns_link(&fx2.root.join("forged_ns"));
    write_proc_pid(&fx2.env.proc_root, 999_999_997, &forged_ns, &f_backing, 777);

    let (ps2, mut cs2) = UnixStream::pair().unwrap();
    let peer2 = thread::spawn(move || {
        let mut io = DeadlineSocket::new(&mut cs2, Instant::now() + Duration::from_secs(2));
        let _ = read_frame(&mut io).unwrap();
        let nr = ControlPayload::NamespaceReady {
            child_ns: forged_ns,
        };
        write_frame(&mut io, &ControlFrame::new(OP_ID, BridgeCase::Positive, nr)).unwrap();
    });
    let win2 =
        CommandWindow::from_durations(Duration::from_secs(2), Duration::from_millis(200)).unwrap();
    let err2 = drive_spawned_context(
        &mut child2,
        ps2,
        &fx2.env,
        &fx2.dummy_snap(),
        &sample_run(&fx2.parent_ns),
        &"f".repeat(64),
        1036,
        win2,
        read_pid_start_ticks,
    )
    .unwrap_err();
    peer2.join().unwrap();
    assert_eq!(
        (err2.status, err2.reason.as_str()),
        (DeployStatus::Unknown, "child_mnt_ns_custody_mismatch")
    );
}

#[test]
fn start_ticks_error_and_early_eof_after_consuming_run_reap_child_cleanly() {
    let mut child = spawn_sleep_child();
    let pid = Pid::from_raw(child.id() as i32).unwrap();
    let (ps, _cs) = UnixStream::pair().unwrap();
    let win =
        CommandWindow::from_durations(Duration::from_secs(2), Duration::from_millis(500)).unwrap();
    let err = drive_spawned_context(
        &mut child,
        ps,
        &DeployEnv::production(),
        &BridgeFixture::create("ctx_tick_err", 1000, 9_999_999_999_000).dummy_snap(),
        &sample_run("mnt:[4026531841]"),
        &"f".repeat(64),
        1036,
        win,
        |_, _| Err(DeployError::unknown("injected_start_ticks_error")),
    )
    .unwrap_err();
    assert_eq!(err.reason, "injected_start_ticks_error");
    assert!(matches!(
        test_kill_process(pid),
        Err(rustix::io::Errno::SRCH)
    ));

    // 4817693202: exercise production Command/socket ownership path; child consumes complete RUN before EOF.
    let run = sample_run("mnt:[4026531841]");
    let run_len = encode_frame(&run).unwrap().len();
    let (ps2, cs2) = UnixStream::pair().unwrap();
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", &format!("head -c {run_len} >/dev/null; exit 0")]);
    let mut child2 = spawn_command_with_socket(cmd, cs2, "spawn_eof_test").unwrap();
    let pid2 = Pid::from_raw(child2.id() as i32).unwrap();
    let t0 = Instant::now();
    let win2 =
        CommandWindow::from_durations(Duration::from_secs(5), Duration::from_millis(500)).unwrap();
    let err2 = drive_spawned_context(
        &mut child2,
        ps2,
        &DeployEnv::production(),
        &BridgeFixture::create("ctx_eof", 1000, 9_999_999_999_000).dummy_snap(),
        &run,
        &"f".repeat(64),
        1036,
        win2,
        |_, _| Ok(42),
    )
    .unwrap_err();
    assert_eq!(
        (err2.status, err2.reason.as_str()),
        (DeployStatus::Unknown, "control_channel_read_failed")
    );
    assert!(t0.elapsed() < Duration::from_secs(2));
    assert!(matches!(
        test_kill_process(pid2),
        Err(rustix::io::Errno::SRCH)
    ));
}

#[test]
fn run_private_context_enforces_budget_and_handles_unprivileged_unshare_refusal() {
    let now = system_now_ms().unwrap();
    let fx = BridgeFixture::create("ctx_priv", now - 10_000, now + 60_000);
    let snap = fx.dummy_snap();
    let run = sample_run(&fx.parent_ns);

    let expired = OperationBudget::with_caps(
        Duration::from_millis(5),
        Duration::from_millis(5),
        Duration::from_millis(10),
    );
    let e_exp =
        run_private_context(&fx.env, &snap, &run, &"f".repeat(64), 1036, expired).unwrap_err();
    assert_eq!(e_exp.reason, "operation_deadline_exceeded");

    if geteuid().as_raw() != 0 {
        let budget = OperationBudget::with_caps(
            Duration::from_secs(3),
            Duration::from_secs(2),
            Duration::from_millis(400),
        );
        let err =
            run_private_context(&fx.env, &snap, &run, &"f".repeat(64), 1036, budget).unwrap_err();
        assert_eq!(err.status, DeployStatus::Unknown);
    }
}
