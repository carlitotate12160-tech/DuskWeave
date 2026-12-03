//! Unit tests for bounded subprocess timeouts/reaping, pipe caps, and input/redaction validation.

use super::super::input::{
    DeployStatus, new_random_uuid_v4, os_random_hex, sanitize_reason, valid_pg_ident,
    validate_window_bounds,
};
use super::super::process::{OperationBudget, run_bounded_cmd};
use super::deployment_resources::OwnedTempDir;
use std::fs;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn subprocess_timeout_kills_process_group_and_reaps() {
    let tmp = OwnedTempDir::new("proc_to");
    let pid_file = tmp.path().join("desc.pid");
    let script = format!(
        "trap '' TERM; sleep 30 & echo $! > '{}'; wait",
        pid_file.display()
    );
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", &script]);
    let start = Instant::now();
    let err = run_bounded_cmd(
        cmd,
        Stdio::null(),
        Duration::from_millis(200),
        Duration::from_millis(500),
        "test_timeout",
    )
    .err()
    .expect("timeout expected");
    assert_eq!(err.status, DeployStatus::Unknown);
    assert_eq!(err.reason, "test_timeout_timeout");
    assert!(start.elapsed() < Duration::from_secs(3));
    let raw_pid = fs::read_to_string(&pid_file).expect("descendant pid written");
    let desc_pid: i32 = raw_pid.trim().parse().expect("valid descendant pid");
    let pid = rustix::process::Pid::from_raw(desc_pid).expect("nonzero pid");
    let mut gone = false;
    for _ in 0..20 {
        if matches!(
            rustix::process::test_kill_process(pid),
            Err(rustix::io::Errno::SRCH)
        ) {
            gone = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(gone, "descendant process {desc_pid} must be terminated");
}

#[test]
fn subprocess_pipe_cap_rejects_oversized_stdout() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "head -c 131072 /dev/zero"]);
    let err = run_bounded_cmd(
        cmd,
        Stdio::null(),
        Duration::from_secs(3),
        Duration::from_millis(500),
        "test_cap",
    )
    .err()
    .expect("oversize expected");
    assert_eq!(err.status, DeployStatus::Unknown);
    assert_eq!(err.reason, "test_cap_output_exceeded");
}

#[test]
fn subprocess_handles_eagain_nonblocking_stream() {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "printf 'part1-'; sleep 0.08; printf 'part2\n'"]);
    let out = run_bounded_cmd(
        cmd,
        Stdio::null(),
        Duration::from_secs(3),
        Duration::from_millis(500),
        "test_chunked",
    )
    .expect("chunked output ok");
    assert_eq!(out.code, Some(0));
    assert_eq!(out.stdout, b"part1-part2\n");
}

#[test]
fn input_validators_and_secret_reason_redaction() {
    assert!(valid_pg_ident("dw_pdc_r1_ab12_admin"));
    assert!(!valid_pg_ident("1bad"));
    assert!(!valid_pg_ident("BadCaps"));
    assert!(!valid_pg_ident(&"a".repeat(64)));

    assert!(validate_window_bounds(100, 200, 150).is_ok());
    assert_eq!(
        validate_window_bounds(200, 100, 150).unwrap_err().status,
        DeployStatus::Refused
    );
    assert_eq!(
        validate_window_bounds(100, 200, 200).unwrap_err().status,
        DeployStatus::Blocked
    );
    assert_eq!(
        validate_window_bounds(100, 200, 99).unwrap_err().status,
        DeployStatus::Blocked
    );

    let id = new_random_uuid_v4().expect("random uuid");
    assert!(!id.is_nil());
    assert_eq!(os_random_hex(16).expect("random hex").len(), 32);

    assert_eq!(
        sanitize_reason("postgres://127.0.0.1:5432/db"),
        "sanitized_deployment_error"
    );
    assert_eq!(sanitize_reason("bad\nline\tmsg"), "bad_line_msg");

    let custom_budget = OperationBudget::with_caps(
        Duration::from_millis(50),
        Duration::from_millis(20),
        Duration::from_millis(20),
    );
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(
        custom_budget.child_timeout().unwrap_err().reason,
        "operation_deadline_exceeded"
    );
}
