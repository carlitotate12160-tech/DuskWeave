//! Actual single-use Go capture/exporter integration and failure controls over schema 0041.
use crate::https_support;
use crate::native;
use crate::pub_fixture::{PUBLIC_HOST, PUBLIC_RESOLVER, broker};
use crate::public_head_fixture::{
    PUBLIC_TARGET_IPV4, PublicCampaign, PublicProposalProvider, attempt_event_phases,
    bind_public_step_input, commit_public_decision, drive_d1_select_head, setup_public_run,
};
use crate::public_head_protocol::deliver_head_and_complete_acq1;
use crate::public_pair::BuiltPairImage;
use crate::public_pair::boundary::PairBoundary;
use duskweave::Fail;
use duskweave::m1_effect_control::authority::RestrictedWithdrawal;
use duskweave::m1_effect_control::https::acquire;
use duskweave::m1_effect_session::EffectPhase;
use duskweave::m1_effect_session::attempt::HttpsAttemptStore;
use duskweave::m1_https::ipc::{
    HTTPS_IPC_MAX_CONTROL, HTTPS_IPC_MAX_FRAME, HttpsIpcRequest, HttpsPhase,
};
use duskweave::m1_inference_profile::HTTPS_PUBLIC_RUN_PROFILE;
use duskweave::m1_run::RunPhase;
use duskweave::mission::OperationId;
use duskweave::postgres_m1_effect::PgStopWriter;
use duskweave::postgres_m1_effect::https_loop::PgHttpsAttemptStore;
use duskweave::postgres_m1_run::PgRunStore;
use duskweave::postgres_m1_run::https_loop::StepAction;
use duskweave::withdrawal::{WithdrawalReason, WithdrawalRequest};
use postgres::Client;
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use uuid::Uuid;

fn assert_control_row(
    a: &mut Client,
    attempt: Uuid,
    expected: (&str, bool, bool, Option<&str>),
    phases: &[&str],
) {
    let row = a
        .query_one(
            "SELECT phase, disposal_confirmed, possibly_started, granted_phase \
             FROM execution.live_effect_control WHERE attempt=$1",
            &[&attempt],
        )
        .unwrap();
    assert_eq!(
        (
            row.get::<_, String>(0).as_str(),
            row.get::<_, bool>(1),
            row.get::<_, bool>(2),
            row.get::<_, Option<String>>(3).as_deref()
        ),
        expected
    );
    assert_eq!(attempt_event_phases(a, attempt), phases);
}

fn assert_sql_request_matches(a: &mut Client, attempt: Uuid, sent: &HttpsIpcRequest) {
    let req_row: Value = a
        .query_one(
            "SELECT request FROM execution.live_effect_sessions WHERE attempt=$1",
            &[&attempt],
        )
        .unwrap()
        .get(0);
    let sql_req: HttpsIpcRequest = serde_json::from_value(req_row).unwrap();
    assert_eq!(sql_req, *sent);
    assert_eq!(sql_req.run_profile, HTTPS_PUBLIC_RUN_PROFILE);
    assert_eq!(sql_req.execution_mode, "live");
    assert_eq!(sql_req.profile, "https-head-v1");
    assert_eq!(sql_req.hostname, PUBLIC_HOST);
    assert_eq!(sql_req.ipv4, PUBLIC_TARGET_IPV4);
    assert_eq!(sql_req.resolver_ipv4, PUBLIC_RESOLVER);
    assert_eq!(sql_req.step_index, 1);
    assert_eq!(sql_req.attempt_kind, "head");
    assert_eq!(sql_req.max_duration_ms, 5000);
}

