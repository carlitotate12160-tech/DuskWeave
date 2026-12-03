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

#[test]
fn probe_request_validation_and_frame_parser_reject_malformed_and_out_of_scope() {
    use super::super::probe_worker::{
        PROBE_FRAME_PREFIX, ProbeRequest, parse_and_validate_probe_frame, validate_probe_request,
    };
    use super::super::provision_custody::build_custody_doc;
    use super::deployment_fixture::TestWorkspace;

    let ws = TestWorkspace::create("probe_val", false, false);
    let env = ws.deploy_env(false);
    let base_doc = build_custody_doc("11111111-1111-4111-8111-111111111111", &env, "ab12").unwrap();
    let mk = |status: &str, doc| ProbeRequest {
        qualification_ref: "11111111-1111-4111-8111-111111111111".to_owned(),
        err_status: status.to_owned(),
        custody: doc,
    };
    for st in ["REFUSED", "INCOMPLETE", "UNKNOWN", "BLOCKED"] {
        assert!(validate_probe_request(&mk(st, base_doc.clone())).is_ok());
    }
    assert_eq!(
        validate_probe_request(&mk("BOGUS", base_doc.clone()))
            .unwrap_err()
            .reason,
        "probe_request_status_invalid"
    );

    let mut bad_host = base_doc.clone();
    bad_host.pg_host = "10.0.0.1".to_owned();
    assert_eq!(
        validate_probe_request(&mk("REFUSED", bad_host))
            .unwrap_err()
            .reason,
        "probe_request_scope_invalid"
    );

    let mut bad_dsn = base_doc.clone();
    bad_dsn.admin_dsn = "not a dsn".to_owned();
    assert_eq!(
        validate_probe_request(&mk("REFUSED", bad_dsn))
            .unwrap_err()
            .reason,
        "probe_request_dsn_invalid"
    );

    let mut unix_dsn = base_doc.clone();
    unix_dsn.admin_dsn = format!(
        "host=/tmp user={} dbname={}",
        unix_dsn.admin_role, unix_dsn.database
    );
    assert_eq!(
        validate_probe_request(&mk("REFUSED", unix_dsn))
            .unwrap_err()
            .reason,
        "probe_request_dsn_scope_invalid"
    );

    let mut bad_group = base_doc.clone();
    bad_group.logins.get_mut("core").unwrap().group = "wrong_group".to_owned();
    assert_eq!(
        validate_probe_request(&mk("REFUSED", bad_group))
            .unwrap_err()
            .reason,
        "probe_request_login_invalid"
    );

    let mut miss_login = base_doc.clone();
    miss_login.logins.remove("stop");
    miss_login
        .logins
        .insert("extra".to_owned(), base_doc.logins["core"].clone());
    assert_eq!(
        validate_probe_request(&mk("REFUSED", miss_login))
            .unwrap_err()
            .reason,
        "probe_request_login_missing"
    );

    assert_eq!(
        parse_and_validate_probe_frame(&[0xff], &base_doc, DeployStatus::Refused)
            .unwrap_err()
            .reason,
        "pg_probe_output_non_utf8"
    );
    let dup = format!("{PROBE_FRAME_PREFIX}{{}}\n{PROBE_FRAME_PREFIX}{{}}\n");
    assert_eq!(
        parse_and_validate_probe_frame(dup.as_bytes(), &base_doc, DeployStatus::Refused)
            .unwrap_err()
            .reason,
        "pg_probe_frame_duplicate"
    );
    let err_frame = format!(
        "{PROBE_FRAME_PREFIX}{{\"ok\":false,\"qualification_ref\":\"{}\",\"database\":\"{}\",\"probed_roles\":{{}},\"error_status\":\"BLOCKED\",\"error_reason\":\"custom_block\"}}\n",
        base_doc.qualification_ref, base_doc.database
    );
    let perr =
        parse_and_validate_probe_frame(err_frame.as_bytes(), &base_doc, DeployStatus::Refused)
            .unwrap_err();
    assert_eq!(
        (perr.status, perr.reason.as_str()),
        (DeployStatus::Blocked, "custom_block")
    );
    let wrong_id = format!(
        "{PROBE_FRAME_PREFIX}{{\"ok\":true,\"qualification_ref\":\"other\",\"database\":\"{}\",\"probed_roles\":{{}},\"error_status\":null,\"error_reason\":null}}\n",
        base_doc.database
    );
    assert_eq!(
        parse_and_validate_probe_frame(wrong_id.as_bytes(), &base_doc, DeployStatus::Refused)
            .unwrap_err()
            .reason,
        "pg_probe_identity_mismatch"
    );
}

#[test]
fn probe_child_rejects_bad_stdin_custody_size_json_and_scope() {
    use super::super::probe_worker::{ProbeRequest, parse_and_validate_probe_frame};
    use super::super::provision_custody::build_custody_doc;
    use super::deployment_catalog::run_test_probe_child_command;
    use super::deployment_fixture::TestWorkspace;
    use super::deployment_harness::{derive_child_profile_path, verify_child_profile};
    use std::os::unix::fs::PermissionsExt;

    let tmp = OwnedTempDir::new("probe_stdin");
    let ws = TestWorkspace::create("probe_ch", false, false);
    let env = ws.deploy_env(false);
    let doc = build_custody_doc("11111111-1111-4111-8111-111111111111", &env, "ab12").unwrap();
    let bad_req = serde_json::to_vec(&ProbeRequest {
        qualification_ref: doc.qualification_ref.clone(),
        err_status: "BOGUS".to_owned(),
        custody: doc.clone(),
    })
    .unwrap();

    let cases: [(&str, &[u8], u32, &str); 4] = [
        ("bad_mode.json", b"{}", 0o600, "probe_stdin_custody_invalid"),
        ("empty.json", b"", 0o400, "probe_stdin_size_invalid"),
        ("malformed.json", b"{", 0o400, "probe_request_malformed"),
        (
            "bad_scope.json",
            &bad_req,
            0o400,
            "probe_request_status_invalid",
        ),
    ];
    for (name, bytes, mode, expected_reason) in cases {
        let p = tmp.path().join(name);
        fs::write(&p, bytes).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(mode)).unwrap();
        let file = fs::File::open(&p).unwrap();
        let prof = derive_child_profile_path("probe_neg");
        let prof_ref = prof.as_ref().map(|(pp, _, _)| pp.as_path());
        let out = run_test_probe_child_command(file, prof_ref, OperationBudget::new()).unwrap();
        verify_child_profile(prof.as_ref()).expect("probe negative child profile");
        let err =
            parse_and_validate_probe_frame(&out.stdout, &doc, DeployStatus::Refused).unwrap_err();
        assert_eq!(err.reason, expected_reason);
    }
}

#[test]
fn internal_pg_probe_cli_as_root_emits_refused_frame_on_unprotected_stdin() {
    use super::super::probe_worker::run_internal_probe_cli;
    use super::deployment_harness::run_as_root_with_witness;
    use std::process::ExitCode;

    run_as_root_with_witness(
        module_path!(),
        "internal_pg_probe_cli_as_root_emits_refused_frame_on_unprotected_stdin",
        || {
            assert_eq!(run_internal_probe_cli(&[]), ExitCode::from(1));
        },
    );
}
