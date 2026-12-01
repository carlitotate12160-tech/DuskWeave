use super::public_head_tests::{now_ms, pg};
use super::tests::{prepare_step2, seed_run};
use super::{
    LiveLoopMode, LiveOps, acquire_with, is_head_blockable_refusal, production_head_controller,
};
use duskweave::m1_effect_control::authority::RestrictedWithdrawal;
use duskweave::m1_effect_control::https::{HttpsBoundary, HttpsEvent, acquire_with_clock};
use duskweave::m1_effect_session::attempt::{HttpsAttemptSession, HttpsAttemptStore};
use duskweave::m1_https::HttpsHeadResult;
use duskweave::m1_https::ipc::{HttpsIpcRequest, HttpsPhase, HttpsSafeResult};
use duskweave::m1_reasoning::inference::{Provider, Received, Usage};
use duskweave::m1_reasoning::proposal::ProposalBasis;
use duskweave::m1_reasoning::request::BoundCall;
use duskweave::m1_run::{RunPhase, RunRecord};
use duskweave::mission::OperationId;
use duskweave::postgres_m1_effect::PgStopWriter;
use duskweave::postgres_m1_effect::https_loop::PgHttpsAttemptStore;
use duskweave::postgres_m1_run::PgRunStore;
use duskweave::withdrawal::{WithdrawalReason, WithdrawalRequest};
use duskweave::{Fail, Res};
use postgres::Client;
use serde_json::json;
use std::time::Instant;
use uuid::Uuid;

type ReadyHook = Box<dyn FnMut(&HttpsIpcRequest)>;

struct StubHeadBoundary {
    ready_err: Option<&'static str>,
    disposed_on_stop: bool,
    on_ready: Option<ReadyHook>,
    ready_calls: usize,
    start_calls: usize,
    stop_calls: usize,
}

impl StubHeadBoundary {
    fn new(ready_err: Option<&'static str>, disposed_on_stop: bool) -> Self {
        Self {
            ready_err,
            disposed_on_stop,
            on_ready: None,
            ready_calls: 0,
            start_calls: 0,
            stop_calls: 0,
        }
    }

    fn with_ready_hook(mut self, hook: impl FnMut(&HttpsIpcRequest) + 'static) -> Self {
        self.on_ready = Some(Box::new(hook));
        self
    }
}

impl HttpsBoundary for StubHeadBoundary {
    fn ready_connect(&mut self, q: &HttpsIpcRequest) -> Res<()> {
        self.ready_calls += 1;
        if let Some(hook) = self.on_ready.as_mut() {
            hook(q);
        }
        match self.ready_err {
            Some(code) => Err(Fail::State(code)),
            None => Ok(()),
        }
    }

    fn start_phase(&mut self, _: &HttpsIpcRequest, _: HttpsPhase, _: i64) -> Res<()> {
        self.start_calls += 1;
        Ok(())
    }

    fn poll(&mut self) -> Res<Option<HttpsEvent>> {
        Err(Fail::State("https_ipc_failure"))
    }

    fn renew(&mut self, _: &HttpsIpcRequest, _: i64) -> Res<()> {
        Ok(())
    }

    fn acknowledge(&mut self, _: &HttpsIpcRequest) -> Res<bool> {
        Ok(true)
    }

    fn stop(&mut self) -> Res<bool> {
        self.stop_calls += 1;
        Ok(self.disposed_on_stop)
    }
}

enum StoreFault {
    MayStartLostAck,
    CloseDisposedFail,
}

struct FaultStore {
    inner: PgHttpsAttemptStore,
    fault: StoreFault,
}

