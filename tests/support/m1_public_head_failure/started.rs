//! Post-`may_start` HTTPS HEAD failure assertions through the real application owner.
use super::{FaultStore, StoreFault, StubHeadBoundary, assert_ctrl_state, run_head_with_store};
use crate::m1_run_effect::https_loop::live::public_head_tests::pg;
use duskweave::Fail;
use duskweave::m1_run::{RunPhase, RunRecord};
use duskweave::postgres_m1_effect::https_loop::PgHttpsAttemptStore;
use duskweave::postgres_m1_run::PgRunStore;
use postgres::Client;
use uuid::Uuid;

pub(super) fn assert_committed_may_start_lost_ack_unknown(
    admin: &mut Client,
    rec: &RunRecord,
    runs: &mut PgRunStore,
    phase: RunPhase,
    step_idx: usize,
) {
    let mut store = FaultStore {
        inner: PgHttpsAttemptStore::new(pg("DW_INFERENCE_BROKER_DATABASE_URL")),
        fault: StoreFault::MayStartLostAck,
    };
    let mut boundary = StubHeadBoundary::new(None, true);
    let err = run_head_with_store(runs, rec, phase, &mut store, &mut boundary)
        .expect_err("committed may_start with lost ack must stay UNKNOWN");
    assert_eq!(err, Fail::State("live_effect_release_refused"));
    assert_eq!(
        (
            boundary.ready_calls,
            boundary.start_calls,
            boundary.poll_calls,
            boundary.stop_calls
        ),
        (1, 0, 0, 1)
    );
    let st = runs.https_step(rec.request.run_id, step_idx).unwrap();
    let att = st.head_attempt_id.unwrap();
    assert_eq!(st.status, "unknown");
    assert_eq!(st.head_outcome.as_deref(), Some("unknown"));
    assert_eq!(
        st.disposition.as_deref(),
        Some("live_effect_release_refused")
    );
    assert_ctrl_state(
        admin,
        att,
        ("closed", true, true, Some("connect")),
        &["reserved", "may_start", "closed"],
    );
    let _ = runs.stop(rec.request.run_id);
}

pub(super) fn assert_public_post_start_transport_loss_unknown(admin: &mut Client) {
    let (rec, mut runs) = super::seed_public_head_ready(admin);
    let mut store = PgHttpsAttemptStore::new(pg("DW_INFERENCE_BROKER_DATABASE_URL"));
    let mut boundary = StubHeadBoundary::new(None, true);

    // Drive persisted public run through run_head_with_store -> LiveOps/acquire_with ->
    // real controller/store -> READY + START -> poll(https_ipc_failure) -> production handle_head_error.
    // Do NOT call mark_https_effect_unknown directly in this test.
    let err = run_head_with_store(
        &mut runs,
        &rec,
        RunPhase::AcquisitionOne,
        &mut store,
        &mut boundary,
    )
    .expect_err("public post-START transport loss must fail closed");
    assert_eq!(err, Fail::State("https_ipc_failure"));
    assert_eq!(
        (
            boundary.ready_calls,
            boundary.start_calls,
            boundary.poll_calls,
            boundary.stop_calls
        ),
        (1, 1, 1, 1)
    );
    let sess = admin
        .query_one(
            "SELECT attempt, (SELECT count(*) FROM execution.live_effect_sessions WHERE run_id=$1) \
             FROM execution.live_effect_sessions WHERE run_id=$1 AND step_index=1",
            &[&rec.request.run_id],
        )
        .expect("single step-1 session retained");
    let orig_attempt: Uuid = sess.get(0);
    assert_eq!(sess.get::<_, i64>(1), 1);

    let st = runs.https_step(rec.request.run_id, 1).unwrap();
    assert_eq!(st.head_attempt_id, Some(orig_attempt));
    assert_eq!(st.status, "unknown");
    assert_eq!(st.head_outcome.as_deref(), Some("unknown"));
    assert_eq!(st.disposition.as_deref(), Some("https_ipc_failure"));
    assert_ctrl_state(
        admin,
        orig_attempt,
        ("closed", true, true, Some("connect")),
        &["reserved", "may_start", "closed"],
    );
    let _ = runs.stop(rec.request.run_id);
}
