//! Deterministic RED/GREEN regressions for native child I/O, watchdog EOF, stop, and cleanup.

use super::probe::{
    MAX_CHILD_STDOUT_BYTES, ProbeProcess, emit_event, helper_disposal_unconfirmed,
    parse_event_line, revoke_before_original_expiry, validate_persistent_drop_result,
};
use super::scenarios::{
    CleanupOps, advance_to_tls, classify_watchdog_outcome, denied_while_live, dispose_attempt_with,
    verify_stop_case_constraints,
};
use super::topology::partial_setup_error;
use crate::attempt::https::{self, tests::sample_request};
use crate::attempt::tests::TestRootGuard;
use crate::custody::tests::{install_fixture_map, simulate_root_directory, simulate_root_file};
use crate::network::tests::fixture::Network;
use duskweave::m1_https::ipc::HttpsIpcRequest;
use duskweave::{Fail, Res};
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use uuid::Uuid;

fn write_fragmented_event(role: &str, corr: &str, event: &str) {
    let json = format!(
        "DW_DEV_EVT:{{\"role\":\"{role}\",\"correlation\":\"{corr}\",\"event\":\"{event}\"}}\n"
    );
    let mut out = std::io::stdout();
    for chunk in json.as_bytes().chunks(7) {
        let _ = out.write_all(chunk);
        let _ = out.flush();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn run_io_exit_and_fault_modes(mode: &str, corr: &str) {
    match mode {
        "panic_after_ping" => {
            emit_event("tcp_probe", corr, "CONNECTED");
            emit_event("tcp_probe", corr, "PING_OK");
            panic!("simulated_helper_panic");
        }
        "exit_two" => {
            emit_event("tcp_probe", corr, "CONNECTED");
            emit_event("tcp_probe", corr, "PING_OK");
            std::process::exit(2);
        }
        "stall" => std::thread::sleep(Duration::from_secs(10)),
        "overflow" => {
            let line = "X".repeat(1024);
            for _ in 0..40 {
                println!("{line}");
            }
        }
        _ => std::process::exit(5),
    }
}

fn emit_keep_pipe_open(corr: &str) {
    println!("decoy line");
    emit_event("responder", corr, "RESPONDER_READY");
    std::thread::sleep(Duration::from_millis(40));
    let mut out = std::io::stdout();
    if out.write_all(b"TRAILING_OK\n").is_err() || out.flush().is_err() {
        std::process::exit(9);
    }
}

const DESCENDANT_PID_ENV: &str = "DW_DEV_NATIVE_TEST_PID_FILE";

/// Leaves a descendant holding stdout; `escape` moves it outside the owned process group.
fn leave_descendant_on_stdout(corr: &str, escape: bool) {
    let mut cmd = Command::new("/bin/sleep");
    cmd.arg("20").stdin(Stdio::null()).stderr(Stdio::null());
    if escape {
        cmd.process_group(0);
    }
    let descendant = cmd.spawn().expect("spawn pipe-holding descendant");
    if let Some(path) = std::env::var_os(DESCENDANT_PID_ENV) {
        std::fs::write(path, descendant.id().to_string()).expect("record descendant pid");
    }
    emit_event("tcp_probe", corr, "CONNECTED");
    std::process::exit(0);
}

fn emit_many_events(corr: &str) {
    for n in 0..64 {
        emit_event("tcp_probe", corr, &format!("EVENT_{n}"));
    }
}

fn run_io_pipe_modes(mode: &str, corr: &str) {
    match mode {
        "inherit_pipe" | "escape_pipe" => leave_descendant_on_stdout(corr, mode == "escape_pipe"),
        "many_events" => emit_many_events(corr),
        "many_events_stall" => {
            emit_many_events(corr);
            std::thread::sleep(Duration::from_secs(10));
        }
        _ => run_io_exit_and_fault_modes(mode, corr),
    }
}

fn run_io_event_modes(mode: &str, corr: &str) {
    match mode {
        "fragmented_ok" => {
            println!("\nbanner noise before event");
            write_fragmented_event("tcp_probe", corr, "CONNECTED");
            emit_event("tcp_probe", corr, "PING_OK");
            emit_event("tcp_probe", corr, "NET_LOST");
            std::process::exit(3);
        }
        "keep_pipe_open" => emit_keep_pipe_open(corr),
        "no_marker" => println!("clean exit with zero markers"),
        "wrong_corr" => emit_event("tcp_probe", "wrong-correlation", "CONNECTED"),
        "duplicate" => {
            emit_event("tcp_probe", corr, "CONNECTED");
            emit_event("tcp_probe", corr, "CONNECTED");
        }
        _ => run_io_pipe_modes(mode, corr),
    }
}

pub(super) fn run_child_io_contract_from_env() {
    let Some(mode) = std::env::var_os("DW_DEV_NATIVE_TEST_IO_MODE") else {
        return;
    };
    let corr = std::env::var("DW_DEV_NATIVE_TEST_CORR").unwrap_or_default();
    run_io_event_modes(mode.to_string_lossy().as_ref(), &corr);
}

fn io_child_command(mode: &str, corr: &str) -> Command {
    let exe = std::env::current_exe().expect("current test exe");
    let mut cmd = Command::new(exe);
    cmd.env("DW_DEV_NATIVE_TEST_IO_MODE", mode)
        .env("DW_DEV_NATIVE_TEST_CORR", corr)
        .args([
            "--exact",
            "dev_host_native::dev_probe_io_test_child",
            "--ignored",
            "--nocapture",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

fn own_io_child(cmd: Command, corr: &str, role: &str) -> ProbeProcess {
    ProbeProcess::spawn(cmd, role, corr, Fail::State("probe_spawn_failed"))
        .expect("spawn child IO regression")
}

fn spawn_io_child(mode: &str, corr: &str, role: &str) -> ProbeProcess {
    own_io_child(io_child_command(mode, corr), corr, role)
}

#[test]
fn unit_child_io_banner_fragmentation_and_trailing_pipe() {
    let corr = "attempt-1:revoke";
    let mut proc = spawn_io_child("fragmented_ok", corr, "tcp_probe");
    let dl = Instant::now() + Duration::from_secs(5);
    proc.wait_for_event("CONNECTED", dl).unwrap();
    proc.wait_for_event("PING_OK", dl).unwrap();
    let (st, evs) = proc.wait_exit_with_events(dl, &[]).unwrap();
    validate_persistent_drop_result(st, &evs).unwrap();

    let mut resp = spawn_io_child("keep_pipe_open", "resp-1", "responder");
    let dl2 = Instant::now() + Duration::from_secs(5);
    resp.wait_for_event("RESPONDER_READY", dl2).unwrap();
    let (st2, _) = resp
        .wait_exit_with_events(dl2, &["RESPONDER_READY"])
        .unwrap();
    assert_eq!(st2.code(), Some(0));
}

#[test]
fn unit_child_io_rejects_missing_panic_exit2_overflow_stall_and_bad_events() {
    let mut no_ev = spawn_io_child("no_marker", "c1", "tcp_probe");
    let e_eof = no_ev
        .wait_for_event("CONNECTED", Instant::now() + Duration::from_secs(3))
        .unwrap_err();
    assert_eq!(e_eof, Fail::State("probe_eof_before_event"));

    for (mode, want_err) in [
        (
            "panic_after_ping",
            Fail::State("probe_required_event_missing"),
        ),
        ("exit_two", Fail::State("probe_required_event_missing")),
    ] {
        let p = spawn_io_child(mode, "c2", "tcp_probe");
        let (st, evs) = p
            .wait_exit_with_events(Instant::now() + Duration::from_secs(5), &[])
            .unwrap();
        assert_eq!(validate_persistent_drop_result(st, &evs), Err(want_err));
    }

    let mut ovf = spawn_io_child("overflow", "c3", "tcp_probe");
    let e_ovf = ovf
        .wait_for_event("CONNECTED", Instant::now() + Duration::from_secs(3))
        .unwrap_err();
    assert_eq!(e_ovf, Fail::State("probe_stdout_overflow"));
    const {
        assert!(MAX_CHILD_STDOUT_BYTES == 32_768);
    }

    let mut stall = spawn_io_child("stall", "c4", "tcp_probe");
    let e_to = stall
        .wait_for_event("CONNECTED", Instant::now() + Duration::from_millis(120))
        .unwrap_err();
    assert_eq!(e_to, Fail::State("probe_event_timeout"));

    let mut wc = spawn_io_child("wrong_corr", "expected-c5", "tcp_probe");
    let e_wc = wc
        .wait_for_event("CONNECTED", Instant::now() + Duration::from_secs(3))
        .unwrap_err();
    assert_eq!(e_wc, Fail::State("probe_event_correlation_mismatch"));

    let mut dup = spawn_io_child("duplicate", "c6", "tcp_probe");
    dup.wait_for_event("CONNECTED", Instant::now() + Duration::from_secs(3))
        .unwrap();
    let e_dup = dup
        .wait_exit_with_events(Instant::now() + Duration::from_secs(3), &["CONNECTED"])
        .unwrap_err();
    assert_eq!(e_dup, Fail::State("duplicate_probe_event"));

    assert_eq!(
        parse_event_line("DW_DEV_EVT:{bad", "tcp_probe", "x").unwrap_err(),
        Fail::State("probe_event_malformed")
    );
}

#[derive(Default)]
struct FakeCleanupOps {
    log: Vec<&'static str>,
    fail_capture_rm: bool,
    fail_net: bool,
}

impl CleanupOps for FakeCleanupOps {
    fn revoke_egress(&mut self, _: Uuid, _: Instant) {
        self.log.push("revoke");
    }
    fn remove_capture(&mut self, _: Uuid, _: Instant) -> Res<()> {
        self.log.push("rm_cap");
        (!self.fail_capture_rm)
            .then_some(())
            .ok_or(Fail::Unresolved("live_disposal_unconfirmed"))
    }
    fn remove_exporter(&mut self, _: Uuid, _: Instant) -> Res<()> {
        self.log.push("rm_exp");
        Ok(())
    }
    fn destroy_network(&mut self, _: Uuid, _: Instant) -> bool {
        self.log.push("net_destroy");
        !self.fail_net
    }
    fn dispose_attempt(&mut self, _: Uuid) -> bool {
        self.log.push("attempt_dispose");
        true
    }
    fn verify_absent(&mut self, _: Uuid) -> bool {
        self.log.push("verify_absent");
        true
    }
}

#[test]
fn unit_watchdog_stop_and_guard_retention_invariants() {
    assert!(classify_watchdog_outcome(Ok(Ok(())), true, true).is_ok());
    assert!(classify_watchdog_outcome(Ok(Err(Fail::State("w_err"))), true, true).is_err());
    let panic_res = std::thread::spawn(|| -> Res<()> { panic!("wd") }).join();
    assert_eq!(
        classify_watchdog_outcome(panic_res, true, true),
        Err(Fail::State("control_thread_panicked"))
    );
    assert_eq!(
        classify_watchdog_outcome(Ok(Ok(())), false, true),
        Err(Fail::Unresolved("watchdog_stop_or_disposal_incomplete"))
    );

    verify_stop_case_constraints(true, 180, 2_000, true, true).unwrap();
    assert!(verify_stop_case_constraints(true, 2_000, 2_000, true, true).is_err());
    assert!(verify_stop_case_constraints(true, 1_100, 2_000, true, true).is_err());
    assert!(verify_stop_case_constraints(false, 50, 2_000, true, true).is_err());
    assert!(verify_stop_case_constraints(true, 50, 2_000, false, true).is_err());

    let mut fail_ops = FakeCleanupOps {
        fail_capture_rm: true,
        ..Default::default()
    };
    let mut topo_called = false;
    let res = dispose_attempt_with(Uuid::new_v4(), "dwdevgrd1", &mut fail_ops, || {
        topo_called = true;
        Ok(())
    });
    assert_eq!(res, Err(Fail::Unresolved("live_disposal_unconfirmed")));
    assert!(!topo_called, "surviving worker must retain outer guard");

    let mut ok_ops = FakeCleanupOps::default();
    dispose_attempt_with(Uuid::new_v4(), "dwdevgrd2", &mut ok_ops, || {
        topo_called = true;
        Ok(())
    })
    .unwrap();
    assert!(topo_called);
    assert_eq!(
        ok_ops.log,
        [
            "revoke",
            "rm_cap",
            "rm_exp",
            "net_destroy",
            "attempt_dispose",
            "verify_absent"
        ]
    );
}

#[test]
fn unit_child_io_many_events_never_block_the_owner() {
    let proc = spawn_io_child("many_events", "c7", "tcp_probe");
    let (status, events) = proc
        .wait_exit_with_events(
            Instant::now() + Duration::from_secs(5),
            &["EVENT_0", "EVENT_63"],
        )
        .unwrap();
    assert_eq!((status.code(), events.len()), (Some(0), 64));

    // A deadline kill with more than 32 unread events must not wait on any reader.
    let stalled = spawn_io_child("many_events_stall", "c10", "tcp_probe");
    let err = stalled
        .wait_exit_with_events(Instant::now() + Duration::from_secs(1), &[])
        .unwrap_err();
    assert_eq!(err, Fail::State("probe_wait_timeout"));
}

#[test]
fn unit_child_io_deadline_bounds_descendants_that_keep_stdout() {
    let proc = spawn_io_child("inherit_pipe", "c8", "tcp_probe");
    let started = Instant::now();
    let err = proc
        .wait_exit_with_events(started + Duration::from_secs(1), &["CONNECTED"])
        .unwrap_err();
    // The owned group kill reaches the descendant, so cleanup is confirmed but still not success.
    assert_eq!(err, Fail::State("probe_wait_timeout"));
    assert!(started.elapsed() < Duration::from_secs(4));

    let pid_file = std::env::temp_dir().join(format!("dw-probe-{}.pid", Uuid::new_v4()));
    let mut cmd = io_child_command("escape_pipe", "c9");
    cmd.env(DESCENDANT_PID_ENV, &pid_file);
    let proc = own_io_child(cmd, "c9", "tcp_probe");
    let started = Instant::now();
    let res = proc.wait_exit_with_events(started + Duration::from_secs(1), &[]);
    let elapsed = started.elapsed();
    // The fixture disposes the descendant it deliberately placed outside the owned group.
    let raw = std::fs::read_to_string(&pid_file).expect("descendant pid recorded");
    let pid = rustix::process::Pid::from_raw(raw.parse().unwrap()).expect("descendant pid");
    rustix::process::kill_process(pid, rustix::process::Signal::KILL).expect("dispose descendant");
    std::fs::remove_file(&pid_file).unwrap();
    assert_eq!(
        res.unwrap_err(),
        Fail::Unresolved("probe_disposal_unconfirmed")
    );
    assert!(helper_disposal_unconfirmed());
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
}

#[test]
fn unit_revoke_must_cut_the_flow_before_the_original_expiry() {
    let lease = Duration::from_millis(600);
    let quick = Duration::from_millis(10);
    // A slow probe start: the drop itself is quick, yet natural expiry could explain the loss.
    let late = revoke_before_original_expiry(
        lease,
        || Ok(()),
        || {
            std::thread::sleep(lease);
            Ok(quick)
        },
    );
    assert_eq!(
        late,
        Err(Fail::State("revoke_loss_not_before_original_expiry"))
    );
    assert_eq!(
        revoke_before_original_expiry(lease, || Ok(()), || Ok(quick)),
        Ok(())
    );
    let refused = revoke_before_original_expiry(
        lease,
        || Err(Fail::State("grant_refused")),
        || panic!("no probe without a lease"),
    );
    assert_eq!(refused, Err(Fail::State("grant_refused")));
}

#[test]
fn unit_phase_denial_after_the_deadline_is_not_stop_evidence() {
    let refused = || Err(Fail::State("live_effect_start_refused"));
    assert!(denied_while_live(refused(), 9, 10));
    assert!(!denied_while_live(refused(), 10, 10));
    assert!(!denied_while_live(Ok(()), 9, 10));
}

/// A LAB attempt brought to the connect phase on the launcher's fixture-backed state.
fn connected_fixture_attempt(attempt: Uuid) -> HttpsIpcRequest {
    let now = crate::qualification::now_ms().expect("now");
    let req = sample_request(attempt, now);
    crate::docker::tests::simulate_absent_attempt(attempt);
    crate::network::create_https(
        attempt,
        42,
        &req.ipv4,
        Instant::now() + Duration::from_secs(2),
    )
    .expect("create_https");
    https::open(Uuid::new_v4(), &req).expect("open");
    journal_is_root_owned(attempt);
    https::ready_connect(attempt, 1).expect("ready");
    journal_is_root_owned(attempt);
    https::start_connect(attempt, 1, req.deadline_at_ms, || Ok(())).expect("connect");
    journal_is_root_owned(attempt);
    req
}

fn journal_is_root_owned(attempt: Uuid) {
    simulate_root_file(&crate::attempt::dir(attempt).join("session.json"));
}

#[test]
fn unit_phase_control_advances_and_stop_refuses_the_same_transition() {
    let root = TestRootGuard::new();
    let _net = Network::new();
    let _custody = install_fixture_map();
    simulate_root_directory(root.path());
    let control = Uuid::new_v4();
    // The fixture has four network slots; the two attempts must not share one.
    let stopped = std::iter::repeat_with(Uuid::new_v4)
        .find(|u| u.as_bytes()[6] & 0xfc != control.as_bytes()[6] & 0xfc)
        .expect("independent slot");
    let control_req = connected_fixture_attempt(control);
    let stopped_req = connected_fixture_attempt(stopped);
    let (eng, camp) = (stopped_req.engagement_id, stopped_req.campaign_id);
    assert!(crate::attempt::stop(eng, camp, 1));

    advance_to_tls(control, control_req.deadline_at_ms).expect("positive control");
    let after_stop = advance_to_tls(stopped, stopped_req.deadline_at_ms);
    let now = crate::qualification::now_ms().expect("now");
    assert!(denied_while_live(
        after_stop,
        now,
        stopped_req.deadline_at_ms
    ));
}

#[test]
fn unit_partial_topology_cleanup_failure_is_unresolved() {
    let setup = Fail::Config("topology_cmd_nonzero");
    assert_eq!(partial_setup_error(setup, Ok(())), setup);
    let unconfirmed = Err(Fail::Unresolved("live_disposal_unconfirmed"));
    assert_eq!(
        partial_setup_error(setup, unconfirmed),
        Fail::Unresolved("partial_topology_cleanup_unconfirmed")
    );
}
