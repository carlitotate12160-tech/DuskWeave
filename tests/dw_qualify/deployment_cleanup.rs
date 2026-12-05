//! Live-PG ownership, collision, partial-setup, and cleanup disposition regressions.

use super::super::input::{DeployStatus, os_random_hex, system_now_ms};
use super::super::process::OperationBudget;
use super::super::provision::acquisition::{
    parse_and_validate_db_acquisition, parse_and_validate_role_acquisitions,
    validate_bootstrap_principals,
};
use super::super::provision::{check_pg_preconditions, create_roles_and_closed_db};
use super::super::provision_custody::{CANONICAL_ROLE_SPECS, OwnerCustodyDoc, build_custody_doc};
use super::super::{run_prepare, test_hooks};
use super::deployment_fixture::TestWorkspace;
use super::deployment_harness::run_as_root_with_witness;
use super::deployment_resources::{
    OwnedPgFixture, OwnedRoleRecord, PgFixtureLedger, attach_pg_observer, run_psql_admin_strict,
    run_unknown_fault_case,
};
use std::fs;
use std::sync::{Arc, Mutex};

struct SentinelSet {
    ledger: PgFixtureLedger,
    db_name: String,
    db_oid: u32,
    role_prefix: String,
    admin: OwnedRoleRecord,
    roles: Vec<OwnedRoleRecord>,
    marker: String,
    admin_pw: String,
}

fn create_sentinel_set(pg_ctr: &str) -> SentinelSet {
    let rand = os_random_hex(3).expect("sentinel rand");
    let role_prefix = format!("dw_pdc_fix2_s_{rand}");
    let db_name = format!("dw_native_pdc_fix2_s_{rand}");
    let marker = format!("fix2_sentinel_{rand}");
    let admin_pw = os_random_hex(12).expect("sentinel pw");
    let mut ledger = PgFixtureLedger::new(pg_ctr.to_owned());
    let admin_attrs = format!(
        "LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION INHERIT NOBYPASSRLS PASSWORD '{admin_pw}'"
    );
    let admin = ledger
        .create_owned_role(&format!("{role_prefix}_abcd_admin"), &marker, &admin_attrs)
        .expect("create sentinel admin");
    let mut roles = vec![admin.clone()];
    for spec in &CANONICAL_ROLE_SPECS {
        let r_pw = os_random_hex(12).expect("sentinel login pw");
        let attrs = format!(
            "LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION INHERIT NOBYPASSRLS PASSWORD '{r_pw}'"
        );
        let rec = ledger
            .create_owned_role(&format!("{role_prefix}_abcd_{}", spec.key), &marker, &attrs)
            .expect("create sentinel login");
        roles.push(rec);
    }
    let db_rec = ledger
        .create_owned_db(&db_name, &admin)
        .expect("create sentinel db");
    run_psql_admin_strict(
        pg_ctr,
        &db_name,
        "CREATE TABLE public.sentinel_data(val text NOT NULL); INSERT INTO public.sentinel_data VALUES ('must_survive');",
    )
    .expect("seed sentinel table");
    SentinelSet {
        ledger,
        db_name,
        db_oid: db_rec.oid,
        role_prefix,
        admin,
        roles,
        marker,
        admin_pw,
    }
}