impl HttpsAttemptStore for FaultStore {
    fn reserve_head(&mut self, run: Uuid, step_index: u32) -> Res<HttpsAttemptSession> {
        self.inner.reserve_head(run, step_index)
    }
    fn inspect_head(&mut self, attempt: Uuid) -> Res<HttpsAttemptSession> {
        self.inner.inspect_head(attempt)
    }
    fn current_deadline(&mut self, session: &HttpsAttemptSession) -> Res<i64> {
        self.inner.current_deadline(session)
    }
    fn may_start(&mut self, session: &HttpsAttemptSession) -> Res<i64> {
        let _dl = self.inner.may_start(session)?;
        match self.fault {
            StoreFault::MayStartLostAck => Err(Fail::State("live_effect_release_refused")),
            StoreFault::CloseDisposedFail => Ok(_dl),
        }
    }
    fn advance_phase(&mut self, session: &HttpsAttemptSession, phase: HttpsPhase) -> Res<i64> {
        self.inner.advance_phase(session, phase)
    }
    fn record_result(
        &mut self,
        session: &HttpsAttemptSession,
        result: &HttpsSafeResult,
        head_result: &HttpsHeadResult,
    ) -> Res<()> {
        self.inner.record_result(session, result, head_result)
    }
    fn stop(&mut self, session: &HttpsAttemptSession) -> Res<()> {
        self.inner.stop(session)
    }
    fn close_disposed(&mut self, session: &HttpsAttemptSession) -> Res<()> {
        match self.fault {
            StoreFault::CloseDisposedFail => Err(Fail::Store("live_effect_unavailable")),
            StoreFault::MayStartLostAck => self.inner.close_disposed(session),
        }
    }
}

struct PublicD1HeadProvider;

impl Provider for PublicD1HeadProvider {
    fn prepare(&mut self, _: &BoundCall, _: Instant) -> Result<(), &'static str> {
        Ok(())
    }
    fn call(
        &mut self,
        _: &BoundCall,
        _: Instant,
        basis: &mut dyn ProposalBasis,
        release: &mut dyn FnMut() -> Result<(), &'static str>,
    ) -> Result<Received, &'static str> {
        release()?;
        let prop = json!({
            "version": duskweave::m1_https::VERSION_HTTPS_LOOP,
            "hypothesis": "Public operator_reviewed_dns selects endpoint_0.",
            "considered_alternative": "Defer.",
            "references": ["mission", "asset_0", "endpoint_0"],
            "expected_observation": "Single HTTPS HEAD outcome.",
            "falsifying_observation": "Refusal.",
            "uncertainty": "Synthetic failure control.",
            "rationale": "Select https-head-v1 for failure boundary check.",
            "next_intent": {
                "category": "validate",
                "references": ["asset_0", "endpoint_0"],
                "manifest_reference": "https-head-v1",
                "dependency_refresh": "none"
            }
        });
        let raw = serde_json::to_vec(&prop).unwrap();
        Ok(Received {
            admission: duskweave::m1_reasoning::proposal::admit(&raw, basis),
            usage: Usage {
                input_tokens: Some(10),
                output_tokens: Some(20),
                reasoning_tokens: Some(5),
                response_bytes: raw.len(),
                wall_time_ms: 5,
                requested_model: "deepseek-v4-pro",
                reported_model: Some("deepseek-v4-pro".into()),
            },
            accounting_confirmed: true,
        })
    }
}

fn seed_public_head_ready(admin: &mut Client) -> (RunRecord, PgRunStore) {
    super::public_head_tests::seed_public_head_ready(admin, &mut PublicD1HeadProvider)
}

fn event_phases(admin: &mut Client, attempt: Uuid) -> Vec<String> {
    admin
        .query("SELECT phase FROM execution.live_effect_events WHERE attempt=$1 ORDER BY occurred_at_ms, CASE phase WHEN 'reserved' THEN 0 WHEN 'may_start' THEN 1 WHEN 'result_recorded' THEN 2 WHEN 'stopped' THEN 3 ELSE 4 END", &[&attempt])
        .unwrap().into_iter().map(|r| r.get(0)).collect()
}

fn run_head_with_store(
    runs: &mut PgRunStore,
    rec: &RunRecord,
    phase: RunPhase,
    store: &mut dyn HttpsAttemptStore,
    boundary: &mut dyn HttpsBoundary,
) -> Res<()> {
    let (mut noop_d, mut ok_d, mut ok_hd) = (
        |_, _, _| Ok(()),
        |_: &RunRecord, _| Ok(()),
        |_: &mut PgRunStore, _: &RunRecord, _| Ok(()),
    );
    let mut head_cb = |rid, st| acquire_with_clock(store, boundary, rid, st, &mut || Ok(now_ms()));
    acquire_with(
        runs,
        rec,
        phase,
        &mut LiveOps {
            run_dns: &mut noop_d,
            run_head: &mut head_cb,
            deliver_dns: &mut ok_d,
            deliver_head: &mut ok_hd,
        },
    )
}