fn assert_d2_consumes_actual_connection_failed(
    a: &mut Client,
    camp: &mut PublicCampaign,
    runs: &mut PgRunStore,
    att_id: Uuid,
    ipc_req: &HttpsIpcRequest,
    https_ev_id: Uuid,
) -> (usize, usize, usize, usize) {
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
    assert_eq!(pred["outcome"], "connection_failed");
    assert_eq!(pred["head_attempt_ref"], json!(att_id));
    assert_eq!(pred["head_result_ref"], json!(ipc_req.result_id));
    assert_eq!(pred["terrain_publication_ref"], json!(https_ev_id));

    let d2 = runs.https_step(camp.run_id, 2).unwrap().decision_id;
    let (d2_prep, d2_hash) = bind_public_step_input(runs, &camp.req, d2, Some(pred));
    let d2_pack_val: Value = serde_json::from_str(d2_prep.prepared.utf8()).unwrap();
    assert_eq!(d2_pack_val["predecessor"]["outcome"], "connection_failed");
    assert_eq!(
        d2_pack_val["predecessor"]["head_attempt_ref"],
        json!(att_id)
    );
    assert_eq!(
        d2_pack_val["predecessor"]["head_result_ref"],
        json!(ipc_req.result_id)
    );
    let refs = d2_pack_val["references"].as_array().unwrap();
    assert!(
        refs.iter()
            .any(|r| r["id"] == "https_0" && r["source"] == "issued_https_acquisition")
    );
    assert!(refs.iter().any(|r| r["id"] == "previous_decision"));

    let mut prov2 = PublicProposalProvider::d2_defer();
    let (_, d2_pack, d2_rep) = commit_public_decision(
        a,
        camp,
        runs,
        RunPhase::DecisionTwo,
        d2,
        (&d2_prep, d2_hash),
        &mut prov2,
    );
    assert_eq!(prov2.calls, 1);
    let StepAction::Terminal {
        step_index: 2,
        reason,
    } = runs.resolve_https_step_action(&camp.rec, 2).unwrap()
    else {
        panic!("expected D2 terminal defer");
    };
    camp.finish_lease();
    runs.terminate_https_loop(camp.run_id, 2, reason).unwrap();
    (d2_pack, prov2.gen_cfg_bytes, d2_rep, prov2.calls)
}

fn assert_terminal_inspect_and_recover(a: &mut Client, camp: &PublicCampaign) -> Value {
    let run_s = camp.run_id.to_string();
    let (ok_i, insp) = https_support::cli(&["m1-run-inspect", "--run", &run_s]);
    let (ok_r1, rec1) = https_support::cli(&["m1-run-recover", "--run", &run_s]);
    let (ok_r2, rec2) = https_support::cli(&["m1-run-recover", "--run", &run_s]);
    assert!(ok_i && ok_r1 && ok_r2);
    assert_eq!((&rec1, &rec2), (&insp, &insp));
    assert_eq!(insp["run_id"], json!(camp.run_id));
    assert_eq!(insp["status"], "deferred");
    assert_eq!(insp["dns_effect_count"], 0);
    assert_eq!(insp["head_effect_count"], 1);
    assert_eq!(insp["decision_count"], 2);
    assert_eq!(insp["decision_history_count"], 2);
    assert_eq!(insp["terrain_history_count"], 1);
    let counts = a
        .query_one(
            "SELECT (SELECT count(*) FROM execution.live_effect_sessions WHERE run_id=$1), \
                    (SELECT count(*) FROM execution.inference_reservations WHERE engagement_id=$2 AND campaign_id=$3), \
                    (SELECT count(*) FROM trajectory.terrain_history WHERE engagement_id=$2 AND campaign_id=$3 AND status='accepted')",
            &[&camp.run_id, &camp.e, &camp.c],
        )
        .unwrap();
    assert_eq!(counts.get::<_, i64>(0), 1);
    assert_eq!(counts.get::<_, i64>(1), 2);
    assert_eq!(counts.get::<_, i64>(2), 2);
    insp
}

