//! Fresh and genuinely populated 0039 -> 0040 upgrade preservation and ACL checks.
use crate::pub_fixture::{
    PUBLIC_RESOLVER, SQL_0039, SQL_0040, assert_all_nine_functions_0040, assert_db_check, broker,
    db_now_ms, is_at_0039, is_at_0040, public_registration_json, sample_release, seed_qual,
};
use crate::{https_support, native};
use duskweave::m1_inference_profile::HTTPS_PUBLIC_RUN_PROFILE;
use postgres::Client;
use serde_json::{Value, json};
use uuid::Uuid;

fn empty_state_counts(a: &mut Client) -> [i64; 4] {
    [
        "execution.autonomous_runs",
        "execution.https_loop_steps",
        "cognition.reasoning_decisions",
        "trajectory.reasoning_history",
    ]
    .map(|t| {
        a.query_one(&format!("SELECT count(*) FROM {t}"), &[])
            .unwrap()
            .get(0)
    })
}

fn assert_42501<T: std::fmt::Debug>(res: Result<T, postgres::Error>, ctx: &str) {
    let err = res.expect_err(&format!("expected 42501: {ctx}"));
    assert_eq!(
        err.code(),
        Some(&postgres::error::SqlState::INSUFFICIENT_PRIVILEGE),
        "{ctx}: {err}"
    );
}

fn assert_sibling_role_refusals() {
    for var in [
        "DW_TEST_DATABASE_URL",
        "DW_COGNITION_DATABASE_URL",
        "DW_TERRAIN_DATABASE_URL",
        "DW_TRAJECTORY_DATABASE_URL",
        "DW_STOP_WRITER_DATABASE_URL",
    ] {
        let mut c = native::client(var);
        for sql in [
            "SELECT execution.inference_profile_matches('{}'::jsonb)",
            "SELECT execution.run_start('{}'::jsonb, 'x')",
            "SELECT execution.run_current('00000000-0000-0000-0000-000000000001'::uuid)",
            "SELECT execution.run_summary_without_diagnostics('00000000-0000-0000-0000-000000000001'::uuid)",
            "SELECT execution.inference_window_ms('00000000-0000-0000-0000-000000000001'::uuid,'00000000-0000-0000-0000-000000000002'::uuid,'00000000-0000-0000-0000-000000000003'::uuid)",
        ] {
            assert_42501(c.query_one(sql, &[]), &format!("{var}: {sql}"));
        }
    }
    for var in [
        "DW_TEST_DATABASE_URL",
        "DW_INFERENCE_BROKER_DATABASE_URL",
        "DW_COGNITION_DATABASE_URL",
        "DW_TERRAIN_DATABASE_URL",
        "DW_TRAJECTORY_DATABASE_URL",
        "DW_STOP_WRITER_DATABASE_URL",
    ] {
        let mut c = native::client(var);
        assert_42501(
            c.execute(
                "INSERT INTO execution.live_qualifications DEFAULT VALUES",
                &[],
            ),
            &format!("{var} INSERT live_qualifications"),
        );
        assert_42501(
            c.execute("DELETE FROM execution.live_qualifications WHERE false", &[]),
            &format!("{var} DELETE live_qualifications"),
        );
        assert_42501(
            c.execute("DELETE FROM cognition.reasoning_decisions WHERE false", &[]),
            &format!("{var} DELETE reasoning_decisions"),
        );
    }
}

#[ignore]
#[test]
fn fresh_0039_to_0040_preserves_empty_state() {
    let _guard = native::qualified_existing_db();
    let mut a = native::admin();
    assert!(!is_at_0040(&mut a), "fresh upgrade must start before 0040");
    assert_eq!(empty_state_counts(&mut a), [0, 0, 0, 0]);
    if !is_at_0039(&mut a) {
        a.batch_execute(SQL_0039).expect("apply 0039");
    }
    assert!(is_at_0039(&mut a));
    assert_eq!(empty_state_counts(&mut a), [0, 0, 0, 0]);

    a.batch_execute(SQL_0040).expect("apply 0040");
    assert!(is_at_0040(&mut a));
    assert_eq!(empty_state_counts(&mut a), [0, 0, 0, 0]);

    assert_all_nine_functions_0040(&mut a);
    assert_sibling_role_refusals();
    println!("FRESH_0039_TO_0040_WITNESS counts=[0,0,0,0] nine_functions=VERIFIED acl=VERIFIED");
}

#[derive(Debug, PartialEq)]
struct PopulatedSnapshot {
    counts: [i64; 4],
    steps: Vec<(i32, String, String)>,
    decisions: Vec<(String, String)>,
    history: Vec<(String, String)>,
    dns_sources: Vec<String>,
    head_sources: Vec<String>,
    charged: Value,
    held: Value,
}

