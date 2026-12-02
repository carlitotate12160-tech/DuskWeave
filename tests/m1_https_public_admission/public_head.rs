//! Public HEAD application-lineage, feedback, refusal, and recovery PostgreSQL cases.
use crate::https_support;
use crate::native;
use crate::pub_fixture::{PUBLIC_HOST, PUBLIC_RESOLVER, assert_db_raise, broker};
use crate::public_head_fixture::{
    PUBLIC_TARGET_IPV4, PublicProposalProvider, bind_public_step_input, commit_public_decision,
    drive_d1_select_head, ensure_0041, setup_public_run,
};
use crate::public_head_protocol::{
    PublicHeadProtocol, assert_unknown_and_recovery, deliver_head_and_complete_acq1,
    run_public_head_step,
};
use crate::public_head_source::{
    assert_negative_source_controls, assert_positive_source_controls,
    assert_reserve_negative_matrix,
};
use crate::{public_head_decision, public_head_fencing};
use duskweave::Fail;
use duskweave::m1_https::ipc::{
    HTTPS_IPC_MAX_CONTROL, HTTPS_IPC_MAX_FRAME, HttpsIpcRequest, HttpsOutcome,
};
use duskweave::m1_https::result::{LAB_SCOPE_LIMITATION, PUBLIC_SCOPE_LIMITATION};
use duskweave::m1_inference_profile::HTTPS_PUBLIC_RUN_PROFILE;
use duskweave::m1_run::RunPhase;
use duskweave::postgres_m1_run::https_loop::StepAction;
use duskweave::postgres_m1_terrain::PgTerrainStore;
use duskweave::postgres_m1_terrain::https::PgHttpsTerrainStore;
use duskweave::postgres_mission::PgMissionStore;
use duskweave::postgres_terrain_history::record_https_terrain_history;
use duskweave::trajectory::HistoryStatus;
use postgres::Client;
use serde_json::{Value, json};
use uuid::Uuid;

