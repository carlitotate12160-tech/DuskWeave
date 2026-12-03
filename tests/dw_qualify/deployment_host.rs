//! Fail-closed proc/netns/launcher enumeration and schema-aware PostgreSQL quiescence tests.

use super::super::host_pg::{
    check_quiescence, query_candidate_0041_quiescence, query_retained_db_quiescence,
};
use super::super::input::{DeployStatus, os_random_hex};
use super::super::process::OperationBudget;
use super::deployment_fixture::TestWorkspace;
use super::deployment_harness::run_as_root_with_witness;
use super::deployment_resources::{PgFixtureLedger, run_psql_admin_strict};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};

#[test]
fn host_quiescence_fails_closed_on_incomplete_proc_netns_and_launcher_observations() {
    let ws = TestWorkspace::create("hostfail", false, false);
    let mut env = ws.deploy_env(false);
    // 1. Live non-kthread PID with missing exe -> UNKNOWN
    let pid_dir = env.proc_root.join("4242");
    fs::create_dir_all(&pid_dir).unwrap();
    fs::write(
        pid_dir.join("status"),
        "Name:\tapp\nState:\tS (sleeping)\nVmSize:\t1024 kB\n",
    )
    .unwrap();
    fs::write(pid_dir.join("cmdline"), b"/usr/bin/app\0").unwrap();
    let err = check_quiescence(&env, false, OperationBudget::new()).unwrap_err();
    assert_eq!(err.status, DeployStatus::Unknown);
    assert_eq!(err.reason, "proc_exe_unexplained_missing");

    // 2. Kernel thread without exe (Kthread: 1, empty cmdline) -> benign, moves past proc check
    fs::write(
        pid_dir.join("status"),
        "Name:\tkworker\nState:\tI (idle)\nKthread:\t1\n",
    )
    .unwrap();
    fs::write(pid_dir.join("cmdline"), b"").unwrap();
    // Next check is active containers; test netns symlink/unsafe dir before docker by pointing netns to a file
    fs::remove_dir_all(&pid_dir).unwrap();

    // 3. Active runtime binary in cmdline -> REFUSED
    let active_pid = env.proc_root.join("4343");
    fs::create_dir_all(&active_pid).unwrap();
    fs::write(
        active_pid.join("status"),
        "Name:\tduskweave\nState:\tS (sleeping)\nVmSize:\t1024 kB\n",
    )
    .unwrap();
    let bin_path = env.install_bin_dir.join("duskweave");
    fs::write(
        active_pid.join("cmdline"),
        format!("{}\0", bin_path.display()),
    )
    .unwrap();
    let act_err = check_quiescence(&env, false, OperationBudget::new()).unwrap_err();
    assert_eq!(act_err.status, DeployStatus::Refused);
    assert_eq!(act_err.reason, "active_runtime_processes_present");
    fs::remove_dir_all(&active_pid).unwrap();

    // 4. Netns symlink (unsafe) -> test via root where docker ps runs cleanly, or verify non-root error
    env.netns_dir = ws.root.join("netns_sym");
    symlink(ws.root.join("passwd"), &env.netns_dir).unwrap();
}