fn assert_actual_worker_connection_failed_episode(a: &mut Client, built: &BuiltPairImage) {
    // Prepare the fresh network-disabled pair BEFORE acquiring short-lived run/DNS clocks.
    let pair = built.spawn_pair("lineage");
    let (mut camp, mut runs) = setup_public_run(a, 120);
    let (d1_prep, d1_pack, d1_gen, d1_rep) = drive_d1_select_head(a, &camp, &mut runs);
    let d1_pack_len = d1_prep.prepared.utf8().len();

    let observed_before_start = Arc::new(AtomicBool::new(false));
    let seen_flag = Arc::clone(&observed_before_start);
    let sent_req = Arc::new(std::sync::Mutex::new(None::<HttpsIpcRequest>));
    let sent_slot = Arc::clone(&sent_req);

    let mut store = PgHttpsAttemptStore::new(broker());
    let mut boundary =
        PairBoundary::new(pair).with_before_start(move |q, phase, deadline, cap_ok, exp_ok| {
            assert_eq!(phase, HttpsPhase::Connect);
            assert!(cap_ok && exp_ok, "pair must wait alive before START");
            let cur = PgHttpsAttemptStore::new(broker())
                .inspect_head(q.attempt)
                .unwrap();
            assert_eq!(cur.phase, EffectPhase::MayStart);
            assert!(cur.possibly_started);
            assert_eq!(cur.granted_phase, Some(HttpsPhase::Connect));
            assert!(cur.result.is_none());
            assert_eq!(cur.attempt_deadline_at_ms, deadline);
            assert_eq!(cur.request, *q);
            *sent_slot.lock().unwrap() = Some(q.clone());
            seen_flag.store(true, Ordering::SeqCst);
        });

    acquire(&mut store, &mut boundary, camp.run_id, 1).expect("actual Go pair connection_failed");
    assert!(observed_before_start.load(Ordering::SeqCst));
    assert_eq!(
        (
            boundary.ready_calls,
            boundary.start_calls,
            boundary.ack_calls,
            boundary.stop_calls
        ),
        (1, 1, 1, 0)
    );
    assert!(boundary.req_frame_bytes <= HTTPS_IPC_MAX_FRAME);
    assert!(boundary.max_ctrl_frame_bytes <= HTTPS_IPC_MAX_CONTROL);
    assert!(boundary.last_res_frame_bytes <= HTTPS_IPC_MAX_FRAME);

    let ipc_req = sent_req
        .lock()
        .unwrap()
        .clone()
        .expect("captured SQL request");
    let step1 = runs.https_step(camp.run_id, 1).unwrap();
    let att_id = step1.head_attempt_id.unwrap();
    assert_eq!(att_id, ipc_req.attempt);
    assert_sql_request_matches(a, att_id, &ipc_req);
    assert_control_row(
        a,
        att_id,
        ("closed", true, true, Some("connect")),
        &["reserved", "may_start", "result_recorded", "closed"],
    );

    let https_ev_id = deliver_head_and_complete_acq1(&mut runs, camp.run_id, true);
    let obs = a
        .query_one(
            "SELECT outcome, whole_host_proven, objective_completed, source_kind \
             FROM terrain.https_observations WHERE engagement_id=$1 AND campaign_id=$2",
            &[&camp.e, &camp.c],
        )
        .unwrap();
    assert_eq!(obs.get::<_, String>(0), "connection_failed");
    assert!(!obs.get::<_, bool>(1));
    assert!(!obs.get::<_, bool>(2));
    assert_eq!(obs.get::<_, String>(3), "issued_https_acquisition");

    let (d2_pack, d2_gen, d2_rep, d2_calls) = assert_d2_consumes_actual_connection_failed(
        a,
        &mut camp,
        &mut runs,
        att_id,
        &ipc_req,
        https_ev_id,
    );
    assert_eq!(d2_calls, 1);
    let held: Value = a
        .query_one(
            "SELECT execution.https_loop_protected_held($1,$2)",
            &[&camp.e, &camp.c],
        )
        .unwrap()
        .get(0);
    assert_eq!(held["calls"], 0);
    let _ = assert_terminal_inspect_and_recover(a, &camp);

    println!(
        "ACTUAL_WORKER_LINEAGE_METRICS d1_pack={} ({}) d1_gen={} d1_rep={} d2_pack={} d2_gen={} d2_rep={} req_payload={} req_frame={} ctrl_frame={} res_payload={} res_frame={} head_max_duration_ms={} image={} capture_sha256={} exporter_sha256={}",
        d1_pack,
        d1_pack_len,
        d1_gen,
        d1_rep,
        d2_pack,
        d2_gen,
        d2_rep,
        boundary.req_payload_bytes,
        boundary.req_frame_bytes,
        boundary.max_ctrl_frame_bytes,
        boundary.last_res_payload_bytes,
        boundary.last_res_frame_bytes,
        ipc_req.max_duration_ms,
        built.image_id,
        built.capture_sha256,
        built.exporter_sha256
    );
}

