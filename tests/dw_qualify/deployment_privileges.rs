//! Real-PG role, schema USAGE, grant-option, argument-name drift, and Broker Terrain reader proofs.

use super::super::catalog::verify_catalog_and_logins;
use super::super::catalog_probes::{connect_login, probe_single_login};
use super::super::catalog_procs::extract_required_bool;
use super::super::input::{DeployEnv, DeployStatus, os_random_hex, system_now_ms};
use super::super::migrations::{extract_final_procs, parse_one_proc};
use super::super::process::OperationBudget;
use super::super::provision_custody::OwnerCustodyDoc;
use super::super::run_prepare;
use super::deployment_fixture::TestWorkspace;
use super::deployment_harness::{canonical_test_name, run_as_root_with_witness};
use super::deployment_reconcile_fixture::{
    ExpectedReconcileOutcome, ReconcileCtx, maybe_run_reconcile_child, run_fresh_reconcile,
};
use super::deployment_resources::{OwnedRoleRecord, PgFixtureLedger, run_psql_admin_strict};
use duskweave::Fail;
use duskweave::mission::{AssetRef, CONTRACT_KIND, MissionRegistered, PRODUCER};
use postgres::error::SqlState;
use std::fs;
use uuid::Uuid;

pub(super) fn assert_pg_connect_denied_with_working_control(
    env: &DeployEnv,
    extra_ledger: &mut PgFixtureLedger,
    sentinel: &OwnedRoleRecord,
    sentinel_pw: &str,
) {
    let denied_dsn = format!(
        "postgres://{}:{}@{}:{}/{}",
        sentinel.name, sentinel_pw, env.pg_host, env.pg_port, env.database
    );
    let err = postgres::Client::connect(&denied_dsn, postgres::NoTls)
        .err()
        .expect("unrelated canonical-group login must be denied CONNECT on candidate DB");
    let db_err = err
        .as_db_error()
        .expect("CONNECT refusal must be a PostgreSQL database error");
    assert_eq!(
        *db_err.code(),
        SqlState::INSUFFICIENT_PRIVILEGE,
        "expected SQLSTATE 42501, got {}",
        db_err.code().code()
    );
    assert!(
        db_err.message().contains("permission denied for database"),
        "expected database permission denial message, got: {}",
        db_err.message()
    );

    let rand = os_random_hex(3).expect("ctrl db rand");
    let ctrl_db = format!("dw_native_pdc_fix2_ctrl_{rand}");
    extra_ledger
        .create_owned_db(&ctrl_db, sentinel)
        .expect("create owned control DB");
    let ctrl_dsn = format!(
        "postgres://{}:{}@{}:{}/{}",
        sentinel.name, sentinel_pw, env.pg_host, env.pg_port, ctrl_db
    );
    let mut ctrl = postgres::Client::connect(&ctrl_dsn, postgres::NoTls)
        .expect("same credentials must succeed on allowed owned control DB");
    let row = ctrl
        .query_one("SELECT session_user::text, current_database()::text", &[])
        .expect("control DB identity query");
    let su: String = row.try_get(0).expect("session_user");
    let db: String = row.try_get(1).expect("current_database");
    assert_eq!(
        (su.as_str(), db.as_str()),
        (sentinel.name.as_str(), ctrl_db.as_str())
    );
}

fn build_in_memory_mission() -> (MissionRegistered, Vec<AssetRef>) {
    let e = Uuid::from_u128(0x0101);
    let c = Uuid::from_u128(0x0102);
    let op = Uuid::from_u128(0x0103);
    let ev = Uuid::from_u128(0x0104);
    let asset = AssetRef(Uuid::from_u128(0x0121));
    let mission: MissionRegistered = serde_json::from_value(serde_json::json!({
        "event_id": ev,
        "operation_id": op,
        "engagement_id": e,
        "campaign_id": c,
        "producer": PRODUCER,
        "affected_entity": c,
        "owner_revision": 1,
        "kind": CONTRACT_KIND,
        "version": 3,
        "causation_id": op,
        "correlation_id": op,
        "occurred_at": 1_700_000_000i64,
        "recorded_at": 1_700_000_000i64,
        "fields": {
            "operator_ref": Uuid::from_u128(0x0111),
            "authority_ref": Uuid::from_u128(0x0112),
            "authority_revision": 1,
            "goal_ref": Uuid::from_u128(0x0113),
            "included_assets": [asset],
            "excluded_assets": [],
            "exercise_mode": "blind",
            "starts_at": 1_699_999_000i64,
            "ends_at": 1_700_009_000i64
        }
    }))
    .expect("build in-memory MissionRegistered");
    (mission, vec![asset])
}