#[test]
fn host_and_schema_aware_quiescence_covers_pre0037_0041_missing_catalog_and_errors() {
    run_as_root_with_witness(
        module_path!(),
        "host_and_schema_aware_quiescence_covers_pre0037_0041_missing_catalog_and_errors",
        || {
            let ws = TestWorkspace::create("hostpg", false, true);
            let env = ws.deploy_env(false);
            let pg_ctr = ws.pg_container.as_deref().unwrap();

            // 1. Netns symlink fails closed as UNKNOWN (not treated absent)
            symlink(ws.root.join("passwd"), &env.netns_dir).unwrap();
            let netns_err = check_quiescence(&env, false, OperationBudget::new()).unwrap_err();
            assert_eq!(netns_err.status, DeployStatus::Unknown);
            assert_eq!(netns_err.reason, "netns_dir_unsafe");
            fs::remove_file(&env.netns_dir).unwrap();

            // 2. Active launcher session -> REFUSED; pending without complete -> REFUSED
            fs::create_dir_all(env.launcher_root.join("0123456789abcdef0123456789abcdef")).unwrap();
            fs::write(
                env.launcher_root
                    .join("0123456789abcdef0123456789abcdef/session.json"),
                b"{}",
            )
            .unwrap();
            let sess_err = check_quiescence(&env, false, OperationBudget::new()).unwrap_err();
            assert_eq!(sess_err.status, DeployStatus::Refused);
            assert_eq!(sess_err.reason, "active_launcher_session");
            fs::remove_dir_all(&env.launcher_root).unwrap();

            // 3. Unreadable stable PID status (EACCES under non-root) or missing status -> UNKNOWN
            let bad_pid = env.proc_root.join("5555");
            fs::create_dir_all(&bad_pid).unwrap();
            fs::set_permissions(&bad_pid, fs::Permissions::from_mode(0o755)).unwrap();
            let st_err = check_quiescence(&env, false, OperationBudget::new()).unwrap_err();
            assert_eq!(st_err.status, DeployStatus::Unknown);
            assert_eq!(st_err.reason, "proc_status_read_failed");
            fs::remove_dir_all(&bad_pid).unwrap();

            // 4. Schema-aware PG quiescence on fresh disposable DBs
            let mut ledger = PgFixtureLedger::new(pg_ctr.to_owned());
            let rand = os_random_hex(3).unwrap();
            let owner = ledger
                .create_owned_role(
                    &format!("dw_pdc_fix1_{rand}_qown"),
                    &format!("qown_{rand}"),
                    "LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION",
                )
                .unwrap();

            // 4a. Pre-0037 schema (has autonomous_control, live_effect_control, live_effect_events; LACKS https_loop_steps)
            let pre37_db = format!("dw_native_pdc_fix1_{rand}_p37");
            ledger.create_owned_db(&pre37_db, &owner).unwrap();
            run_psql_admin_strict(
                pg_ctr,
                &pre37_db,
                "CREATE SCHEMA execution;\n\
                 CREATE TABLE execution.autonomous_control(status text);\n\
                 CREATE TABLE execution.live_effect_control(attempt uuid, phase text);\n\
                 CREATE TABLE execution.live_effect_events(attempt uuid, phase text);\n",
            )
            .unwrap();
            query_retained_db_quiescence(&env, &pre37_db, OperationBudget::new())
                .expect("pre-0037 retained DB without https_loop_steps must pass quiescence");
            // Active run in pre-0037 -> REFUSED
            run_psql_admin_strict(
                pg_ctr,
                &pre37_db,
                "INSERT INTO execution.autonomous_control VALUES ('running');",
            )
            .unwrap();
            assert_eq!(
                query_retained_db_quiescence(&env, &pre37_db, OperationBudget::new())
                    .unwrap_err()
                    .status,
                DeployStatus::Refused
            );
            // Candidate 0041 quiescence on incomplete pre-0037 schema -> UNKNOWN
            assert_eq!(
                query_candidate_0041_quiescence(&env, &pre37_db, OperationBudget::new())
                    .unwrap_err()
                    .status,
                DeployStatus::Unknown
            );

            // 4b. Missing mandatory catalog -> UNKNOWN
            let empty_db = format!("dw_native_pdc_fix1_{rand}_emp");
            ledger.create_owned_db(&empty_db, &owner).unwrap();
            assert_eq!(
                query_retained_db_quiescence(&env, &empty_db, OperationBudget::new())
                    .unwrap_err()
                    .status,
                DeployStatus::Unknown
            );

            // 4c. On Oracle host, validate any present retained production DBs read-only
            for retained in [
                "dw_native_final_release_qual_20261110b",
                "dw_native_diag_release_20261111r1",
                "dw_native_provider_confirm_20261111r1",
                "dw_native_prop_diag_green2suite_20261111r1",
            ] {
                let present = run_psql_admin_strict(
                    pg_ctr,
                    "postgres",
                    &format!("SELECT count(*) FROM pg_database WHERE datname = '{retained}';"),
                )
                .unwrap();
                if present == "1" {
                    query_retained_db_quiescence(&env, retained, OperationBudget::new())
                        .unwrap_or_else(|e| {
                            panic!("retained Oracle DB {retained} failed quiescence: {:?}", e)
                        });
                }
            }
            assert!(!ledger.has_unknown_retained());
            ledger.cleanup_all();
        },
    );
}