fn assert_outcome_lineage_episode(
    a: &mut Client,
    outcome: HttpsOutcome,
    status_code: u16,
    expected_outcome_str: &str,
) {
    let (mut camp, mut runs) = setup_public_run(a, 120);
    let (d1_prep, d1_pack, d1_gen, d1_rep) = drive_d1_select_head(a, &camp, &mut runs);
    let d1_pack_val: Value = serde_json::from_str(d1_prep.prepared.utf8()).unwrap();
    assert_positive_source_controls(&d1_prep, &d1_pack_val, a, &camp);

    let proto = run_public_head_step(a, camp.run_id, outcome, status_code);
    assert_eq!(
        (proto.ready_calls, proto.ack_calls, proto.stop_calls),
        (1, 1, 0)
    );
    assert!(proto.max_req_frame_bytes <= HTTPS_IPC_MAX_FRAME);
    assert!(proto.max_ctrl_frame_bytes <= HTTPS_IPC_MAX_CONTROL);
    assert!(proto.last_res_frame_bytes <= HTTPS_IPC_MAX_FRAME);

    let step1_mid = runs.https_step(camp.run_id, 1).unwrap();
    let att_id = step1_mid.head_attempt_id.unwrap();
    let req_row: Value = a
        .query_one(
            "SELECT request FROM execution.live_effect_sessions WHERE attempt=$1",
            &[&att_id],
        )
        .unwrap()
        .get(0);
    let ipc_req: HttpsIpcRequest = serde_json::from_value(req_row).unwrap();
    assert_eq!(ipc_req.run_profile, HTTPS_PUBLIC_RUN_PROFILE);
    assert_eq!(ipc_req.execution_mode, "live");
    assert_eq!(ipc_req.profile, "https-head-v1");
    assert_eq!(ipc_req.hostname, PUBLIC_HOST);
    assert_eq!(ipc_req.ipv4, PUBLIC_TARGET_IPV4);
    assert_eq!(ipc_req.resolver_ipv4, PUBLIC_RESOLVER);
    assert!((1..=5000).contains(&ipc_req.max_duration_ms));

    let https_ev_id = deliver_head_and_complete_acq1(&mut runs, camp.run_id, true);
    let obs_row = a
        .query_one(
            "SELECT outcome, whole_host_proven, objective_completed, source_kind, parent_claim_id, parent_claim_revision \
             FROM terrain.https_observations WHERE engagement_id=$1 AND campaign_id=$2",
            &[&camp.e, &camp.c],
        )
        .unwrap();
    assert_eq!(obs_row.get::<_, String>(0), expected_outcome_str);
    assert!(!obs_row.get::<_, bool>(1));
    assert!(!obs_row.get::<_, bool>(2));
    assert_eq!(obs_row.get::<_, String>(3), "issued_https_acquisition");
    assert_eq!(obs_row.get::<_, Uuid>(4), ipc_req.parent_claim_id);
    assert_eq!(
        obs_row.get::<_, i32>(5) as u32,
        ipc_req.parent_claim_revision
    );

    runs.start_phase(camp.run_id, RunPhase::DecisionTwo)
        .unwrap();
    runs.claim_phase(camp.run_id, RunPhase::DecisionTwo, &camp.rel)
        .unwrap();
    let pred = runs
        .https_predecessor(camp.run_id, 2)
        .unwrap()
        .expect("D2 predecessor");
    assert_eq!(pred["availability"], "committed");
    assert_eq!(pred["execution_mode"], "live");
    assert_eq!(pred["selected_endpoint_reference"], "endpoint_0");
    assert_eq!(pred["outcome"], expected_outcome_str);
    assert_eq!(pred["head_attempt_ref"], json!(att_id));
    assert_eq!(pred["head_result_ref"], json!(ipc_req.result_id));
    assert_eq!(pred["terrain_publication_ref"], json!(https_ev_id));

    let d2 = runs.https_step(camp.run_id, 2).unwrap().decision_id;
    let (d2_prep, d2_hash) = bind_public_step_input(&mut runs, &camp.req, d2, Some(pred));
    let d2_pack_val: Value = serde_json::from_str(d2_prep.prepared.utf8()).unwrap();
    assert_eq!(d2_pack_val["predecessor"]["outcome"], expected_outcome_str);
    assert_eq!(
        d2_pack_val["predecessor"]["selected_endpoint_reference"],
        "endpoint_0"
    );
    assert_eq!(
        d2_pack_val["predecessor"]["head_attempt_ref"],
        json!(att_id)
    );
    assert_eq!(
        d2_pack_val["predecessor"]["head_result_ref"],
        json!(ipc_req.result_id)
    );
    assert!(
        d2_pack_val["references"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == "https_0" && r["source"] == "issued_https_acquisition")
    );
    assert!(
        d2_pack_val["references"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == "previous_decision")
    );
    let mut prov2 = PublicProposalProvider::d2_defer();
    let (_, d2_pack, d2_rep) = commit_public_decision(
        a,
        &camp,
        &mut runs,
        RunPhase::DecisionTwo,
        d2,
        (&d2_prep, d2_hash),
        &mut prov2,
    );
    let StepAction::Terminal {
        step_index: 2,
        reason,
    } = runs.resolve_https_step_action(&camp.rec, 2).unwrap()
    else {
        panic!("expected D2 terminal defer");
    };
    camp.finish_lease();
    runs.terminate_https_loop(camp.run_id, 2, reason).unwrap();

    let held: Value = a
        .query_one(
            "SELECT execution.https_loop_protected_held($1,$2)",
            &[&camp.e, &camp.c],
        )
        .unwrap()
        .get(0);
    assert_eq!(held["calls"], 0);
    let sess_count: i64 = a
        .query_one(
            "SELECT count(*) FROM execution.live_effect_sessions WHERE run_id=$1",
            &[&camp.run_id],
        )
        .unwrap()
        .get(0);
    assert_eq!(sess_count, 1);

    let run_s = camp.run_id.to_string();
    let (ok_i, insp) = https_support::cli(&["m1-run-inspect", "--run", &run_s]);
    let (ok_r1, rec1) = https_support::cli(&["m1-run-recover", "--run", &run_s]);
    let (ok_r2, rec2) = https_support::cli(&["m1-run-recover", "--run", &run_s]);
    assert!(ok_i && ok_r1 && ok_r2);
    assert_eq!((&rec1, &rec2), (&insp, &insp));
    assert_eq!(insp["dns_effect_count"], 0);
    assert_eq!(insp["head_effect_count"], 1);
    assert_eq!(insp["decision_count"], 2);
    assert_eq!(insp["decision_history_count"], 2);
    assert_eq!(insp["terrain_history_count"], 1);
    let camp_terrain_hist: i64 = a
        .query_one(
            "SELECT count(*) FROM trajectory.terrain_history \
             WHERE engagement_id=$1 AND campaign_id=$2 AND status='accepted'",
            &[&camp.e, &camp.c],
        )
        .unwrap()
        .get(0);
    assert_eq!(camp_terrain_hist, 2);

    println!(
        "PUBLIC_HEAD_LINEAGE_METRICS outcome={expected_outcome_str} d1_pack={d1_pack} d1_gen_cfg={d1_gen} d1_rep={d1_rep} d2_pack={d2_pack} d2_gen_cfg={} d2_rep={d2_rep} ipc_req_frame={} ipc_ctrl_frame={} ipc_res_frame={} head_max_duration_ms={}",
        prov2.gen_cfg_bytes,
        proto.max_req_frame_bytes,
        proto.max_ctrl_frame_bytes,
        proto.last_res_frame_bytes,
        ipc_req.max_duration_ms
    );
}