fn assert_sentinels_intact(
    pg_ctr: &str,
    sentinels: &SentinelSet,
    client: &mut postgres::Client,
    session_pid: i32,
) {
    let db_row = run_psql_admin_strict(
        pg_ctr,
        "postgres",
        &format!(
            "SELECT oid::text || '|' || datdba::text FROM pg_database WHERE datname = '{}';",
            sentinels.db_name
        ),
    )
    .unwrap();
    assert_eq!(
        db_row,
        format!("{}|{}", sentinels.db_oid, sentinels.admin.oid),
        "sentinel DB must survive unproven fixture drop with original OID and owner"
    );
    for role in &sentinels.roles {
        let role_row = run_psql_admin_strict(
            pg_ctr,
            "postgres",
            &format!("SELECT oid::text || '|' || COALESCE(shobj_description(oid, 'pg_authid'), '') FROM pg_roles WHERE rolname = '{}';", role.name),
        )
        .unwrap();
        assert_eq!(role_row, format!("{}|{}", role.oid, sentinels.marker));
    }
    let data = run_psql_admin_strict(
        pg_ctr,
        &sentinels.db_name,
        "SELECT val FROM public.sentinel_data;",
    )
    .unwrap();
    assert_eq!(data, "must_survive");
    let pid_alive = run_psql_admin_strict(
        pg_ctr,
        "postgres",
        &format!(
            "SELECT count(*) FROM pg_stat_activity WHERE pid = {session_pid} AND datname = '{}';",
            sentinels.db_name
        ),
    )
    .unwrap();
    assert_eq!(
        pid_alive, "1",
        "live session on sentinel DB must not be terminated"
    );
    assert_eq!(
        client.query_one("SELECT 1", &[]).unwrap().get::<_, i32>(0),
        1
    );
}

fn pg_role_count(pg_ctr: &str, prefix: &str) -> String {
    run_psql_admin_strict(
        pg_ctr,
        "postgres",
        &format!("SELECT count(*) FROM pg_roles WHERE rolname LIKE '{prefix}_%';"),
    )
    .unwrap()
}

fn pg_db_count(pg_ctr: &str, db_name: &str) -> String {
    run_psql_admin_strict(
        pg_ctr,
        "postgres",
        &format!("SELECT count(*) FROM pg_database WHERE datname = '{db_name}';"),
    )
    .unwrap()
}

#[test]
fn cleanup_preserves_preexisting_exact_name_sentinels_under_refused_or_faulted_setup() {
    run_as_root_with_witness(
        module_path!(),
        "cleanup_preserves_preexisting_exact_name_sentinels_under_refused_or_faulted_setup",
        || {
            let mut ws = TestWorkspace::create("col_sent", true, true);
            let pg_ctr = ws.pg_container.clone().unwrap();
            let original_env = ws.deploy_env(false);
            fs::create_dir_all(original_env.lock_path.parent().unwrap()).unwrap();
            let groups = assert_successful_setup_control(&ws, "abcd");
            let mut sentinels = create_sentinel_set(&pg_ctr);
            let dsn = format!(
                "postgres://{}:{}@127.0.0.1:5432/{}",
                sentinels.admin.name, sentinels.admin_pw, sentinels.db_name
            );
            let mut client = postgres::Client::connect(&dsn, postgres::NoTls)
                .expect("open live sentinel session");
            let session_pid: i32 = client
                .query_one("SELECT pg_backend_pid()", &[])
                .unwrap()
                .get(0);

            let mut env = ws.deploy_env(false);
            env.database = sentinels.db_name.clone();
            env.role_prefix = sentinels.role_prefix.clone();
            ws.pg_ledger = Some(OwnedPgFixture::attach(
                &pg_ctr,
                &env.database,
                &env.role_prefix,
            ));
            let observed = ws.pg_ledger.as_ref().unwrap().ledger.clone();
            assert_observer_scope(&env);
            let arg_s = ws.prepare_arg_strings(system_now_ms().unwrap());
            let args: Vec<&str> = arg_s.iter().map(String::as_str).collect();
            let ref_err = run_prepare(&args, &env).unwrap_err();
            assert_eq!(ref_err.status, DeployStatus::Refused);
            assert_eq!(ref_err.reason, "database_collision");

            let doc =
                build_custody_doc("11111111-1111-4111-8111-111111111111", &env, "abcd").unwrap();
            let col_err = create_roles_and_closed_db(&env, &doc, &groups, OperationBudget::new())
                .unwrap_err();
            assert_eq!(col_err.status, DeployStatus::Unknown);
            assert_eq!(col_err.reason, "pg_role_tx_failed:psql_script_error");
            assert!(observed.lock().unwrap().recorded_roles().is_empty());
            assert!(observed.lock().unwrap().recorded_dbs().is_empty());

            drop(ws);
            assert_sentinels_intact(&pg_ctr, &sentinels, &mut client, session_pid);

            drop(client);
            sentinels.ledger.cleanup_all();
            assert!(!sentinels.ledger.has_unknown_retained());
            assert_eq!(pg_db_count(&pg_ctr, &sentinels.db_name), "0");
            assert_eq!(pg_role_count(&pg_ctr, &sentinels.role_prefix), "0");
        },
    );
}

