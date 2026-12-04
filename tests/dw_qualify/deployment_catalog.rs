//! Real-PG signature, role, secret-logging, atomic-migration, closed-DB, and bounded probe-worker tests.

use super::super::catalog::verify_catalog_and_logins;
use super::super::input::{DeployError, DeployStatus, os_random_hex, system_now_ms};
use super::super::migrations::parse_one_proc;
use super::super::probe_worker::{
    PROBE_FRAME_PREFIX, execute_probe_from_stdin, parse_and_validate_probe_frame,
};
use super::super::process::{OperationBudget, run_bounded_cmd};
use super::super::process_io::SubprocessOut;
use super::super::provision::{
    apply_single_migration, build_create_closed_db_sql, build_role_transaction_sql,
};
use super::super::provision_custody::{CANONICAL_ROLE_SPECS, OwnerCustodyDoc, build_custody_doc};
use super::super::{run_prepare, test_hooks};
use super::deployment_fixture::TestWorkspace;
use super::deployment_harness::{
    canonical_test_name, emit_completion_witness, resolve_exact_test_name, run_as_root_with_witness,
};
use super::deployment_privileges::assert_pg_connect_denied_with_working_control;
use super::deployment_resources::{OwnedTempDir, PgFixtureLedger, run_psql_admin_strict};
use rustix::fs::Mode;
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::path::Path;
use std::process::{Command, Stdio};

const PROBE_MODE_ENV: &str = "TEST_PDC_PROBE_MODE";
const FIXED_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

fn build_probe_child_cmd(
    exe: &Path,
    exact: &str,
    witness_path: &Path,
    token: &str,
    prof_path: Option<&Path>,
) -> Command {
    let mut cmd = Command::new(exe);
    cmd.env_clear()
        .env("PATH", FIXED_PATH)
        .env("RUST_TEST_THREADS", "1")
        .env(PROBE_MODE_ENV, "1")
        .env("TEST_PDC_WITNESS_PATH", witness_path)
        .env("TEST_PDC_WITNESS_TOKEN", token)
        .env("TEST_PDC_WITNESS_SCENARIO", exact);
    if let Some(p) = prof_path {
        cmd.env("LLVM_PROFILE_FILE", p);
    }
    cmd.args(["--exact", exact, "--nocapture"]);
    cmd
}

fn verify_probe_witness_file(
    witness_path: &Path,
    exact: &str,
    token: &str,
) -> Result<(), DeployError> {
    let raw =
        fs::read(witness_path).map_err(|_| DeployError::unknown("pg_probe_witness_missing"))?;
    let val: serde_json::Value = serde_json::from_slice(&raw)
        .map_err(|_| DeployError::unknown("pg_probe_witness_malformed"))?;
    if (val["scenario"].as_str(), val["token"].as_str()) != (Some(exact), Some(token)) {
        return Err(DeployError::unknown("pg_probe_witness_mismatch"));
    }
    Ok(())
}

fn resolve_probe_child_target() -> Result<(std::path::PathBuf, String), DeployError> {
    let exe =
        std::env::current_exe().map_err(|_| DeployError::unknown("pg_probe_current_exe_failed"))?;
    let expected = canonical_test_name(module_path!(), "internal_pg_probe_child_entrypoint");
    let exact = resolve_exact_test_name(&exe, &expected)
        .map_err(|_| DeployError::unknown("pg_probe_inventory_mismatch"))?;
    Ok((exe, exact))
}

pub(in super::super) fn run_test_probe_child_command(
    req_file: File,
    prof_path: Option<&Path>,
    budget: OperationBudget,
) -> Result<SubprocessOut, DeployError> {
    let (exe, exact) = resolve_probe_child_target()?;
    let witness_dir = OwnedTempDir::new("probe_witness");
    let witness_path = witness_dir.path().join("witness.json");
    let token = os_random_hex(16)?;
    let timeout = budget.child_timeout()?;
    let cmd = build_probe_child_cmd(&exe, &exact, &witness_path, &token, prof_path);
    let out = run_bounded_cmd(
        cmd,
        Stdio::from(req_file),
        timeout,
        budget.reap_grace(),
        "pg_probe",
    )?;
    verify_probe_witness_file(&witness_path, &exact, &token)?;
    Ok(out)
}

