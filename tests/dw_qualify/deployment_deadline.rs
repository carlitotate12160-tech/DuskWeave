//! Absolute CommandWindow deadlines, late EOF/exit, reserve clamping, and subsecond psql proofs.

use super::super::super::descriptor::sha256_hex;
use super::super::input::{DeployStatus, system_now_ms};
use super::super::prepare::run_prepare_with_budget;
use super::super::process::{
    CommandWindow, OperationBudget, classify_psql_script_output, psql_timeout_args,
    run_command_window, run_psql_protected_stdin,
};
use super::super::process_io::SubprocessOut;
use super::super::reconcile::run_reconcile_with_budget;
use super::super::run_prepare;
use super::super::test_hooks;
use super::deployment_fixture::TestWorkspace;
use super::deployment_harness::canonical_test_name;
use super::deployment_harness::run_as_root_with_witness;
use super::deployment_reconcile_fixture::{
    ExpectedReconcileOutcome, ReconcileCtx, maybe_run_reconcile_child, run_fresh_reconcile,
};
use super::deployment_resources::OwnedTempDir;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

struct TerminalHookGuard;

impl Drop for TerminalHookGuard {
    fn drop(&mut self) {
        test_hooks::set_terminal_hook(None);
    }
}

fn snapshot_workspace(
    root: &std::path::Path,
) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    let mut files = std::collections::BTreeMap::new();
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(snapshot_workspace(&path));
        } else {
            files.insert(path.clone(), fs::read(path).unwrap());
        }
    }
    files
}