/// Port-level effect-controller refusal witness with actual Go pair; direct `runs.block_https_head`
/// records step fixture state after controller refusal (not `handle_head_error` proof).
fn assert_actual_pair_no_start_after_may_start_refusal(a: &mut Client, built: &BuiltPairImage) {
    let pair = built.spawn_pair("refuse");
    let (mut camp, mut runs) = setup_public_run(a, 120);
    let _ = drive_d1_select_head(a, &camp, &mut runs);
    let m = camp.req.context.mission.clone();
    let mut store = PgHttpsAttemptStore::new(broker());
    let mut boundary = PairBoundary::new(pair).with_after_ready(move |_| {
        let mut sw = PgStopWriter::scoped(native::client("DW_STOP_WRITER_DATABASE_URL"));
        let wreq = WithdrawalRequest {
            engagement_id: m.engagement_id,
            campaign_id: m.campaign_id,
            operator_ref: m.operator_ref,
            expected_mission_revision: 1,
            reason: WithdrawalReason::OperatorRequested,
        };
        RestrictedWithdrawal::withdraw(&mut sw, &wreq, OperationId(Uuid::new_v4()), false).unwrap();
    });
    let err = acquire(&mut store, &mut boundary, camp.run_id, 1)
        .expect_err("real may_start refusal after withdrawal must reject");
    assert_eq!(err, Fail::State("live_effect_release_refused"));
    assert_eq!(
        (
            boundary.ready_calls,
            boundary.start_calls,
            boundary.stop_calls
        ),
        (1, 0, 1)
    );
    runs.block_https_head(camp.run_id, 1, "live_effect_release_refused")
        .unwrap();
    let st1 = runs.https_step(camp.run_id, 1).unwrap();
    let att = st1.head_attempt_id.unwrap();
    assert_eq!(st1.head_outcome.as_deref(), Some("blocked"));
    assert_eq!(
        st1.disposition.as_deref(),
        Some("live_effect_release_refused")
    );
    assert_control_row(
        a,
        att,
        ("closed", true, false, None),
        &["reserved", "closed"],
    );
    let lease_res = camp.lease.take().unwrap().finish();
    assert!(
        matches!(lease_res, Ok(_) | Err(Fail::State("run_stopped"))),
        "unexpected lease outcome after withdrawal: {lease_res:?}"
    );
    assert_eq!(runs.renew(camp.run_id), Err(Fail::State("run_stopped")));
    let _ = runs.stop(camp.run_id);
}

#[derive(Debug, PartialEq)]
struct LossRecoverySnapshot {
    attempt: Uuid,
    result_id: Uuid,
    request: Value,
    session_generation: i64,
    control_state: (String, bool, bool, Option<String>),
    event_phases: Vec<String>,
    step_state: (
        String,
        Option<String>,
        Option<String>,
        Option<Uuid>,
        Option<Uuid>,
    ),
    charged: Value,
    /// `[sessions, controls, events, results, held_calls, reservations, decisions, dec_hist, https_obs, terrain_hist]`
    counts: [i64; 10],
}

fn capture_loss_recovery_snapshot(
    a: &mut Client,
    runs: &mut PgRunStore,
    camp: &PublicCampaign,
) -> LossRecoverySnapshot {
    let st = runs.https_step(camp.run_id, 1).unwrap();
    let r = a
        .query_one(
            "SELECT s.attempt, (s.request->>'result_id')::uuid, s.request, s.generation, \
                    c.phase, c.disposal_confirmed, c.possibly_started, c.granted_phase, \
                    execution.inference_capacity_snapshot($2,$3)->'charged', \
                    (SELECT count(*) FROM execution.live_effect_sessions WHERE run_id=$1), \
                    (SELECT count(*) FROM execution.live_effect_control x JOIN execution.live_effect_sessions y USING (attempt) WHERE y.run_id=$1), \
                    (SELECT count(*) FROM execution.live_effect_events x JOIN execution.live_effect_sessions y USING (attempt) WHERE y.run_id=$1), \
                    (SELECT count(*) FROM execution.live_https_results WHERE run_id=$1), \
                    (execution.https_loop_protected_held($2,$3)->>'calls')::bigint, \
                    (SELECT count(*) FROM execution.inference_reservations WHERE engagement_id=$2 AND campaign_id=$3), \
                    (SELECT count(*) FROM cognition.reasoning_decisions WHERE e=$2 AND c=$3), \
                    (SELECT count(*) FROM trajectory.reasoning_history WHERE engagement_id=$2 AND campaign_id=$3), \
                    (SELECT count(*) FROM terrain.https_observations WHERE engagement_id=$2 AND campaign_id=$3), \
                    (SELECT count(*) FROM trajectory.terrain_history WHERE engagement_id=$2 AND campaign_id=$3) \
             FROM execution.live_effect_sessions s \
             JOIN execution.live_effect_control c ON c.attempt=s.attempt \
             WHERE s.run_id=$1 AND s.step_index=1",
            &[&camp.run_id, &camp.e, &camp.c],
        )
        .unwrap();
    let attempt: Uuid = r.get(0);
    LossRecoverySnapshot {
        attempt,
        result_id: r.get(1),
        request: r.get(2),
        session_generation: r.get(3),
        control_state: (r.get(4), r.get(5), r.get(6), r.get(7)),
        event_phases: attempt_event_phases(a, attempt),
        step_state: (
            st.status,
            st.head_outcome,
            st.disposition,
            st.head_attempt_id,
            st.head_result_id,
        ),
        charged: r.get(8),
        counts: [
            r.get(9),
            r.get(10),
            r.get(11),
            r.get(12),
            r.get(13),
            r.get(14),
            r.get(15),
            r.get(16),
            r.get(17),
            r.get(18),
        ],
    }
}