fn assert_ctrl_state(
    admin: &mut Client,
    attempt: Uuid,
    expected: (&str, bool, bool, Option<&str>),
    phases: &[&str],
) {
    let row = admin
        .query_one(
            "SELECT phase, disposal_confirmed, possibly_started, granted_phase FROM execution.live_effect_control WHERE attempt=$1",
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
    assert_eq!(event_phases(admin, attempt), phases);
}

fn assert_ready_failure_blocks_atomically(
    admin: &mut Client,
    rec: &RunRecord,
    runs: &mut PgRunStore,
    phase: RunPhase,
    step_idx: usize,
) {
    let mut store = PgHttpsAttemptStore::new(pg("DW_INFERENCE_BROKER_DATABASE_URL"));
    let mut boundary = StubHeadBoundary::new(Some("live_effect_refused"), true);
    run_head_with_store(runs, rec, phase, &mut store, &mut boundary)
        .expect("never-started READY failure with confirmed disposal must block cleanly");
    assert_eq!(
        (
            boundary.ready_calls,
            boundary.start_calls,
            boundary.stop_calls
        ),
        (1, 0, 1)
    );
    let st = runs.https_step(rec.request.run_id, step_idx).unwrap();
    let att = st
        .head_attempt_id
        .expect("reserved attempt identity retained");
    assert_eq!(st.head_outcome.as_deref(), Some("blocked"));
    assert_eq!(st.disposition.as_deref(), Some("live_effect_refused"));
    assert_ne!(st.status, "unknown");
    assert_ctrl_state(
        admin,
        att,
        ("closed", true, false, None),
        &["reserved", "closed"],
    );
    let _ = runs.stop(rec.request.run_id);
}

fn assert_may_start_rejected_blocks(
    admin: &mut Client,
    rec: &RunRecord,
    runs: &mut PgRunStore,
    phase: RunPhase,
    step_idx: usize,
) {
    let mut store = PgHttpsAttemptStore::new(pg("DW_INFERENCE_BROKER_DATABASE_URL"));
    let run_id = rec.request.run_id;
    let m = rec.request.context.mission.clone();
    let mut boundary = StubHeadBoundary::new(None, true).with_ready_hook(move |_| {
        let mut sw = PgStopWriter::scoped(pg("DW_STOP_WRITER_DATABASE_URL"));
        let wreq = WithdrawalRequest {
            engagement_id: m.engagement_id,
            campaign_id: m.campaign_id,
            operator_ref: m.operator_ref,
            expected_mission_revision: 1,
            reason: WithdrawalReason::OperatorRequested,
        };
        RestrictedWithdrawal::withdraw(&mut sw, &wreq, OperationId(Uuid::new_v4()), false).unwrap();
    });
    run_head_with_store(runs, rec, phase, &mut store, &mut boundary)
        .expect("pre-commit may_start refusal with confirmed disposal must block cleanly");
    assert_eq!(
        (
            boundary.ready_calls,
            boundary.start_calls,
            boundary.stop_calls
        ),
        (1, 0, 1)
    );
    let st = runs.https_step(run_id, step_idx).unwrap();
    let att = st.head_attempt_id.unwrap();
    assert_eq!(st.head_outcome.as_deref(), Some("blocked"));
    assert_eq!(
        st.disposition.as_deref(),
        Some("live_effect_release_refused")
    );
    assert_ctrl_state(
        admin,
        att,
        ("closed", true, false, None),
        &["reserved", "closed"],
    );
    let _ = runs.stop(run_id);
}

fn assert_committed_may_start_lost_ack_unknown(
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
            boundary.stop_calls
        ),
        (1, 0, 1)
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

fn assert_disposal_and_close_uncertainty(admin: &mut Client) {
    // 1. Unconfirmed disposal (stop() -> false) refuses blocked transition and records UNKNOWN.
    let (rec1, mut r1) = seed_public_head_ready(admin);
    let mut store1 = PgHttpsAttemptStore::new(pg("DW_INFERENCE_BROKER_DATABASE_URL"));
    let mut b1 = StubHeadBoundary::new(Some("live_effect_refused"), false);
    let err1 = run_head_with_store(
        &mut r1,
        &rec1,
        RunPhase::AcquisitionOne,
        &mut store1,
        &mut b1,
    )
    .expect_err("unconfirmed disposal must refuse blocked transition");
    assert_eq!(err1, Fail::State("live_effect_refused"));
    let st1 = r1.https_step(rec1.request.run_id, 1).unwrap();
    assert_eq!(
        (st1.status.as_str(), st1.head_outcome.as_deref()),
        ("unknown", Some("unknown"))
    );
    let c1 = admin
        .query_one(
            "SELECT phase, disposal_confirmed FROM execution.live_effect_control WHERE attempt=$1",
            &[&st1.head_attempt_id.unwrap()],
        )
        .unwrap();
    assert_eq!(
        (c1.get::<_, String>(0).as_str(), c1.get::<_, bool>(1)),
        ("stopped", false)
    );
    let _ = r1.stop(rec1.request.run_id);

    // 2. close_disposed SQL failure keeps STOP-before-SQL and conservative unresolved UNKNOWN.
    let (rec2, mut r2) = seed_public_head_ready(admin);
    let mut store2 = FaultStore {
        inner: PgHttpsAttemptStore::new(pg("DW_INFERENCE_BROKER_DATABASE_URL")),
        fault: StoreFault::CloseDisposedFail,
    };
    let mut b2 = StubHeadBoundary::new(Some("live_effect_refused"), true);
    let err2 = run_head_with_store(
        &mut r2,
        &rec2,
        RunPhase::AcquisitionOne,
        &mut store2,
        &mut b2,
    )
    .expect_err("close failure must stay unresolved");
    assert_eq!(err2, Fail::Unresolved("live_effect_stop_pending"));
    assert_eq!(b2.stop_calls, 1, "STOP must precede failed SQL bookkeeping");
    let st2 = r2.https_step(rec2.request.run_id, 1).unwrap();
    assert_eq!(
        (st2.status.as_str(), st2.disposition.as_deref()),
        ("unknown", Some("live_effect_stop_pending"))
    );
    let _ = r2.stop(rec2.request.run_id);
}

#[test]
fn failure_refusal_predicates_and_public_controller_match_contract() {
    assert!(is_head_blockable_refusal("live_effect_refused"));
    assert!(is_head_blockable_refusal("live_effect_release_refused"));
    assert!(!is_head_blockable_refusal("https_ipc_failure"));
    assert!(!is_head_blockable_refusal("live_effect_deadline"));
    assert_eq!(
        production_head_controller(LiveLoopMode::Public)(Uuid::nil(), 1),
        Err(Fail::State("live_effect_refused"))
    );
    let _ = seed_run;
}

pub(super) fn run_pg_failure_cases(admin: &mut Client) {
    // Shared LAB & Public: READY failure with confirmed disposal -> blocked.
    let (lab_r1, mut lab_s1) = prepare_step2(120, "none");
    assert_ready_failure_blocks_atomically(
        admin,
        &lab_r1,
        &mut lab_s1,
        RunPhase::AcquisitionTwo,
        2,
    );
    let (pub_r1, mut pub_s1) = seed_public_head_ready(admin);
    assert_ready_failure_blocks_atomically(
        admin,
        &pub_r1,
        &mut pub_s1,
        RunPhase::AcquisitionOne,
        1,
    );

    // Pre-commit may_start rejection with confirmed disposal -> blocked.
    let (pub_r2, mut pub_s2) = seed_public_head_ready(admin);
    assert_may_start_rejected_blocks(admin, &pub_r2, &mut pub_s2, RunPhase::AcquisitionOne, 1);

    // Shared LAB & Public: committed may_start then lost ack -> UNKNOWN (never blocked).
    let (lab_r3, mut lab_s3) = prepare_step2(120, "none");
    assert_committed_may_start_lost_ack_unknown(
        admin,
        &lab_r3,
        &mut lab_s3,
        RunPhase::AcquisitionTwo,
        2,
    );
    let (pub_r3, mut pub_s3) = seed_public_head_ready(admin);
    assert_committed_may_start_lost_ack_unknown(
        admin,
        &pub_r3,
        &mut pub_s3,
        RunPhase::AcquisitionOne,
        1,
    );

    // Unconfirmed disposal and close_disposed SQL failure -> conservative UNKNOWN.
    assert_disposal_and_close_uncertainty(admin);
}