#[test]
fn late_terminal_publication_is_unknown_and_fresh_reconcile_refuses() {
    let name = "late_terminal_publication_is_unknown_and_fresh_reconcile_refuses";
    let exact = canonical_test_name(module_path!(), name);
    if maybe_run_reconcile_child(&exact) {
        return;
    }
    run_as_root_with_witness(module_path!(), name, || {
        let control = TestWorkspace::create("term_control", true, true);
        let env = control.deploy_env(false);
        let arg_s = control.prepare_arg_strings(system_now_ms().unwrap());
        let args: Vec<&str> = arg_s.iter().map(String::as_str).collect();
        let start = Instant::now();
        let prep = run_prepare(&args, &env).expect("clean prepare control");
        let normal = start.elapsed();
        let ctx = ReconcileCtx::from_workspace(&control, &env, prep.intent_sha256);
        run_fresh_reconcile(
            module_path!(),
            name,
            "terminal_control",
            &ctx,
            ExpectedReconcileOutcome::ConsistentUnapplied,
        );
        drop(control);

        let ws = TestWorkspace::create("term_late", true, true);
        let env = ws.deploy_env(false);
        let arg_s = ws.prepare_arg_strings(system_now_ms().unwrap());
        let args: Vec<&str> = arg_s.iter().map(String::as_str).collect();
        let active = fs::read(&ws.active_manifest).ok();
        let total = (normal * 2 + Duration::from_secs(10)).max(Duration::from_secs(20));
        assert!(
            total <= Duration::from_secs(90),
            "prepare latency exceeds bounded test headroom"
        );
        eprintln!(
            "terminal_normal_ms={} original_budget_ms={}",
            normal.as_millis(),
            total.as_millis()
        );
        let witness = std::rc::Rc::new(std::cell::RefCell::new(None));
        let captured = witness.clone();
        let custody_path = ws.config_root.join("owner-custody.json");
        let journal_path = ws.report_root.join("phase-journal.json");
        let _hook_guard = TerminalHookGuard;
        test_hooks::set_terminal_hook(Some(Box::new(move |original| {
            original
                .check_remaining()
                .expect("original budget live at terminal publication");
            let journal: serde_json::Value =
                serde_json::from_slice(&fs::read(journal_path).unwrap()).unwrap();
            assert_eq!(journal["status"], "PREPARED_UNAPPLIED");
            *captured.borrow_mut() = Some(fs::read(custody_path).unwrap());
            std::thread::sleep(total);
            assert_eq!(
                original.check_remaining().unwrap_err().reason,
                "operation_deadline_exceeded"
            );
        })));
        let budget =
            OperationBudget::with_caps(total, Duration::from_secs(10), Duration::from_millis(500));
        let err = run_prepare_with_budget(&args, &env, budget)
            .expect_err("late terminal success must be rejected");
        assert_eq!(
            (err.status, err.reason.as_str()),
            (DeployStatus::Unknown, "operation_deadline_exceeded")
        );
        let journal: serde_json::Value =
            serde_json::from_slice(&fs::read(ws.report_root.join("phase-journal.json")).unwrap())
                .unwrap();
        let receipt: serde_json::Value = serde_json::from_slice(
            &fs::read(ws.report_root.join("preparation-receipt.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(journal["status"], "UNKNOWN");
        assert_eq!(journal["reason"], "operation_deadline_exceeded");
        assert_eq!(journal["qualification_ref"], receipt["qualification_ref"]);
        assert_eq!(journal["replaced_leaves"], receipt["replaced_leaves"]);
        assert_eq!(journal["database_custody_written"], true);
        assert_eq!(receipt["current_qualified"], false);
        assert_eq!(receipt["applied_manifest"], false);
        assert_eq!(receipt["applied_sql_row"], false);
        assert_eq!(
            fs::read(ws.config_root.join("owner-custody.json")).unwrap(),
            witness.borrow().as_ref().unwrap().as_slice()
        );
        assert_eq!(fs::read(&ws.active_manifest).ok(), active);
        assert!(ws.report_root.join("candidate-manifest.json").is_file());
        assert!(ws.report_root.join("candidate-sql-row.json").is_file());
        let intent_sha =
            sha256_hex(&fs::read(ws.report_root.join("preparation-intent.json")).unwrap());
        let ctx = ReconcileCtx::from_workspace(&ws, &env, intent_sha);
        let before = snapshot_workspace(&ws.root);
        run_fresh_reconcile(
            module_path!(),
            name,
            "late_terminal",
            &ctx,
            ExpectedReconcileOutcome::Error {
                status: DeployStatus::Refused,
                reason: "reconcile_terminal_journal_invalid",
            },
        );
        assert_eq!(
            snapshot_workspace(&ws.root),
            before,
            "refused reconcile writes nothing"
        );
    });
}

fn assert_pid_terminated(pid_file: &std::path::Path) {
    let raw = fs::read_to_string(pid_file).expect("descendant pid file must exist");
    let desc_pid: i32 = raw.trim().parse().expect("valid descendant pid");
    let pid = rustix::process::Pid::from_raw(desc_pid).expect("nonzero pid");
    let mut gone = false;
    for _ in 0..30 {
        if matches!(
            rustix::process::test_kill_process(pid),
            Err(rustix::io::Errno::SRCH)
        ) {
            gone = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(gone, "descendant process {desc_pid} must be terminated");
}

#[test]
fn command_window_rejects_late_success_bounds_inherited_pipes_and_clamps_reap_reserve() {
    // 1. Late-success case: child exits 0 after work_end -> UNKNOWN timeout, never Ok.
    let mut late_cmd = Command::new("/bin/sh");
    late_cmd.args(["-c", "sleep 0.16; printf 'late_ok\\n'; exit 0"]);
    let late_win =
        CommandWindow::from_durations(Duration::from_millis(80), Duration::from_millis(400))
            .unwrap();
    let t0 = Instant::now();
    let late_err = run_command_window(late_cmd, Stdio::null(), late_win, "late_succ")
        .err()
        .expect("late completion must be UNKNOWN");
    let late_dt = t0.elapsed();
    assert_eq!(late_err.status, DeployStatus::Unknown);
    assert_eq!(late_err.reason, "late_succ_timeout");
    eprintln!("deadline_late_success_elapsed_ms={}", late_dt.as_millis());

    // 2. Expired window before spawn -> refuses to spawn.
    let tmp = OwnedTempDir::new("exp_nospawn");
    let marker = tmp.path().join("ran.txt");
    let mut nospawn_cmd = Command::new("/bin/sh");
    nospawn_cmd.args(["-c", "touch \"$1\"", "_", marker.to_str().unwrap()]);
    let exp_win =
        CommandWindow::from_durations(Duration::from_millis(20), Duration::from_millis(100))
            .unwrap();
    std::thread::sleep(Duration::from_millis(30));
    let pre_err = run_command_window(nospawn_cmd, Stdio::null(), exp_win, "pre_exp")
        .err()
        .expect("expired window must not spawn");
    assert_eq!(pre_err.status, DeployStatus::Unknown);
    assert_eq!(pre_err.reason, "pre_exp_timeout");
    assert!(!marker.exists(), "expired window must not execute command");

    // 3. Inherited stdout/stderr held open by descendant after leader exits 0 -> bounded kill+reap.
    let pid_file = tmp.path().join("inh.pid");
    let ready_file = tmp.path().join("inh.ready");
    let script = "sh -c 'echo $$ > \"$1\"; printf ready > \"$2\"; exec sleep 3' _ \"$1\" \"$2\" & \
         i=0; while [ ! -s \"$2\" ] && [ $i -lt 100 ]; do i=$((i+1)); sleep 0.005; done; exit 0";
    let mut inh_cmd = Command::new("/bin/sh");
    inh_cmd.args([
        "-c",
        script,
        "_",
        pid_file.to_str().unwrap(),
        ready_file.to_str().unwrap(),
    ]);
    let inh_budget = OperationBudget::with_caps(
        Duration::from_millis(600),
        Duration::from_millis(150),
        Duration::from_millis(250),
    );
    let inh_win = inh_budget.command_window().unwrap();
    let inh_t0 = Instant::now();
    let inh_err = run_command_window(inh_cmd, Stdio::null(), inh_win, "inh_pipe")
        .err()
        .expect("inherited pipe must time out");
    let inh_dt = inh_t0.elapsed();
    assert_eq!(inh_err.status, DeployStatus::Unknown);
    assert_eq!(inh_err.reason, "inh_pipe_timeout");
    assert!(inh_dt < Duration::from_millis(550), "elapsed={inh_dt:?}");
    assert_pid_terminated(&pid_file);
    eprintln!("deadline_inherited_pipe_elapsed_ms={}", inh_dt.as_millis());

    // 4. Reserve clamping and exhaustion: reap_end never exceeds original budget deadline.
    let clamp_budget = OperationBudget::with_caps(
        Duration::from_millis(400),
        Duration::from_millis(300),
        Duration::from_millis(200),
    );
    let cw = clamp_budget.command_window().unwrap();
    let work_dur = cw.work_end().saturating_duration_since(Instant::now());
    let reap_dur = cw.reap_end().saturating_duration_since(cw.work_end());
    assert!(work_dur <= Duration::from_millis(200), "work={work_dur:?}");
    assert_eq!(reap_dur, Duration::from_millis(200));

    let exhausted = OperationBudget::with_caps(
        Duration::from_millis(150),
        Duration::from_millis(100),
        Duration::from_millis(150),
    );
    assert_eq!(
        exhausted.command_window().err().unwrap().reason,
        "operation_deadline_exceeded"
    );
}

#[test]
fn psql_fractional_timeout_carving_and_exit_classification_reject_zero_and_unknowns() {
    let (kill_s, ctr_s, pgopt) = psql_timeout_args(Duration::from_millis(250)).unwrap();
    assert_eq!(kill_s, "0.050s");
    assert_eq!(ctr_s, "0.200s");
    assert_eq!(pgopt, "-c statement_timeout=200 -c lock_timeout=200");

    assert_eq!(
        psql_timeout_args(Duration::from_millis(10))
            .unwrap_err()
            .reason,
        "psql_deadline_insufficient"
    );
    assert_eq!(
        psql_timeout_args(Duration::ZERO).unwrap_err().reason,
        "psql_deadline_insufficient"
    );

    assert_eq!(
        classify_psql_script_output(SubprocessOut {
            code: Some(0),
            stdout: b"ok\n".to_vec(),
            stderr_bytes: 0,
        })
        .unwrap(),
        "ok\n"
    );
    let err3 = classify_psql_script_output(SubprocessOut {
        code: Some(3),
        stdout: Vec::new(),
        stderr_bytes: 0,
    })
    .unwrap_err();
    assert_eq!(
        (err3.status, err3.reason.as_str()),
        (DeployStatus::Incomplete, "psql_script_error")
    );
    for code in [Some(1), Some(2), None] {
        let err = classify_psql_script_output(SubprocessOut {
            code,
            stdout: Vec::new(),
            stderr_bytes: 0,
        })
        .unwrap_err();
        assert_eq!(
            (err.status, err.reason.as_str()),
            (DeployStatus::Unknown, "psql_command_failed")
        );
    }
}

#[test]
fn subsecond_psql_and_terminal_budget_expiry_return_unknown_without_receipts() {
    run_as_root_with_witness(
        module_path!(),
        "subsecond_psql_and_terminal_budget_expiry_return_unknown_without_receipts",
        || {
            // 1. Subsecond psql timeout on real container (no +2s, no 1s round-up).
            let ws = TestWorkspace::create("subsec_pg", true, true);
            let env = ws.deploy_env(false);
            let pg_ctr = env.pg_container.clone();
            let scratch = env.lock_path.parent().unwrap().to_path_buf();
            fs::create_dir_all(&scratch).unwrap();
            fs::set_permissions(&scratch, fs::Permissions::from_mode(0o755)).unwrap();
            let tight = OperationBudget::with_caps(
                Duration::from_millis(1100),
                Duration::from_millis(350),
                Duration::from_millis(450),
            );
            let t0 = Instant::now();
            let sql_err = run_psql_protected_stdin(
                &pg_ctr,
                "postgres",
                "SELECT pg_sleep(2.0);\n",
                &scratch,
                &env.expected_uids,
                &env.stop_at,
                tight,
            )
            .unwrap_err();
            let dt = t0.elapsed();
            assert_eq!(sql_err.status, DeployStatus::Unknown);
            assert!(
                dt < Duration::from_millis(1100),
                "subsecond psql exceeded 1100ms budget (must not add +2s or 1s roundup): {dt:?}"
            );
            eprintln!("subsecond_psql_elapsed_ms={}", dt.as_millis());

            // 2. Clean prepare -> expired reconcile budget refuses CONSISTENT_UNAPPLIED; expired prepare refuses PREPARED_UNAPPLIED.
            let now_ms = system_now_ms().unwrap();
            let arg_s = ws.prepare_arg_strings(now_ms);
            let args: Vec<&str> = arg_s.iter().map(String::as_str).collect();
            let prep = run_prepare(&args, &env).expect("clean prepare succeeds");
            let rec_args = [
                "--operator-commit",
                &ws.op_commit,
                "--operator-tree",
                &ws.op_tree,
                "--operator-sha256",
                &ws.op_sha256,
                "--expected-preparation-sha256",
                &prep.intent_sha256,
            ];
            let expired = OperationBudget::with_caps(
                Duration::from_millis(1),
                Duration::from_millis(1),
                Duration::from_millis(1),
            );
            std::thread::sleep(Duration::from_millis(5));
            let rec_err = run_reconcile_with_budget(&rec_args, &env, expired).unwrap_err();
            assert_eq!(rec_err.status, DeployStatus::Unknown);
            assert_eq!(rec_err.reason, "operation_deadline_exceeded");

            let ws2 = TestWorkspace::create("exp_prep", true, true);
            let env2 = ws2.deploy_env(false);
            let arg_s2 = ws2.prepare_arg_strings(now_ms);
            let args2: Vec<&str> = arg_s2.iter().map(String::as_str).collect();
            let expired2 = OperationBudget::with_caps(
                Duration::from_millis(1),
                Duration::from_millis(1),
                Duration::from_millis(1),
            );
            std::thread::sleep(Duration::from_millis(5));
            let prep_err = run_prepare_with_budget(&args2, &env2, expired2).unwrap_err();
            assert_eq!(prep_err.status, DeployStatus::Unknown);
            assert!(!ws2.report_root.join("preparation-receipt.json").exists());
        },
    );
}

#[test]
fn process_subprocess_helpers_and_expired_budgets_fail_closed() {
    use super::super::process::{
        check_docker_available_exit, check_visudo_exit, decode_docker_text, docker_available_check,
        run_docker_text, run_visudo_check,
    };

    assert_eq!(
        decode_docker_text(SubprocessOut {
            code: Some(0),
            stdout: b"ok\n".to_vec(),
            stderr_bytes: 0,
        })
        .unwrap(),
        "ok\n"
    );
    assert_eq!(
        decode_docker_text(SubprocessOut {
            code: Some(1),
            stdout: Vec::new(),
            stderr_bytes: 0,
        })
        .unwrap_err()
        .reason,
        "docker_command_nonzero"
    );
    assert_eq!(
        decode_docker_text(SubprocessOut {
            code: Some(0),
            stdout: vec![0xff, 0xfe],
            stderr_bytes: 0,
        })
        .unwrap_err()
        .reason,
        "docker_output_non_utf8"
    );

    check_visudo_exit(SubprocessOut {
        code: Some(0),
        stdout: Vec::new(),
        stderr_bytes: 0,
    })
    .unwrap();
    assert_eq!(
        check_visudo_exit(SubprocessOut {
            code: Some(1),
            stdout: Vec::new(),
            stderr_bytes: 0,
        })
        .unwrap_err()
        .reason,
        "sudoers_syntax_invalid"
    );

    check_docker_available_exit(SubprocessOut {
        code: Some(0),
        stdout: Vec::new(),
        stderr_bytes: 0,
    })
    .unwrap();
    assert_eq!(
        check_docker_available_exit(SubprocessOut {
            code: Some(1),
            stdout: Vec::new(),
            stderr_bytes: 0,
        })
        .unwrap_err()
        .reason,
        "docker_daemon_unavailable"
    );

    let expired = OperationBudget::with_caps(
        Duration::from_millis(1),
        Duration::from_millis(1),
        Duration::from_millis(1),
    );
    std::thread::sleep(Duration::from_millis(5));
    assert_eq!(
        run_docker_text(&["--version"], expired).unwrap_err().status,
        DeployStatus::Unknown
    );
    assert_eq!(
        run_visudo_check(std::path::Path::new("/nonexistent/sudoers"), expired)
            .unwrap_err()
            .status,
        DeployStatus::Unknown
    );
    assert_eq!(
        docker_available_check(expired).unwrap_err().status,
        DeployStatus::Unknown
    );
    let _ = run_visudo_check(
        std::path::Path::new("/nonexistent/sudoers"),
        OperationBudget::new(),
    );
    let _ = docker_available_check(OperationBudget::new());
}