#[ignore]
#[test]
fn public_head_application_lineage_consumes_feedback() {
    let _guard = native::qualified_existing_db();
    let mut a = native::admin();
    ensure_0041(&mut a);
    assert_outcome_lineage_episode(
        &mut a,
        HttpsOutcome::ConnectionFailed,
        0,
        "connection_failed",
    );
    assert_outcome_lineage_episode(&mut a, HttpsOutcome::HeadResponse, 200, "head_response");
    #[cfg(target_os = "linux")]
    crate::public_head_worker::assert_actual_worker_lineage_and_failure_controls(&mut a);
}

fn assert_result_substitution_and_attempt_bounds(a: &mut Client) {
    let (mut camp, mut runs) = setup_public_run(a, 120);
    let _ = drive_d1_select_head(a, &camp, &mut runs);
    let mut brk = broker();
    let rec: Value = brk
        .query_one(
            "SELECT execution.live_https_loop_head_reserve($1,1)",
            &[&camp.run_id],
        )
        .unwrap()
        .get(0);
    let ipc: HttpsIpcRequest = serde_json::from_value(rec["request"].clone()).unwrap();
    let g = ipc.session_generation as i64;
    // Wrong generation mismatches.
    let wrong_gen = brk
        .query_one(
            "SELECT execution.live_attempt_may_start($1,$2)",
            &[&ipc.attempt, &(g + 1)],
        )
        .unwrap_err();
    assert!(wrong_gen.as_db_error().is_some());
    let dl: i64 = brk
        .query_one(
            "SELECT execution.live_attempt_may_start($1,$2)",
            &[&ipc.attempt, &g],
        )
        .unwrap()
        .get(0);
    assert!(dl >= ipc.deadline_at_ms);
    let _: i64 = brk
        .query_one(
            "SELECT execution.live_attempt_head_phase($1,$2,'tls')",
            &[&ipc.attempt, &g],
        )
        .unwrap()
        .get(0);
    let _ = brk
        .query_one(
            "SELECT execution.live_attempt_head_phase($1,$2,'head')",
            &[&ipc.attempt, &g],
        )
        .unwrap()
        .get::<_, i64>(0);

    // Before STOP, an otherwise-current HEAD attempt passes live_attempt_current,
    // while varying only attempt_kind to dns_refresh fails with P0001/live_effect_refused.
    let cur_dl: i64 = brk
        .query_one(
            "SELECT execution.live_attempt_current($1,$2)",
            &[&ipc.attempt, &g],
        )
        .unwrap()
        .get(0);
    assert!(cur_dl >= ipc.deadline_at_ms);
    a.execute(
        "UPDATE execution.live_effect_sessions SET attempt_kind='dns_refresh' WHERE attempt=$1",
        &[&ipc.attempt],
    )
    .unwrap();
    let bound_err = brk
        .query_one(
            "SELECT execution.live_attempt_current($1,$2)",
            &[&ipc.attempt, &g],
        )
        .expect_err("non-head public attempt_kind must be refused before STOP");
    assert_db_raise(
        bound_err,
        "live_effect_refused",
        "public non-head attempt_kind",
    );
    a.execute(
        "UPDATE execution.live_effect_sessions SET attempt_kind='head' WHERE attempt=$1",
        &[&ipc.attempt],
    )
    .unwrap();
    assert!(
        brk.query_one(
            "SELECT execution.live_attempt_current($1,$2)",
            &[&ipc.attempt, &g],
        )
        .is_ok()
    );

    let obs_ms = ipc
        .authority_evaluated_at_ms
        .max(ipc.deadline_at_ms - i64::from(ipc.max_duration_ms));
    let ok_safe = PublicHeadProtocol::build_safe_result(
        &ipc,
        HttpsOutcome::HeadResponse,
        200,
        PUBLIC_SCOPE_LIMITATION,
        obs_ms,
    );
    let ok_head = ok_safe.into_head_result(&ipc).unwrap();
    let ok_head_json = serde_json::to_value(&ok_head).unwrap();

    // Cross-profile LAB limitation rejected by private_live_https_result_shape on public session.
    let bad_safe = PublicHeadProtocol::build_safe_result(
        &ipc,
        HttpsOutcome::HeadResponse,
        200,
        LAB_SCOPE_LIMITATION,
        obs_ms,
    );
    let mut bad_head_json = ok_head_json.clone();
    bad_head_json["limitations"] = serde_json::to_value(&bad_safe.limitations).unwrap();
    let err_lab_lim = brk
        .execute(
            "SELECT execution.live_attempt_head_result($1,$2,$3,$4)",
            &[
                &ipc.attempt,
                &g,
                &serde_json::to_value(&bad_safe).unwrap(),
                &bad_head_json,
            ],
        )
        .expect_err("LAB limitation rejected on public attempt");
    assert_db_raise(
        err_lab_lim,
        "live_result_refused",
        "cross_profile_limitation",
    );

    // Symmetric SQL check: LAB request rejects public scope limitation and accepts LAB limitation.
    let mut lab_req = rec["request"].clone();
    lab_req["run_profile"] = json!("autonomous-https-genai-lab-v1");
    let lab_rejects_pub: bool = a
        .query_one(
            "SELECT execution.private_live_https_result_shape($1,$2,'head',$3)",
            &[&serde_json::to_value(&ok_safe).unwrap(), &lab_req, &obs_ms],
        )
        .unwrap()
        .get(0);
    assert!(
        !lab_rejects_pub,
        "LAB request must reject public limitation"
    );
    let lab_accepts_lab: bool = a
        .query_one(
            "SELECT execution.private_live_https_result_shape($1,$2,'head',$3)",
            &[&serde_json::to_value(&bad_safe).unwrap(), &lab_req, &obs_ms],
        )
        .unwrap()
        .get(0);
    assert!(lab_accepts_lab, "LAB request must accept LAB limitation");

    // Public limitation accepted on public session, then conflicting duplicate rejected.
    brk.execute(
        "SELECT execution.live_attempt_head_result($1,$2,$3,$4)",
        &[
            &ipc.attempt,
            &g,
            &serde_json::to_value(&ok_safe).unwrap(),
            &ok_head_json,
        ],
    )
    .unwrap();
    let dup_safe = PublicHeadProtocol::build_safe_result(
        &ipc,
        HttpsOutcome::HeadResponse,
        204,
        PUBLIC_SCOPE_LIMITATION,
        obs_ms,
    );
    let dup_err = brk
        .execute(
            "SELECT execution.live_attempt_head_result($1,$2,$3,$4)",
            &[
                &ipc.attempt,
                &g,
                &serde_json::to_value(&dup_safe).unwrap(),
                &serde_json::to_value(&ok_head).unwrap(),
            ],
        )
        .expect_err("conflicting duplicate result refused");
    assert_db_raise(dup_err, "live_result_conflict", "live_result_conflict");

    brk.execute(
        "SELECT execution.live_attempt_stop($1,$2,true)",
        &[&ipc.attempt, &g],
    )
    .unwrap();
    let stopped_err = brk
        .query_one(
            "SELECT execution.live_attempt_current($1,$2)",
            &[&ipc.attempt, &g],
        )
        .expect_err("stopped/closed attempt must be refused");
    assert_db_raise(
        stopped_err,
        "live_effect_stopped",
        "stopped attempt current-use",
    );

    // Identical duplicate Terrain HTTPS delivery succeeds idempotently; conflicting replay -> Fail::Conflict("input_mismatch").
    let step1 = runs.https_step(camp.run_id, 1).unwrap();
    let op = duskweave::mission::OperationId(step1.head_terrain_operation_id.unwrap());
    let mut ms = PgMissionStore::new(native::client("DW_TEST_DATABASE_URL"));
    let mut ts = PgTerrainStore::new(native::client("DW_TERRAIN_DATABASE_URL"));
    let ev = PgHttpsTerrainStore::new(&mut ts)
        .record_https(&mut ms, &ok_head, op)
        .unwrap();
    let ev_dup = PgHttpsTerrainStore::new(&mut ts)
        .record_https(&mut ms, &ok_head, op)
        .unwrap();
    assert_eq!(ev_dup, ev);
    // History-pending dependency refusal before trajectory.terrain_history accepted row!
    assert_eq!(
        runs.complete_phase(camp.run_id, RunPhase::AcquisitionOne)
            .unwrap_err(),
        Fail::State("run_publication_pending")
    );
    let terrain_err = brk
        .execute(
            "SELECT execution.run_phase_complete($1,'acquisition_one')",
            &[&camp.run_id],
        )
        .unwrap_err();
    assert_db_raise(terrain_err, "run_terrain_pending", "run_terrain_pending");
    let mut alt_head = ok_head.clone();
    alt_head.uncertainty_seconds = 2;
    assert_eq!(
        PgHttpsTerrainStore::new(&mut ts)
            .record_https(&mut ms, &alt_head, op)
            .unwrap_err(),
        Fail::Conflict("input_mismatch")
    );

    // Recover after committing missing HTTPS history!
    let mut tj = native::client("DW_TRAJECTORY_DATABASE_URL");
    assert_eq!(
        record_https_terrain_history(&mut tj, &ev).unwrap(),
        HistoryStatus::Completed
    );
    runs.complete_phase(camp.run_id, RunPhase::AcquisitionOne)
        .unwrap();
    assert!(runs.https_predecessor(camp.run_id, 2).unwrap().is_some());
    camp.finish_lease();
    let _ = runs.stop(camp.run_id);
}

#[ignore]
#[test]
fn public_head_refusals_and_recovery_preserve_closed_boundaries() {
    let _guard = native::qualified_existing_db();
    let mut a = native::admin();
    ensure_0041(&mut a);
    assert_negative_source_controls(&mut a);
    assert_reserve_negative_matrix(&mut a);
    assert_result_substitution_and_attempt_bounds(&mut a);
    assert_unknown_and_recovery(&mut a);
    public_head_fencing::run_all(&mut a);
    public_head_decision::assert_missing_lease_expires_at_bound(&mut a);
}