fn populated_snapshot(a: &mut Client, run_id: Uuid, e: Uuid, c: Uuid) -> PopulatedSnapshot {
    let steps = a
        .query(
            "SELECT step_index, decision_id::text, status FROM execution.https_loop_steps \
             WHERE run_id=$1 ORDER BY step_index",
            &[&run_id],
        )
        .unwrap()
        .into_iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    let decisions = a
        .query(
            "SELECT d::text, event::text FROM cognition.reasoning_decisions WHERE e=$1 AND c=$2 ORDER BY d",
            &[&e, &c],
        )
        .unwrap()
        .into_iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let history = a
        .query(
            "SELECT operation_id::text, event_id::text FROM trajectory.reasoning_history \
             WHERE engagement_id=$1 AND campaign_id=$2 AND status='accepted' ORDER BY operation_id",
            &[&e, &c],
        )
        .unwrap()
        .into_iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let dns_sources = a
        .query(
            "SELECT request->>'source_kind' FROM execution.fixture_dns_results \
             WHERE run_id=$1 ORDER BY step_index, attempt_kind",
            &[&run_id],
        )
        .unwrap()
        .into_iter()
        .map(|r| r.get(0))
        .collect();
    let head_sources = a
        .query(
            "SELECT result_payload->>'source_kind' FROM execution.fixture_https_results \
             WHERE run_id=$1 ORDER BY step_index",
            &[&run_id],
        )
        .unwrap()
        .into_iter()
        .map(|r| r.get(0))
        .collect();
    let charged: Value = a
        .query_one(
            "SELECT execution.inference_capacity_snapshot($1,$2)->'charged'",
            &[&e, &c],
        )
        .unwrap()
        .get(0);
    let held: Value = a
        .query_one(
            "SELECT execution.https_loop_protected_held($1,$2)",
            &[&e, &c],
        )
        .unwrap()
        .get(0);
    PopulatedSnapshot {
        counts: empty_state_counts(a),
        steps,
        decisions,
        history,
        dns_sources,
        head_sources,
        charged,
        held,
    }
}

#[ignore]
#[test]
fn populated_0039_to_0040_preserves_fixture_history() {
    let _guard = native::qualified_existing_db();
    let mut a = native::admin();
    assert!(
        !is_at_0040(&mut a),
        "populated upgrade requires a pre-0040 DB; never downgrade 0040"
    );
    if !is_at_0039(&mut a) {
        a.batch_execute(SQL_0039)
            .expect("apply exact 0039 baseline");
    }
    assert!(is_at_0039(&mut a));

    // Confirm 0039 rejects public tuple before upgrade.
    let mut brk = broker();
    let rel = sample_release();
    let now = db_now_ms(&mut a);
    let probe_reg = public_registration_json(
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        &rel,
        now / 1000,
    );
    let matches_0039: bool = brk
        .query_one(
            "SELECT execution.inference_profile_matches($1)",
            &[&probe_reg["m1_inference_permission"]],
        )
        .unwrap()
        .get(0);
    assert!(!matches_0039, "0039 must reject public HTTPS permission");
    let qual_0039_err = seed_qual(
        &mut a,
        Uuid::new_v4(),
        HTTPS_PUBLIC_RUN_PROFILE,
        "LIVE",
        PUBLIC_RESOLVER,
        &rel,
        (now - 10_000, now + 60_000),
    )
    .expect_err("0039 must reject public LIVE qualification row");
    assert_db_check(
        qual_0039_err,
        &[
            "live_qualifications_run_profile_check",
            "live_qualifications_purpose_pair_check",
        ],
        "0039_public_qual_reject",
    );

    // Populate genuine 0039 fixture-lane m1_https_loop_v1 history via real duskweave m1-run.
    let (_server, reqs) = https_support::start_server(https_support::principal_witness_proposal);
    let q = https_support::registered_with(0xf301, |_| {});
    let m = &q["context"]["mission"];
    let run_id = Uuid::parse_str(q["run_id"].as_str().unwrap()).unwrap();
    let e = Uuid::parse_str(m["engagement_id"].as_str().unwrap()).unwrap();
    let c = Uuid::parse_str(m["campaign_id"].as_str().unwrap()).unwrap();
    let (ok, receipt) = https_support::run_cli(&q);
    assert!(ok, "0039 fixture episode failed: {receipt}");
    assert_eq!(
        (&receipt["status"], reqs.lock().unwrap().len()),
        (&json!("completed"), 4)
    );
    let id = run_id.to_string();
    let before = populated_snapshot(&mut a, run_id, e, c);
    assert_eq!(before.dns_sources, ["fixture_dns_acquisition"]);
    assert_eq!(before.head_sources, ["fixture_https_acquisition"; 2]);
    assert_eq!(before.decisions.len(), 4);
    assert_eq!(before.history.len(), 4);
    assert_eq!(
        https_support::cli(&["m1-run-inspect", "--run", &id]).1,
        receipt
    );

    // Apply exact 0040 forward migration over populated 0039 DB.
    a.batch_execute(SQL_0040)
        .expect("apply 0040 over populated 0039");
    assert_all_nine_functions_0040(&mut a);
    let matches_0040: bool = brk
        .query_one(
            "SELECT execution.inference_profile_matches($1)",
            &[&probe_reg["m1_inference_permission"]],
        )
        .unwrap()
        .get(0);
    assert!(matches_0040, "0040 must admit public HTTPS permission");

    let (ok1, r1) = https_support::cli(&["m1-run-recover", "--run", &id]);
    let (ok2, r2) = https_support::cli(&["m1-run-recover", "--run", &id]);
    let (ok3, r3) = https_support::cli(&["m1-run-inspect", "--run", &id]);
    assert!(ok1 && ok2 && ok3);
    assert_eq!((&r1, &r2, &r3), (&receipt, &receipt, &receipt));
    assert_eq!(reqs.lock().unwrap().len(), 4, "recovery makes zero calls");
    assert_eq!(populated_snapshot(&mut a, run_id, e, c), before);
    println!(
        "POPULATED_0039_TO_0040_WITNESS run_id={id} counts={:?} decisions=4 history=4",
        before.counts
    );
}