fn build_valid_role_acq_lines(doc: &OwnerCustodyDoc, marker: &str) -> Vec<String> {
    let mut lines = vec![format!("role_acq|{}|1001|{marker}", doc.admin_role)];
    for (idx, spec) in CANONICAL_ROLE_SPECS.iter().enumerate() {
        lines.push(format!(
            "role_acq|{}|{}|{marker}",
            doc.logins[spec.key].role,
            1002 + idx
        ));
    }
    lines
}

fn assert_committed_role_acq_rejected(
    lines: &[String],
    doc: &OwnerCustodyDoc,
    marker: &str,
    reason: &str,
) {
    let out = format!("{}\nrole_tx_committed:ok\n", lines.join("\n"));
    let err = parse_and_validate_role_acquisitions(&out, doc, marker, vec![]).unwrap_err();
    assert_eq!(
        (err.status, err.reason.as_str()),
        (DeployStatus::Unknown, reason)
    );
}

#[test]
fn acquisition_validation_rejects_uncommitted_partial_wildcard_duplicate_and_owner_mismatch() {
    let ws = TestWorkspace::create("acq_unit", false, false);
    let env = ws.deploy_env(false);
    let doc = build_custody_doc("11111111-1111-4111-8111-111111111111", &env, "ab12").unwrap();
    let marker = "dw_pdc_op:11111111-1111-4111-8111-111111111111:ab12";
    let valid_lines = build_valid_role_acq_lines(&doc, marker);

    let full = format!("{}\nrole_tx_committed:ok\n", valid_lines.join("\n"));
    let batch =
        parse_and_validate_role_acquisitions(&full, &doc, marker, vec!["dw_runtime".to_owned()])
            .unwrap();
    assert_eq!((batch.admin_oid, batch.roles.len()), (1001, 7));

    let no_ack =
        parse_and_validate_role_acquisitions(&valid_lines.join("\n"), &doc, marker, vec![])
            .unwrap_err();
    assert_eq!(no_ack.reason, "role_tx_commit_unacknowledged");

    assert_committed_role_acq_rejected(&valid_lines[..6], &doc, marker, "role_acq_incomplete_set");
    let mut bad_role = valid_lines.clone();
    bad_role[1] = format!("role_acq|{}_wildcard|1002|{marker}", env.role_prefix);
    assert_committed_role_acq_rejected(&bad_role, &doc, marker, "role_acq_unexpected_role");
    let mut dup_oid = valid_lines.clone();
    dup_oid[1] = format!("role_acq|{}|1001|{marker}", doc.logins["core"].role);
    assert_committed_role_acq_rejected(&dup_oid, &doc, marker, "role_acq_duplicate_oid");
    let mut bad_marker = valid_lines;
    bad_marker[0] = format!("role_acq|{}|1001|wrong_opref", doc.admin_role);
    assert_committed_role_acq_rejected(&bad_marker, &doc, marker, "role_acq_marker_mismatch");

    let db_ok = format!("db_acq|{}|2001|1001\n", doc.database);
    let parsed_db = parse_and_validate_db_acquisition(&db_ok, &doc.database, 1001).unwrap();
    assert_eq!(parsed_db.oid, 2001);
    assert_eq!(
        parse_and_validate_db_acquisition(
            &format!("db_acq|{}|2001|9999\n", doc.database),
            &doc.database,
            1001
        )
        .unwrap_err()
        .reason,
        "db_acq_owner_mismatch"
    );
    assert_eq!(
        parse_and_validate_db_acquisition("db_acq|other_db|2001|1001\n", &doc.database, 1001)
            .unwrap_err()
            .reason,
        "db_acq_name_mismatch"
    );
    assert_eq!(
        parse_and_validate_db_acquisition("", &doc.database, 1001)
            .unwrap_err()
            .reason,
        "db_acq_row_count_invalid"
    );
    assert!(validate_bootstrap_principals(&doc, &batch, &parsed_db).is_ok());
    let mut bad_batch = batch.clone();
    bad_batch.retained_service_groups = vec!["noncanonical_grp".to_owned()];
    assert_eq!(
        validate_bootstrap_principals(&doc, &bad_batch, &parsed_db)
            .unwrap_err()
            .reason,
        "bootstrap_acquisition_invariant_failed"
    );
    let trailing = format!("{full}extra_line\n");
    assert_eq!(
        parse_and_validate_role_acquisitions(&trailing, &doc, marker, vec![])
            .unwrap_err()
            .reason,
        "role_acq_trailing_output_after_commit"
    );

    let ledger_a = Arc::new(Mutex::new(PgFixtureLedger::new("ctr".to_owned())));
    let ledger_b = Arc::new(Mutex::new(PgFixtureLedger::new("ctr".to_owned())));
    let _ga = attach_pg_observer(&doc.database, &doc.role_prefix, &ledger_a);
    let _gb = attach_pg_observer("other_db", "other_pfx", &ledger_b);
    super::super::observe_roles_acquired(&env, &batch);
    super::super::observe_db_acquired(&env, &parsed_db);
    assert_eq!(ledger_a.lock().unwrap().recorded_roles().len(), 7);
    assert_eq!(ledger_a.lock().unwrap().recorded_dbs().len(), 1);
    assert_eq!(
        ledger_a.lock().unwrap().retained_service_groups(),
        &["dw_runtime".to_owned()]
    );
    assert!(ledger_b.lock().unwrap().recorded_roles().is_empty());
    assert!(ledger_b.lock().unwrap().recorded_dbs().is_empty());
    ledger_a.lock().unwrap().cleanup_all();
    assert!(ledger_a.lock().unwrap().has_unknown_retained());
}