#[test]
fn internal_pg_probe_child_entrypoint() {
    let exact = canonical_test_name(module_path!(), "internal_pg_probe_child_entrypoint");
    if std::env::var(PROBE_MODE_ENV).ok().as_deref() == Some("1") {
        rustix::process::umask(Mode::from_bits_truncate(0o022));
        let resp = execute_probe_from_stdin();
        let line = serde_json::to_string(&resp).expect("serialize probe response");
        println!("{PROBE_FRAME_PREFIX}{line}");
        emit_completion_witness(&exact);
        if !resp.ok {
            // Match the production CLI status while retaining its frame and profile.
            std::process::exit(1);
        }
        return;
    }
    let ws = TestWorkspace::create("probe_frame", false, false);
    let env = ws.deploy_env(false);
    let doc = build_custody_doc("11111111-1111-4111-8111-111111111111", &env, "abcd").unwrap();
    assert_eq!(
        parse_and_validate_probe_frame(b"no frame here\n", &doc, DeployStatus::Refused)
            .unwrap_err()
            .reason,
        "pg_probe_frame_missing"
    );
    let bad_extra = format!(
        "{PROBE_FRAME_PREFIX}{{\"ok\":true,\"qualification_ref\":\"{}\",\"database\":\"{}\",\"probed_roles\":{{}},\"error_status\":null,\"error_reason\":null,\"extra\":1}}\n",
        doc.qualification_ref, doc.database
    );
    assert_eq!(
        parse_and_validate_probe_frame(bad_extra.as_bytes(), &doc, DeployStatus::Refused)
            .unwrap_err()
            .reason,
        "pg_probe_frame_malformed"
    );
    let missing_roles = format!(
        "{PROBE_FRAME_PREFIX}{{\"ok\":true,\"qualification_ref\":\"{}\",\"database\":\"{}\",\"probed_roles\":{{\"admin\":\"a\"}},\"error_status\":null,\"error_reason\":null}}\n",
        doc.qualification_ref, doc.database
    );
    assert_eq!(
        parse_and_validate_probe_frame(missing_roles.as_bytes(), &doc, DeployStatus::Refused)
            .unwrap_err()
            .reason,
        "pg_probe_roles_incomplete"
    );
}

#[test]
fn secret_logging_preamble_and_signature_parser_reject_unsupported_shapes() {
    let ws = TestWorkspace::create("logsql", false, false);
    let env = ws.deploy_env(false);
    let doc = build_custody_doc("11111111-1111-4111-8111-111111111111", &env, "ab12").unwrap();
    let (role_sql, new_groups) =
        build_role_transaction_sql(&doc, &BTreeSet::new(), "dw_pdc_op:test:ab12").unwrap();
    assert_eq!(new_groups.len(), 6);
    let db_sql = build_create_closed_db_sql(&doc);
    for needle in [
        "SET log_statement = 'none';",
        "SET log_min_error_statement = 'panic';",
        "SET log_min_duration_statement = -1;",
        "SET log_min_duration_sample = -1;",
        "SET log_statement_sample_rate = 0;",
        "SET log_transaction_sample_rate = 0;",
        "BEGIN;",
        "COMMENT ON ROLE",
        "COMMIT;",
        "role_tx_committed:ok",
    ] {
        assert!(role_sql.contains(needle), "missing {needle} in role SQL");
    }
    assert!(db_sql.contains("ALLOW_CONNECTIONS false;"));
    assert!(db_sql.contains("SET log_statement = 'none';"));
    let bad_out = "execution.bad_fn(OUT x text) RETURNS void LANGUAGE sql SET search_path = pg_catalog AS $$ SELECT 1; $$";
    assert!(
        parse_one_proc(bad_out, 0)
            .unwrap_err()
            .reason
            .starts_with("migration_func_unsupported_arg_mode")
    );
    let bad_ret = "execution.bad_ret(x text) RETURNS SETOF text LANGUAGE sql SET search_path = pg_catalog AS $$ SELECT x; $$";
    assert!(
        parse_one_proc(bad_ret, 0)
            .unwrap_err()
            .reason
            .starts_with("migration_func_unsupported_return")
    );
}