fn query_proc_body(custody: &OwnerCustodyDoc, schema: &str, name: &str) -> String {
    let mut admin = connect_login(&custody.admin_dsn, "admin", DeployStatus::Refused)
        .expect("admin connects for prosrc");
    let row = admin
        .query_one(
            "SELECT p.prosrc FROM pg_catalog.pg_proc p \
             JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
             WHERE n.nspname = $1 AND p.proname = $2",
            &[&schema, &name],
        )
        .expect("query exact prosrc");
    row.try_get(0).expect("decode prosrc")
}

fn recreate_run_stop(pg_ctr: &str, db: &str, admin: &str, arg_name: &str, body: &str) {
    let sql = format!(
        "SET ROLE {admin};\n\
         DROP FUNCTION execution.run_stop(uuid);\n\
         CREATE FUNCTION execution.run_stop({arg_name} uuid) RETURNS void \
         LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp \
         AS $dw_body${body}$dw_body$;\n\
         REVOKE ALL ON FUNCTION execution.run_stop(uuid) FROM PUBLIC;\n\
         GRANT EXECUTE ON FUNCTION execution.run_stop(uuid) TO dw_m1_broker;\n"
    );
    run_psql_admin_strict(pg_ctr, db, &sql).expect("recreate execution.run_stop");
}

fn verify_broker_terrain_reader(custody: &OwnerCustodyDoc) {
    let (mission, assets) = build_in_memory_mission();
    let mut broker = connect_login(
        &custody.logins["broker"].dsn,
        "broker",
        DeployStatus::Refused,
    )
    .expect("broker login connects");
    let err = duskweave::postgres_terrain_view::read(&mut broker, &mission, &assets, None)
        .expect_err("empty prepared DB has no registered mission");
    assert_eq!(
        err,
        Fail::State("terrain_context_scope_unavailable"),
        "expected exact scope_unavailable from actual Broker Terrain reader"
    );
}

fn verify_null_privilege_extraction(custody: &OwnerCustodyDoc) {
    let mut admin =
        connect_login(&custody.admin_dsn, "admin", DeployStatus::Refused).expect("admin connects");
    let row = admin
        .query_one(
            "SELECT pg_catalog.has_function_privilege($1, 0::oid, 'EXECUTE')",
            &[&custody.logins["broker"].role],
        )
        .expect("NULL privilege query succeeds");
    let err = extract_required_bool(&row, 0, DeployStatus::Refused, "proc_acl_null:missing_oid")
        .expect_err("SQL NULL privilege must be explicit catalog drift, not false");
    assert_eq!(err.status, DeployStatus::Refused);
    assert_eq!(err.reason, "proc_acl_null:missing_oid");
}

fn check_schema_usage_and_grant_option_drifts(
    pg_ctr: &str,
    env: &DeployEnv,
    custody: &OwnerCustodyDoc,
    ctx: &ReconcileCtx,
    fn_name: &str,
) {
    let (mission, assets) = build_in_memory_mission();
    // 1. Revoke required schema USAGE from dw_m1_broker -> fresh-process reconcile REFUSED
    run_psql_admin_strict(
        pg_ctr,
        &env.database,
        &format!(
            "SET ROLE {}; REVOKE USAGE ON SCHEMA terrain FROM dw_m1_broker;",
            custody.admin_role
        ),
    )
    .expect("revoke terrain schema USAGE");
    run_fresh_reconcile(
        module_path!(),
        fn_name,
        "drift_schema_usage",
        ctx,
        ExpectedReconcileOutcome::Error {
            status: DeployStatus::Refused,
            reason: "proc_schema_usage_missing:terrain.current_dns_context_view",
        },
    );
    let mut broker = connect_login(
        &custody.logins["broker"].dsn,
        "broker",
        DeployStatus::Refused,
    )
    .expect("broker connects");
    let reader_err = duskweave::postgres_terrain_view::read(&mut broker, &mission, &assets, None)
        .expect_err("reader fails without schema USAGE");
    assert_ne!(reader_err, Fail::State("terrain_context_scope_unavailable"));
    run_psql_admin_strict(
        pg_ctr,
        &env.database,
        &format!(
            "SET ROLE {}; GRANT USAGE ON SCHEMA terrain TO dw_m1_broker;",
            custody.admin_role
        ),
    )
    .expect("restore terrain schema USAGE");

    // 2. Grant EXECUTE WITH GRANT OPTION -> REFUSED
    run_psql_admin_strict(
        pg_ctr,
        &env.database,
        &format!(
            "SET ROLE {}; GRANT EXECUTE ON FUNCTION execution.run_stop(uuid) TO dw_m1_broker WITH GRANT OPTION;",
            custody.admin_role
        ),
    )
    .expect("grant execute with grant option");
    let grant_err =
        verify_catalog_and_logins(env, custody, DeployStatus::Refused, OperationBudget::new())
            .unwrap_err();
    assert_eq!(
        grant_err.reason,
        "proc_execute_grant_option_exposed:execution.run_stop"
    );
    run_psql_admin_strict(
        pg_ctr,
        &env.database,
        &format!(
            "SET ROLE {}; REVOKE GRANT OPTION FOR EXECUTE ON FUNCTION execution.run_stop(uuid) FROM dw_m1_broker;",
            custody.admin_role
        ),
    )
    .expect("revoke execute grant option");
}

