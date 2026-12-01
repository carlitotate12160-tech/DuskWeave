//! Fresh and populated 0040 -> 0041 upgrade preservation, catalog, and ACL checks.
use crate::https_support;
use crate::native;
use crate::pub_fixture::{
    ALL_ROLES, PUBLIC_HOST, PUBLIC_RESOLVER, can_exec, catalog_row, db_now_ms,
    ensure_0039_then_0040, expected_fn_sha256, is_at_0040, public_registration_json,
    register_campaign, sample_release, seed_public_qual,
};
use crate::public_head_fixture::{
    FIVE_FUNCTIONS_0041, PUBLIC_TARGET_IPV4, SQL_0041, admit_operator_reviewed_dns, is_at_0041,
};
use duskweave::Fail;
use duskweave::mission::{AssetRef, CampaignId, EngagementId};
use duskweave::postgres_mission::PgMissionStore;
use duskweave::postgres_terrain_view;
use duskweave::registration::MissionStore;
use postgres::Client;
use serde_json::json;
use std::collections::BTreeMap;
use uuid::Uuid;

fn empty_counts(a: &mut Client) -> [i64; 5] {
    [
        "execution.autonomous_runs",
        "execution.https_loop_steps",
        "execution.live_effect_sessions",
        "cognition.reasoning_decisions",
        "trajectory.reasoning_history",
    ]
    .map(|t| {
        a.query_one(&format!("SELECT count(*) FROM {t}"), &[])
            .unwrap()
            .get(0)
    })
}

fn proc_digest_snapshot(a: &mut Client) -> BTreeMap<String, String> {
    a.query(
        "SELECT n.nspname || '.' || p.proname || '(' || pg_catalog.oidvectortypes(p.proargtypes) || ')', \
                encode(sha256(convert_to(replace(p.prosrc, E'\\r\\n', E'\\n'), 'UTF8')), 'hex') \
         FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
         WHERE n.nspname IN ('mission','trajectory','execution','cognition','terrain')",
        &[],
    )
    .unwrap()
    .into_iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect()
}

fn assert_five_functions_0041(a: &mut Client) {
    let reference_owner: u32 = catalog_row(a, "execution.run_record").get(4);
    for &(qualified, secdef, vol, broker_exec) in FIVE_FUNCTIONS_0041 {
        let row = catalog_row(a, qualified);
        let cfg: Vec<String> = row.get(2);
        let oid: u32 = row.get(5);
        assert_eq!(row.get::<_, bool>(0), secdef, "{qualified} secdef");
        assert_eq!(row.get::<_, String>(1), vol, "{qualified} vol");
        assert!(
            cfg.iter().any(|c| c == "search_path=pg_catalog, pg_temp"),
            "{qualified} search_path={cfg:?}"
        );
        assert!(!row.get::<_, bool>(3), "{qualified} PUBLIC EXECUTE");
        assert_eq!(row.get::<_, u32>(4), reference_owner, "{qualified} owner");
        assert_eq!(
            row.get::<_, String>(6),
            expected_fn_sha256(SQL_0041, qualified),
            "{qualified} body sha256"
        );
        for role in ALL_ROLES {
            let expected = broker_exec && *role == "dw_m1_broker";
            assert_eq!(
                can_exec(a, role, oid),
                expected,
                "{role} execute on {qualified}"
            );
        }
    }
}

fn assert_sibling_roles_refused() {
    for var in [
        "DW_TEST_DATABASE_URL",
        "DW_COGNITION_DATABASE_URL",
        "DW_TERRAIN_DATABASE_URL",
        "DW_TRAJECTORY_DATABASE_URL",
        "DW_STOP_WRITER_DATABASE_URL",
    ] {
        let mut c = native::client(var);
        for sql in [
            "SELECT terrain.current_dns_context_view('{}'::jsonb)",
            "SELECT execution.live_https_loop_head_reserve('00000000-0000-0000-0000-000000000001'::uuid, 1)",
            "SELECT execution.private_live_https_result_shape('{}'::jsonb, '{}'::jsonb, 'head', 1)",
            "SELECT execution.block_https_loop_head('00000000-0000-0000-0000-000000000001'::uuid, 1, 'x')",
        ] {
            let err = c.query_one(sql, &[]).expect_err(&format!("{var}: {sql}"));
            assert_eq!(
                err.code(),
                Some(&postgres::error::SqlState::INSUFFICIENT_PRIVILEGE),
                "{var}: {sql}"
            );
        }
    }
    let mut brk = crate::pub_fixture::broker();
    let sql =
        "SELECT execution.private_live_https_result_shape('{}'::jsonb, '{}'::jsonb, 'head', 1)";
    let err = brk.query_one(sql, &[]).expect_err(sql);
    assert_eq!(
        err.code(),
        Some(&postgres::error::SqlState::INSUFFICIENT_PRIVILEGE)
    );
}