fn assert_observer_scope(env: &super::super::input::DeployEnv) {
    assert!(test_hooks::STATE.with(|s| {
        s.borrow()
            .acq_observers
            .iter()
            .any(|o| o.database == env.database && o.role_prefix == env.role_prefix)
    }));
}

fn assert_successful_setup_control(
    ws: &TestWorkspace,
    suffix: &str,
) -> std::collections::BTreeSet<String> {
    let env = ws.deploy_env(false);
    let groups = check_pg_preconditions(&env, suffix, OperationBudget::new()).unwrap();
    assert_observer_scope(&env);
    let doc = build_custody_doc("33333333-3333-4333-8333-333333333333", &env, "c011").unwrap();
    create_roles_and_closed_db(&env, &doc, &groups, OperationBudget::new()).unwrap();
    let ledger = ws.pg_ledger.as_ref().unwrap().ledger.clone();
    assert_eq!(ledger.lock().unwrap().recorded_roles().len(), 7);
    assert_eq!(ledger.lock().unwrap().recorded_dbs().len(), 1);
    ledger.lock().unwrap().cleanup_all();
    assert!(!ledger.lock().unwrap().has_unknown_retained());
    check_pg_preconditions(&env, suffix, OperationBudget::new()).unwrap()
}

fn check_rolled_back_role_collision(pg_ctr: &str) {
    let mut ws = TestWorkspace::create("rb_col", false, true);
    let env = ws.deploy_env(false);
    fs::create_dir_all(env.lock_path.parent().unwrap()).unwrap();
    let existing_groups = assert_successful_setup_control(&ws, "dead");
    let mut ext_ledger = PgFixtureLedger::new(pg_ctr.to_owned());
    let doc = build_custody_doc("44444444-4444-4444-8444-444444444444", &env, "dead").unwrap();
    let pre = ext_ledger
        .create_owned_role(&doc.logins["core"].role, "ext_keep", "LOGIN NOSUPERUSER")
        .unwrap();
    let err = create_roles_and_closed_db(&env, &doc, &existing_groups, OperationBudget::new())
        .unwrap_err();
    assert_eq!(err.status, DeployStatus::Unknown);
    assert_eq!(err.reason, "pg_role_tx_failed:psql_script_error");
    let ledger_arc = ws.pg_ledger.as_ref().unwrap().ledger.clone();
    assert!(ledger_arc.lock().unwrap().recorded_roles().is_empty());
    assert!(ledger_arc.lock().unwrap().recorded_dbs().is_empty());
    assert_eq!(run_psql_admin_strict(pg_ctr, "postgres", &format!(
        "SELECT oid::text || '|' || shobj_description(oid, 'pg_authid') FROM pg_roles WHERE rolname = '{}';", pre.name)).unwrap(), format!("{}|{}", pre.oid, pre.marker));
    ws.pg_ledger.take();
    assert_eq!(pg_role_count(pg_ctr, &env.role_prefix), "1");
    assert!(pre.oid > 0);
    ext_ledger.cleanup_all();
    assert_eq!(pg_role_count(pg_ctr, &env.role_prefix), "0");
}