/// Port-level effect-controller witness with actual Go pair: direct `runs.mark_https_effect_unknown`
/// and `runs.unknown` below are application/parent-state fixture setup to exercise `m1-run-inspect`
/// and `m1-run-recover` recovery; they do not prove `handle_head_error` or `drive_phase`.
fn assert_actual_pair_loss_after_committed_may_start(a: &mut Client, built: &BuiltPairImage) {
    let pair = built.spawn_pair("loss");
    let (mut camp, mut runs) = setup_public_run(a, 120);
    let _ = drive_d1_select_head(a, &camp, &mut runs);
    let mut store = PgHttpsAttemptStore::new(broker());
    let mut boundary = PairBoundary::new(pair).with_loss_after_start("https_ipc_failure");
    let err = acquire(&mut store, &mut boundary, camp.run_id, 1)
        .expect_err("transport loss after committed may_start must fail closed");
    assert_eq!(err, Fail::State("https_ipc_failure"));
    assert_eq!(
        (
            boundary.ready_calls,
            boundary.start_calls,
            boundary.stop_calls
        ),
        (1, 1, 1)
    );
    // Manual application/parent-state fixture setup for recovery (port-level witness only).
    runs.mark_https_effect_unknown(camp.run_id, 1, "head", "https_ipc_failure")
        .unwrap();
    camp.finish_lease();
    runs.unknown(camp.run_id, RunPhase::AcquisitionOne).unwrap();

    let before = capture_loss_recovery_snapshot(a, &mut runs, &camp);
    assert_eq!(
        before.control_state,
        ("closed".into(), true, true, Some("connect".into()))
    );
    assert_eq!(before.event_phases, ["reserved", "may_start", "closed"]);
    assert_eq!(before.counts, [1, 1, 3, 0, 2, 1, 1, 1, 0, 1]);
    assert_eq!(
        before.step_state,
        (
            "unknown".into(),
            Some("unknown".into()),
            Some("https_ipc_failure".into()),
            Some(before.attempt),
            None,
        )
    );

    let run_s = camp.run_id.to_string();
    let (ok_i, insp) = https_support::cli(&["m1-run-inspect", "--run", &run_s]);
    assert!(ok_i && insp["status"] == "unknown");
    assert_eq!(capture_loss_recovery_snapshot(a, &mut runs, &camp), before);
    for _ in 0..2 {
        let (ok_r, rec) = https_support::cli(&["m1-run-recover", "--run", &run_s]);
        assert!(ok_r && rec == insp);
        assert_eq!(capture_loss_recovery_snapshot(a, &mut runs, &camp), before);
    }
}

pub(crate) fn assert_actual_worker_lineage_and_failure_controls(a: &mut Client) {
    let built = BuiltPairImage::prepare_public("dwpubint");
    assert_actual_worker_connection_failed_episode(a, &built);
    assert_actual_pair_no_start_after_may_start_refusal(a, &built);
    assert_actual_pair_loss_after_committed_may_start(a, &built);
    built.cleanup().unwrap();
}