#[ignore]
#[test]
fn fresh_0040_to_0041_preserves_empty_state() {
    let _guard = native::qualified_existing_db();
    let mut a = native::admin();
    assert!(!is_at_0041(&mut a), "fresh upgrade must start before 0041");
    ensure_0039_then_0040(&mut a);
    assert!(is_at_0040(&mut a));
    assert_eq!(empty_counts(&mut a), [0, 0, 0, 0, 0]);
    let procs_before = proc_digest_snapshot(&mut a);

    a.batch_execute(SQL_0041).expect("apply exact 0041");
    assert!(is_at_0041(&mut a));
    assert_eq!(empty_counts(&mut a), [0, 0, 0, 0, 0]);
    assert_five_functions_0041(&mut a);
    assert_sibling_roles_refused();

    let procs_after = proc_digest_snapshot(&mut a);
    let changed: Vec<String> = procs_after
        .iter()
        .filter(|(k, v)| procs_before.get(*k) != Some(*v))
        .map(|(k, _)| k.clone())
        .collect();
    assert_eq!(changed.len(), 5, "unexpected changed procs: {changed:?}");
    println!("FRESH_0040_TO_0041_WITNESS counts=[0,0,0,0,0] five_functions=VERIFIED acl=VERIFIED");
}

#[ignore]
#[test]
fn populated_0040_to_0041_preserves_history() {
    let _guard = native::qualified_existing_db();
    let mut a = native::admin();
    assert!(
        !is_at_0041(&mut a),
        "populated upgrade requires pre-0041 DB"
    );
    ensure_0039_then_0040(&mut a);
    assert!(is_at_0040(&mut a));

    // Confirm 0040 rejects public operator_reviewed_dns before 0041.
    let now = db_now_ms(&mut a);
    let (e_p, c_p, q_p, rel) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        sample_release(),
    );
    seed_public_qual(&mut a, q_p, &rel);
    let reg_p = public_registration_json(e_p, c_p, q_p, &rel, now / 1000);
    register_campaign(&reg_p).unwrap();
    let _ = admit_operator_reviewed_dns(&reg_p, PUBLIC_TARGET_IPV4, 120, now / 1000 - 5, 0, true);
    let mut ms = PgMissionStore::new(native::client("DW_TEST_DATABASE_URL"));
    let mv = ms
        .mission_view(EngagementId(e_p), CampaignId(c_p))
        .unwrap()
        .unwrap();
    let mission = ms
        .outbox_event(EngagementId(e_p), CampaignId(c_p), mv.operation_id)
        .unwrap()
        .unwrap();
    let asset = AssetRef(Uuid::parse_str(reg_p["included_assets"][0].as_str().unwrap()).unwrap());
    assert_eq!(
        postgres_terrain_view::read(&mut crate::pub_fixture::broker(), &mission, &[asset], None)
            .unwrap_err(),
        Fail::State("incompatible_lineage"),
        "0040 must reject public operator_reviewed_dns"
    );

    // Populate genuine 0040 fixture-lane m1_https_loop_v1 history via real CLI.
    let (_srv, reqs) = https_support::start_server(https_support::principal_witness_proposal);
    let q = https_support::registered_with(0xf401, |_| {});
    let m = &q["context"]["mission"];
    let run_id = Uuid::parse_str(q["run_id"].as_str().unwrap()).unwrap();
    let e = Uuid::parse_str(m["engagement_id"].as_str().unwrap()).unwrap();
    let c = Uuid::parse_str(m["campaign_id"].as_str().unwrap()).unwrap();
    let (ok, receipt) = https_support::run_cli(&q);
    assert!(ok, "0040 fixture episode failed: {receipt}");
    assert_eq!(
        (&receipt["status"], reqs.lock().unwrap().len()),
        (&json!("completed"), 4)
    );
    let id = run_id.to_string();
    let before_counts = empty_counts(&mut a);
    let charged_before: serde_json::Value = a
        .query_one(
            "SELECT execution.inference_capacity_snapshot($1,$2)->'charged'",
            &[&e, &c],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        https_support::cli(&["m1-run-inspect", "--run", &id]).1,
        receipt
    );

    // Apply exact 0041 forward migration over populated 0040 DB.
    a.batch_execute(SQL_0041)
        .expect("apply 0041 over populated 0040");
    assert!(is_at_0041(&mut a));
    assert_five_functions_0041(&mut a);
    assert!(
        postgres_terrain_view::read(&mut crate::pub_fixture::broker(), &mission, &[asset], None)
            .is_ok(),
        "0041 must accept public operator_reviewed_dns"
    );
    assert_eq!(empty_counts(&mut a), before_counts);
    let charged_after: serde_json::Value = a
        .query_one(
            "SELECT execution.inference_capacity_snapshot($1,$2)->'charged'",
            &[&e, &c],
        )
        .unwrap()
        .get(0);
    assert_eq!(charged_after, charged_before);

    let (ok1, r1) = https_support::cli(&["m1-run-recover", "--run", &id]);
    let (ok2, r2) = https_support::cli(&["m1-run-recover", "--run", &id]);
    let (ok3, r3) = https_support::cli(&["m1-run-inspect", "--run", &id]);
    assert!(ok1 && ok2 && ok3);
    assert_eq!((&r1, &r2, &r3), (&receipt, &receipt, &receipt));
    assert_eq!(reqs.lock().unwrap().len(), 4, "recovery makes zero calls");
    assert!(!PUBLIC_HOST.is_empty());
    assert!(!PUBLIC_RESOLVER.is_empty());
    println!("POPULATED_0040_TO_0041_WITNESS run_id={id} counts={before_counts:?}");
}