#[test]
fn cleanup_handles_partial_setup_lost_ack_and_identity_mismatch_fail_closed() {
    run_as_root_with_witness(
        module_path!(),
        "cleanup_handles_partial_setup_lost_ack_and_identity_mismatch_fail_closed",
        || {
            let ctr = {
                let mut ws = TestWorkspace::create("p_roles", true, true);
                let env = ws.deploy_env(false);
                let pg_ctr = ws.pg_container.clone().unwrap();
                let arg_s = ws.prepare_arg_strings(system_now_ms().unwrap());
                let args: Vec<&str> = arg_s.iter().map(String::as_str).collect();
                test_hooks::set_fail_stage(Some("before_create_db".to_owned()));
                let err = run_prepare(&args, &env).unwrap_err();
                test_hooks::set_fail_stage(None);
                assert_eq!(
                    (err.status, err.reason.as_str()),
                    (DeployStatus::Incomplete, "injected_fault:before_create_db")
                );
                let ledger_arc = ws.pg_ledger.as_ref().unwrap().ledger.clone();
                assert_eq!(ledger_arc.lock().unwrap().recorded_roles().len(), 7);
                assert!(ledger_arc.lock().unwrap().recorded_dbs().is_empty());
                assert_eq!(pg_role_count(&pg_ctr, &env.role_prefix), "7");
                assert_eq!(pg_db_count(&pg_ctr, &env.database), "0");
                ws.pg_ledger.take();
                assert!(!ledger_arc.lock().unwrap().has_unknown_retained());
                assert_eq!(pg_role_count(&pg_ctr, &env.role_prefix), "0");
                pg_ctr
            };
            check_rolled_back_role_collision(&ctr);

            {
                let mut ws = TestWorkspace::create("p_db", true, true);
                let env = ws.deploy_env(false);
                let arg_s = ws.prepare_arg_strings(system_now_ms().unwrap());
                let args: Vec<&str> = arg_s.iter().map(String::as_str).collect();
                test_hooks::set_fail_stage(Some("before_db_acl_fence".to_owned()));
                assert_eq!(
                    run_prepare(&args, &env).unwrap_err().status,
                    DeployStatus::Incomplete
                );
                test_hooks::set_fail_stage(None);
                let ledger_arc = ws.pg_ledger.as_ref().unwrap().ledger.clone();
                assert_eq!(ledger_arc.lock().unwrap().recorded_roles().len(), 7);
                assert_eq!(ledger_arc.lock().unwrap().recorded_dbs().len(), 1);
                ws.pg_ledger.take();
                assert!(!ledger_arc.lock().unwrap().has_unknown_retained());
                assert_eq!(pg_db_count(&ctr, &env.database), "0");
                assert_eq!(pg_role_count(&ctr, &env.role_prefix), "0");
            }

            {
                let (mut ws, doc, mut independent) =
                    run_unknown_fault_case("lost_r", "cafe", "after_role_tx_before_ack");
                let ledger_arc = ws.pg_ledger.as_ref().unwrap().ledger.clone();
                assert!(ledger_arc.lock().unwrap().recorded_roles().is_empty());
                ws.pg_ledger.take();
                assert_eq!(pg_role_count(&ctr, &doc.role_prefix), "7");
                independent.cleanup();
                assert!(!independent.has_unknown_retained());
                assert_eq!(pg_role_count(&ctr, &doc.role_prefix), "0");
            }

            {
                let (mut ws, doc, mut independent) =
                    run_unknown_fault_case("lost_d", "babe", "after_db_create_before_observe");
                let ledger_arc = ws.pg_ledger.as_ref().unwrap().ledger.clone();
                assert_eq!(ledger_arc.lock().unwrap().recorded_roles().len(), 7);
                assert!(ledger_arc.lock().unwrap().recorded_dbs().is_empty());
                ws.pg_ledger.take();
                assert_eq!(pg_db_count(&ctr, &doc.database), "1");
                assert_eq!(pg_role_count(&ctr, &doc.role_prefix), "1");
                assert!(ledger_arc.lock().unwrap().has_unknown_retained());
                assert!(
                    ledger_arc
                        .lock()
                        .unwrap()
                        .unknown_retained()
                        .iter()
                        .any(|s| s.contains(&doc.admin_role) && s.contains("drop_failed"))
                );
                independent.cleanup();
                assert!(!independent.has_unknown_retained());
                ledger_arc
                    .lock()
                    .unwrap()
                    .retry_unresolved_cleanup()
                    .unwrap();
                assert!(!ledger_arc.lock().unwrap().has_unknown_retained());
                assert_eq!(pg_db_count(&ctr, &doc.database), "0");
                assert_eq!(pg_role_count(&ctr, &doc.role_prefix), "0");
            }

            {
                let rand = os_random_hex(3).unwrap();
                let role_name = format!("dw_pdc_fix2_m_{rand}");
                let mut ledger = PgFixtureLedger::new(ctr.clone());
                let rec = ledger
                    .create_owned_role(&role_name, "orig_opref", "LOGIN NOSUPERUSER")
                    .unwrap();
                run_psql_admin_strict(&ctr, "postgres", &format!("DROP ROLE {role_name}; CREATE ROLE {role_name} LOGIN NOSUPERUSER; COMMENT ON ROLE {role_name} IS 'other_opref';")).unwrap();
                ledger.cleanup_all();
                assert!(ledger.has_unknown_retained());
                assert!(
                    ledger
                        .unknown_retained()
                        .iter()
                        .any(|s| s.contains(&role_name) && s.contains("identity_mismatch"))
                );
                let still_there = run_psql_admin_strict(
                    &ctr,
                    "postgres",
                    &format!("SELECT count(*) FROM pg_roles WHERE rolname = '{role_name}';"),
                )
                .unwrap();
                assert_eq!(still_there, "1");
                assert!(rec.oid > 0);
                run_psql_admin_strict(&ctr, "postgres", &format!("DROP ROLE {role_name};"))
                    .unwrap();
            }
        },
    );
}