fn check_membership_and_name_drifts(
    pg_ctr: &str,
    env: &DeployEnv,
    custody: &OwnerCustodyDoc,
    ctx: &ReconcileCtx,
    fn_name: &str,
) {
    let broker_role = &custody.logins["broker"].role;
    // 1. Extra built-in membership on runtime login -> fresh-process reconcile REFUSED
    run_psql_admin_strict(
        pg_ctr,
        "postgres",
        &format!("GRANT pg_read_all_data TO {broker_role};"),
    )
    .expect("grant pg_read_all_data to broker");
    run_fresh_reconcile(
        module_path!(),
        fn_name,
        "drift_extra_member",
        ctx,
        ExpectedReconcileOutcome::Error {
            status: DeployStatus::Refused,
            reason: "role_membership_mismatch:broker",
        },
    );
    run_psql_admin_strict(
        pg_ctr,
        "postgres",
        &format!("REVOKE pg_read_all_data FROM {broker_role};"),
    )
    .expect("revoke pg_read_all_data from broker");

    // 2. Extra membership on admin -> REFUSED
    run_psql_admin_strict(
        pg_ctr,
        "postgres",
        &format!("GRANT pg_read_all_data TO {};", custody.admin_role),
    )
    .expect("grant pg_read_all_data to admin");
    let adm_err =
        verify_catalog_and_logins(env, custody, DeployStatus::Refused, OperationBudget::new())
            .unwrap_err();
    assert_eq!(adm_err.reason, "admin_membership_unexpected");
    run_psql_admin_strict(
        pg_ctr,
        "postgres",
        &format!("REVOKE pg_read_all_data FROM {};", custody.admin_role),
    )
    .expect("revoke pg_read_all_data from admin");

    // 3. Membership WITH ADMIN OPTION widening -> REFUSED
    run_psql_admin_strict(
        pg_ctr,
        "postgres",
        &format!("GRANT dw_m1_broker TO {broker_role} WITH ADMIN OPTION;"),
    )
    .expect("grant admin option");
    let opt_err =
        verify_catalog_and_logins(env, custody, DeployStatus::Refused, OperationBudget::new())
            .unwrap_err();
    assert_eq!(opt_err.reason, "role_membership_options_mismatch:broker");
    run_psql_admin_strict(
        pg_ctr,
        "postgres",
        &format!("REVOKE ADMIN OPTION FOR dw_m1_broker FROM {broker_role};"),
    )
    .expect("revoke admin option");

    // 4. Canonical group parent membership -> REFUSED
    run_psql_admin_strict(
        pg_ctr,
        "postgres",
        "GRANT pg_read_all_data TO dw_m1_broker;",
    )
    .expect("grant parent to canonical group");
    let grp_err =
        verify_catalog_and_logins(env, custody, DeployStatus::Refused, OperationBudget::new())
            .unwrap_err();
    assert_eq!(
        grp_err.reason,
        "canonical_group_parent_membership:dw_m1_broker"
    );
    run_psql_admin_strict(
        pg_ctr,
        "postgres",
        "REVOKE pg_read_all_data FROM dw_m1_broker;",
    )
    .expect("revoke parent from canonical group");

    // 5. Name-only argument drift -> fresh-process reconcile REFUSED
    let run_stop_body = query_proc_body(custody, "execution", "run_stop");
    recreate_run_stop(
        pg_ctr,
        &env.database,
        &custody.admin_role,
        "renamed_r",
        &run_stop_body,
    );
    run_fresh_reconcile(
        module_path!(),
        fn_name,
        "drift_arg_name",
        ctx,
        ExpectedReconcileOutcome::Error {
            status: DeployStatus::Refused,
            reason: "proc_signature_mismatch:execution.run_stop",
        },
    );
    recreate_run_stop(
        pg_ctr,
        &env.database,
        &custody.admin_role,
        "r",
        &run_stop_body,
    );
}