#[test]
fn closed_db_fencing_group_member_refusal_atomic_migration_and_signature_drift() {
    run_as_root_with_witness(
        module_path!(),
        "closed_db_fencing_group_member_refusal_atomic_migration_and_signature_drift",
        || {
            // 1. Failure before ALLOW_CONNECTIONS leaves DB closed (datallowconn = false)
            {
                let ws = TestWorkspace::create("closeddb", true, true);
                let env = ws.deploy_env(false);
                let pg_ctr = ws.pg_container.as_deref().unwrap();
                let now_ms = system_now_ms().unwrap();
                let arg_s = ws.prepare_arg_strings(now_ms);
                let args: Vec<&str> = arg_s.iter().map(String::as_str).collect();
                test_hooks::set_fail_stage(Some("before_db_acl_fence".to_owned()));
                let err = run_prepare(&args, &env).unwrap_err();
                test_hooks::set_fail_stage(None);
                assert_eq!(err.status, DeployStatus::Incomplete);
                let allow_conn = run_psql_admin_strict(
                    pg_ctr,
                    "postgres",
                    &format!(
                        "SELECT datallowconn::text FROM pg_database WHERE datname = '{}';",
                        env.database
                    ),
                )
                .unwrap();
                assert_eq!(allow_conn, "false");
            }

            // 2. Full prepared DB: unrelated dw_runtime member refused, collision sentinel survives cleanup,
            //    signature/overload/config/terrain errors rejected, atomic early migration leaves no partial objects.
            let ws = TestWorkspace::create("catneg", true, true);
            let env = ws.deploy_env(false);
            let pg_ctr = ws.pg_container.as_deref().unwrap();
            let rand = os_random_hex(3).unwrap();
            let mut extra_ledger = PgFixtureLedger::new(pg_ctr.to_owned());
            let sentinel_name = format!("{}x_sentinel_{rand}", env.role_prefix);
            let sentinel_pw = os_random_hex(12).unwrap();
            let sentinel_rec = extra_ledger
                .create_owned_role(
                    &sentinel_name,
                    &format!("fix1_sentinel_{rand}"),
                    &format!("LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION INHERIT NOBYPASSRLS PASSWORD '{sentinel_pw}'"),
                )
                .expect("create sentinel role");

            let now_ms = system_now_ms().unwrap();
            let arg_s = ws.prepare_arg_strings(now_ms);
            let args: Vec<&str> = arg_s.iter().map(String::as_str).collect();
            let summary = run_prepare(&args, &env).expect("prepare succeeds");
            assert_eq!(summary.status, "PREPARED_UNAPPLIED");

            // Grant dw_runtime to sentinel (unrelated login in canonical group) -> STILL CANNOT connect!
            run_psql_admin_strict(
                pg_ctr,
                "postgres",
                &format!("GRANT dw_runtime TO {sentinel_name};"),
            )
            .unwrap();
            assert_pg_connect_denied_with_working_control(
                &env,
                &mut extra_ledger,
                &sentinel_rec,
                &sentinel_pw,
            );

            let custody: OwnerCustodyDoc = serde_json::from_str(
                &fs::read_to_string(ws.config_root.join("owner-custody.json")).unwrap(),
            )
            .unwrap();

            // 2a. Unexpected extra proconfig entry -> REFUSED
            run_psql_admin_strict(
                pg_ctr,
                &env.database,
                &format!(
                    "SET ROLE {}; ALTER FUNCTION execution.run_stop(uuid) SET work_mem = '8MB';",
                    custody.admin_role
                ),
            )
            .unwrap();
            let cfg_err = verify_catalog_and_logins(
                &env,
                &custody,
                DeployStatus::Refused,
                OperationBudget::new(),
            )
            .unwrap_err();
            assert_eq!(
                cfg_err.reason,
                "proc_definition_mismatch:execution.run_stop"
            );
            run_psql_admin_strict(
                pg_ctr,
                &env.database,
                &format!(
                    "SET ROLE {}; ALTER FUNCTION execution.run_stop(uuid) RESET work_mem;",
                    custody.admin_role
                ),
            )
            .unwrap();

            // 2b. Unexpected overload on one of the 29 procs -> REFUSED
            run_psql_admin_strict(
                pg_ctr,
                &env.database,
                &format!(
                    "SET ROLE {}; CREATE FUNCTION execution.run_stop(r uuid, extra text) RETURNS void LANGUAGE sql SET search_path = pg_catalog, pg_temp AS $$ SELECT; $$;",
                    custody.admin_role
                ),
            )
            .unwrap();
            let ov_err = verify_catalog_and_logins(
                &env,
                &custody,
                DeployStatus::Refused,
                OperationBudget::new(),
            )
            .unwrap_err();
            assert_eq!(ov_err.reason, "proc_count_mismatch:execution.run_stop");
            run_psql_admin_strict(
                pg_ctr,
                &env.database,
                "DROP FUNCTION execution.run_stop(uuid, text);",
            )
            .unwrap();

            // 2b. Same-arity wrong-type replacement (changes ONLY type, keeps body/lang/secdef/name/ACL) -> proc_signature_mismatch
            let mut admin_client = super::super::catalog_probes::connect_login(
                &custody.admin_dsn,
                "admin",
                DeployStatus::Refused,
            )
            .expect("admin connects for exact prosrc");
            let run_stop_body: String = admin_client
                .query_one(
                    "SELECT p.prosrc FROM pg_catalog.pg_proc p \
                     JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
                     WHERE n.nspname = 'execution' AND p.proname = 'run_stop'",
                    &[],
                )
                .expect("query exact run_stop prosrc")
                .try_get(0)
                .expect("decode run_stop prosrc");
            drop(admin_client);
            run_psql_admin_strict(
                pg_ctr,
                &env.database,
                &format!(
                    "SET ROLE {}; DROP FUNCTION execution.run_stop(uuid); \
                     CREATE FUNCTION execution.run_stop(r text) RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $dw_body${run_stop_body}$dw_body$; \
                     REVOKE ALL ON FUNCTION execution.run_stop(text) FROM PUBLIC; \
                     GRANT EXECUTE ON FUNCTION execution.run_stop(text) TO dw_m1_broker;",
                    custody.admin_role
                ),
            )
            .unwrap();
            let sig_err = verify_catalog_and_logins(
                &env,
                &custody,
                DeployStatus::Refused,
                OperationBudget::new(),
            )
            .unwrap_err();
            assert_eq!(
                sig_err.reason, "proc_signature_mismatch:execution.run_stop",
                "wrong-type-only drift must fail with exact proc_signature_mismatch"
            );
            run_psql_admin_strict(
                pg_ctr,
                &env.database,
                &format!(
                    "SET ROLE {}; DROP FUNCTION execution.run_stop(text); \
                     CREATE FUNCTION execution.run_stop(r uuid) RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $dw_body${run_stop_body}$dw_body$; \
                     REVOKE ALL ON FUNCTION execution.run_stop(uuid) FROM PUBLIC; \
                     GRANT EXECUTE ON FUNCTION execution.run_stop(uuid) TO dw_m1_broker;",
                    custody.admin_role
                ),
            )
            .unwrap();

            // 2c. Atomic early migration middle-statement failure leaves zero partial objects
            let bad_early = "CREATE TABLE execution.dw_atomic_canary(id int);\nSELECT 1/0;\n";
            let mig_err = apply_single_migration(
                &env,
                &custody.admin_role,
                "0008",
                bad_early,
                OperationBudget::new(),
            )
            .unwrap_err();
            assert_eq!(mig_err.reason, "migration_failed:0008");
            let canary = run_psql_admin_strict(
                pg_ctr,
                &env.database,
                "SELECT COALESCE(to_regclass('execution.dw_atomic_canary')::text, 'absent');",
            )
            .unwrap();
            assert_eq!(canary, "absent");

            // 2d. Terrain probe distinguishes 42501, 57014, and 42883 (never treats arbitrary error as positive)
            run_psql_admin_strict(
                pg_ctr,
                &env.database,
                &format!(
                    "SET ROLE {}; REVOKE EXECUTE ON FUNCTION terrain.accept_https_observation(jsonb, text, jsonb, uuid) FROM dw_m1_terrain;",
                    custody.admin_role
                ),
            )
            .unwrap();
            let t42501 = super::super::catalog_probes::probe_login_capabilities(
                &custody,
                DeployStatus::Refused,
            )
            .unwrap_err();
            assert_eq!(t42501.reason, "terrain_probe_unexpected_error:42501");

            run_psql_admin_strict(
                pg_ctr,
                &env.database,
                &format!(
                    "SET ROLE {}; GRANT EXECUTE ON FUNCTION terrain.accept_https_observation(jsonb, text, jsonb, uuid) TO dw_m1_terrain; \
                     CREATE OR REPLACE FUNCTION terrain.accept_https_observation(req jsonb, req_hash text, payload jsonb, reg_op uuid) \
                     RETURNS jsonb LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$ BEGIN RAISE EXCEPTION 'canceled' USING ERRCODE = '57014'; END $$;",
                    custody.admin_role
                ),
            )
            .unwrap();
            let t57014 = super::super::catalog_probes::probe_login_capabilities(
                &custody,
                DeployStatus::Refused,
            )
            .unwrap_err();
            assert_eq!(t57014.reason, "terrain_probe_unexpected_error:57014");

            run_psql_admin_strict(
                pg_ctr,
                &env.database,
                &format!(
                    "SET ROLE {}; DROP FUNCTION terrain.accept_https_observation(jsonb, text, jsonb, uuid);",
                    custody.admin_role
                ),
            )
            .unwrap();
            let t42883_sib = super::super::catalog_probes::probe_login_capabilities(
                &custody,
                DeployStatus::Refused,
            )
            .unwrap_err();
            assert_eq!(t42883_sib.reason, "unexpected_acl_error:broker");
            let t42883 = super::super::catalog_probes::probe_single_login(
                &custody,
                "terrain",
                DeployStatus::Refused,
            )
            .unwrap_err();
            assert_eq!(t42883.reason, "terrain_probe_unexpected_error:42883");

            // Drop ws first -> proves sentinel survives ws cleanup unchanged!
            let ctr_owned = pg_ctr.to_owned();
            drop(ws);
            let sentinel_exists = run_psql_admin_strict(
                &ctr_owned,
                "postgres",
                &format!("SELECT count(*) FROM pg_roles WHERE rolname = '{sentinel_name}';"),
            )
            .unwrap();
            assert_eq!(
                sentinel_exists, "1",
                "collision sentinel must survive ws cleanup"
            );
            // Explicit check that all 6 canonical groups still exist (never dropped)
            let grp_csv = CANONICAL_ROLE_SPECS
                .iter()
                .map(|s| format!("'{}'", s.group))
                .collect::<Vec<_>>()
                .join(",");
            let grp_cnt = run_psql_admin_strict(
                &ctr_owned,
                "postgres",
                &format!("SELECT count(*) FROM pg_roles WHERE rolname IN ({grp_csv});"),
            )
            .unwrap();
            assert_eq!(grp_cnt, "6");
            extra_ledger.cleanup_all();
        },
    );
}