#[test]
fn signature_parser_preserves_arg_names_and_rejects_unsupported_names() {
    let procs = extract_final_procs().expect("extract 29 procs");
    assert_eq!(procs.len(), 29);
    assert_eq!(
        procs["execution.run_stop"].arg_names,
        vec![Some("r".to_owned())]
    );
    assert_eq!(
        procs["terrain.current_dns_context_view"].arg_names,
        vec![Some("p_query".to_owned())]
    );
    let (_, unnamed, _) = parse_one_proc(
        "execution.u_fn(text, IN uuid) RETURNS void LANGUAGE sql SET search_path = pg_catalog AS $$ SELECT; $$",
        0,
    )
    .expect("unnamed args parse");
    assert_eq!(unnamed.arg_names, vec![None, None]);
    let (_, mixed, _) = parse_one_proc(
        "execution.m_fn(IN First_Arg text, uuid) RETURNS void LANGUAGE sql SET search_path = pg_catalog AS $$ SELECT; $$",
        0,
    )
    .expect("mixed args parse");
    assert_eq!(mixed.arg_names, vec![Some("first_arg".to_owned()), None]);
    let bad_quoted = "execution.q_fn(\"Quoted\" text) RETURNS void LANGUAGE sql SET search_path = pg_catalog AS $$ SELECT; $$";
    assert!(
        parse_one_proc(bad_quoted, 0)
            .unwrap_err()
            .reason
            .starts_with("migration_func_unsupported_arg_name:")
    );
}

#[test]
fn privilege_membership_schema_delegation_signature_and_terrain_reader_proofs() {
    let fn_name = "privilege_membership_schema_delegation_signature_and_terrain_reader_proofs";
    let exact_name = canonical_test_name(module_path!(), fn_name);
    if maybe_run_reconcile_child(&exact_name) {
        return;
    }
    run_as_root_with_witness(module_path!(), fn_name, || {
        let ws = TestWorkspace::create("priv", true, true);
        let env = ws.deploy_env(false);
        let pg_ctr = ws.pg_container.as_deref().expect("pg container");
        let now_ms = system_now_ms().expect("clock");
        let arg_s = ws.prepare_arg_strings(now_ms);
        let args: Vec<&str> = arg_s.iter().map(String::as_str).collect();
        let summary = run_prepare(&args, &env).expect("prepare succeeds");
        assert_eq!(summary.status, "PREPARED_UNAPPLIED");

        let custody: OwnerCustodyDoc = serde_json::from_str(
            &fs::read_to_string(ws.config_root.join("owner-custody.json")).expect("read custody"),
        )
        .expect("parse custody");
        let ctx = ReconcileCtx::from_workspace(&ws, &env, summary.intent_sha256.clone());

        run_fresh_reconcile(
            module_path!(),
            fn_name,
            "priv_clean_before",
            &ctx,
            ExpectedReconcileOutcome::ConsistentUnapplied,
        );
        verify_broker_terrain_reader(&custody);
        verify_null_privilege_extraction(&custody);
        check_schema_usage_and_grant_option_drifts(pg_ctr, &env, &custody, &ctx, fn_name);
        check_membership_and_name_drifts(pg_ctr, &env, &custody, &ctx, fn_name);

        // Broker terrain view probe rejects 42501 rather than treating any error as positive
        run_psql_admin_strict(
            pg_ctr,
            &env.database,
            &format!(
                "SET ROLE {}; REVOKE EXECUTE ON FUNCTION terrain.current_dns_context_view(jsonb) FROM dw_m1_broker;",
                custody.admin_role
            ),
        )
        .expect("revoke terrain view execute");
        let bv_err = probe_single_login(&custody, "broker", DeployStatus::Refused).unwrap_err();
        assert_eq!(
            bv_err.reason,
            "broker_terrain_view_probe_unexpected_error:42501"
        );
        run_psql_admin_strict(
            pg_ctr,
            &env.database,
            &format!(
                "SET ROLE {}; GRANT EXECUTE ON FUNCTION terrain.current_dns_context_view(jsonb) TO dw_m1_broker;",
                custody.admin_role
            ),
        )
        .expect("restore terrain view execute");

        // Final clean fresh-process reconcile + empty-table check
        run_fresh_reconcile(
            module_path!(),
            fn_name,
            "priv_clean_after",
            &ctx,
            ExpectedReconcileOutcome::ConsistentUnapplied,
        );
        verify_broker_terrain_reader(&custody);
        let live_q = run_psql_admin_strict(
            pg_ctr,
            &env.database,
            "SELECT count(*) FROM execution.live_qualifications;",
        )
        .expect("live_qualifications count");
        assert_eq!(live_q, "0");
    });
}
