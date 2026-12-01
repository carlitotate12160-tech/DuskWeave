//! Explicit synthetic HTTPS boundary port implementing `HttpsBoundary` in memory.
#![allow(dead_code)]

use crate::https_support;
use crate::native;
use crate::pub_fixture::{broker, db_now_ms};
use crate::public_head_fixture::{drive_d1_select_head, setup_public_run};
use duskweave::m1_effect_control::https::{HttpsBoundary, HttpsEvent, acquire_with_clock};
use duskweave::m1_https::codec::encode_frame;
use duskweave::m1_https::ipc::{
    HTTPS_IPC_MAX_CONTROL, HTTPS_IPC_MAX_FRAME, HttpsAck, HttpsIpcRequest, HttpsOutcome,
    HttpsPhase, HttpsPhaseReady, HttpsPhaseStart, HttpsSafeResult,
};
use duskweave::m1_https::result::PUBLIC_SCOPE_LIMITATION;
use duskweave::m1_https::{
    INTENT_HTTPS_HEAD_V1, RedirectDisposition, VERSION_HTTPS_IPC, VERSION_HTTPS_LOOP,
};
use duskweave::m1_reasoning::postgres_terrain::TerrainBasis;
use duskweave::m1_reasoning::proposal::{ProposalBasis, RecordingPremises};
use duskweave::mission::OperationId;
use duskweave::postgres_m1_effect::https_loop::PgHttpsAttemptStore;
use duskweave::postgres_m1_run::PgRunStore;
use duskweave::postgres_m1_terrain::PgTerrainStore;
use duskweave::postgres_m1_terrain::https::PgHttpsTerrainStore;
use duskweave::postgres_mission::PgMissionStore;
use duskweave::postgres_terrain_history::record_https_terrain_history;
use duskweave::trajectory::HistoryStatus;
use duskweave::{Fail, Res, m1_run::RunPhase};
use postgres::Client;
use serde_json::Value;
use uuid::Uuid;

pub(crate) struct PublicHeadLoopBasis(pub TerrainBasis);

impl ProposalBasis for PublicHeadLoopBasis {
    fn reference_eligible(&self, r: &str) -> bool {
        self.0.reference_eligible(r)
    }
    fn manifest_eligible(&self, r: &str) -> bool {
        r == "dns_udp" || r == INTENT_HTTPS_HEAD_V1
    }
    fn safe_explanation(&self, s: &str) -> bool {
        self.0.safe_explanation(s)
    }
    fn current_authority_and_premises(&mut self) -> Result<(), &'static str> {
        self.0.current_authority_and_premises()
    }
    fn before_provider_release(&mut self) -> Result<(), &'static str> {
        self.0.before_provider_release()
    }
    fn current_authority_for_references(&mut self, r: &[String]) -> Result<(), &'static str> {
        self.0.current_authority_for_references(r)
    }
    fn recording_premises(&mut self) -> Result<RecordingPremises, &'static str> {
        self.0.recording_integrity()
    }
    fn expected_proposal_version(&self) -> &'static str {
        VERSION_HTTPS_LOOP
    }
}

#[derive(Clone, Debug)]
pub(crate) enum FaultStage {
    None,
    BeforeStartReadyConnect,
    AfterMayStartPollErr(&'static str),
}

#[derive(Clone, Debug)]
pub(crate) struct PublicHeadProtocol {
    outcome: HttpsOutcome,
    status_code: u16,
    scope_limitation: String,
    fault: FaultStage,
    obs_ms_override: Option<i64>,
    req: Option<HttpsIpcRequest>,
    step: u8,
    pub ready_calls: usize,
    pub start_calls: usize,
    pub poll_calls: usize,
    pub ack_calls: usize,
    pub stop_calls: usize,
    pub max_req_frame_bytes: usize,
    pub max_ctrl_frame_bytes: usize,
    pub last_res_frame_bytes: usize,
}

fn outcome_limitation(outcome: HttpsOutcome) -> &'static str {
    match outcome {
        HttpsOutcome::HeadResponse => "head_response_does_not_prove_access_or_objective_completion",
        HttpsOutcome::ConnectionFailed => "single_endpoint_connection_failed_not_whole_host",
        HttpsOutcome::TlsFailed => "single_endpoint_tls_failed_not_whole_host",
        HttpsOutcome::TimedOut => "single_endpoint_timeout_not_whole_host",
        HttpsOutcome::ExecutionRefused => "single_endpoint_execution_refused_not_whole_host",
    }
}

impl PublicHeadProtocol {
    pub(crate) fn new(outcome: HttpsOutcome, status_code: u16) -> Self {
        Self {
            outcome,
            status_code,
            scope_limitation: PUBLIC_SCOPE_LIMITATION.into(),
            fault: FaultStage::None,
            obs_ms_override: None,
            req: None,
            step: 0,
            ready_calls: 0,
            start_calls: 0,
            poll_calls: 0,
            ack_calls: 0,
            stop_calls: 0,
            max_req_frame_bytes: 0,
            max_ctrl_frame_bytes: 0,
            last_res_frame_bytes: 0,
        }
    }

    pub(crate) fn with_fault(mut self, fault: FaultStage) -> Self {
        self.fault = fault;
        self
    }

    pub(crate) fn build_safe_result(
        q: &HttpsIpcRequest,
        outcome: HttpsOutcome,
        status_code: u16,
        scope_limitation: &str,
        obs_ms: i64,
    ) -> HttpsSafeResult {
        let is_head = outcome == HttpsOutcome::HeadResponse;
        let is_redirect = is_head && (300..=399).contains(&status_code);
        let redirect = if is_redirect {
            RedirectDisposition::RefusedRedirect
        } else {
            RedirectDisposition::None
        };
        let (net_bytes, hdr_bytes, code) = if is_head {
            (256, 128, status_code)
        } else {
            (0, 0, 0)
        };
        HttpsSafeResult {
            schema: VERSION_HTTPS_IPC.into(),
            kind: "RESULT".into(),
            attempt: q.attempt,
            session_generation: q.session_generation,
            sequence: 7,
            outcome,
            observed_at_ms: obs_ms,
            network_bytes: net_bytes,
            header_bytes: hdr_bytes,
            status_code: code,
            tls_category: "none".into(),
            redirect,
            limitations: vec![scope_limitation.into(), outcome_limitation(outcome).into()],
        }
    }

    fn emit_ready(&mut self, q: &HttpsIpcRequest, phase: HttpsPhase) -> Res<Option<HttpsEvent>> {
        let framed = encode_frame(&HttpsPhaseReady::new(q, phase), HTTPS_IPC_MAX_CONTROL)?;
        self.max_ctrl_frame_bytes = self.max_ctrl_frame_bytes.max(framed.len());
        Ok(Some(HttpsEvent::Ready(phase)))
    }

    fn next_step_event(&mut self, q: &HttpsIpcRequest) -> Res<Option<HttpsEvent>> {
        self.step += 1;
        match (self.step, self.outcome) {
            (1, HttpsOutcome::ConnectionFailed) => Ok(Some(self.make_result(q, 0))),
            (1, _) => self.emit_ready(q, HttpsPhase::Tls),
            (2, HttpsOutcome::HeadResponse) => self.emit_ready(q, HttpsPhase::Head),
            (3, HttpsOutcome::HeadResponse) => Ok(Some(self.make_result(q, self.status_code))),
            (2, _) => Ok(Some(self.make_result(q, 0))),
            _ => Ok(None),
        }
    }

    fn make_result(&mut self, q: &HttpsIpcRequest, code: u16) -> HttpsEvent {
        let obs = self
            .obs_ms_override
            .unwrap_or_else(|| q.deadline_at_ms - i64::from(q.max_duration_ms));
        let safe = Self::build_safe_result(q, self.outcome, code, &self.scope_limitation, obs);
        self.last_res_frame_bytes = encode_frame(&safe, HTTPS_IPC_MAX_FRAME)
            .expect("valid framed HttpsSafeResult")
            .len();
        HttpsEvent::Result(safe)
    }
}

impl HttpsBoundary for PublicHeadProtocol {
    fn ready_connect(&mut self, q: &HttpsIpcRequest) -> Res<()> {
        self.ready_calls += 1;
        if matches!(self.fault, FaultStage::BeforeStartReadyConnect) {
            return Err(Fail::State("live_effect_refused"));
        }
        let req_bytes = encode_frame(q, HTTPS_IPC_MAX_FRAME)?.len();
        let ready_bytes = encode_frame(
            &HttpsPhaseReady::new(q, HttpsPhase::Connect),
            HTTPS_IPC_MAX_CONTROL,
        )?
        .len();
        self.max_req_frame_bytes = self.max_req_frame_bytes.max(req_bytes);
        self.max_ctrl_frame_bytes = self.max_ctrl_frame_bytes.max(ready_bytes);
        self.req = Some(q.clone());
        Ok(())
    }

    fn start_phase(
        &mut self,
        q: &HttpsIpcRequest,
        phase: HttpsPhase,
        deadline_at_ms: i64,
    ) -> Res<()> {
        self.start_calls += 1;
        let ctrl_bytes = encode_frame(
            &HttpsPhaseStart::new(q, phase, deadline_at_ms),
            HTTPS_IPC_MAX_CONTROL,
        )?
        .len();
        self.max_ctrl_frame_bytes = self.max_ctrl_frame_bytes.max(ctrl_bytes);
        self.req = Some(q.clone());
        Ok(())
    }

    fn poll(&mut self) -> Res<Option<HttpsEvent>> {
        self.poll_calls += 1;
        if let FaultStage::AfterMayStartPollErr(tag) = self.fault {
            return Err(Fail::State(tag));
        }
        let q = self.req.clone().expect("start_phase must precede poll");
        self.next_step_event(&q)
    }

    fn renew(&mut self, _q: &HttpsIpcRequest, _deadline_at_ms: i64) -> Res<()> {
        Ok(())
    }

    fn acknowledge(&mut self, q: &HttpsIpcRequest) -> Res<bool> {
        self.ack_calls += 1;
        let ack_bytes = encode_frame(&HttpsAck::new(q), HTTPS_IPC_MAX_CONTROL)?.len();
        self.max_ctrl_frame_bytes = self.max_ctrl_frame_bytes.max(ack_bytes);
        Ok(true)
    }

    fn stop(&mut self) -> Res<bool> {
        self.stop_calls += 1;
        Ok(true)
    }
}

pub(crate) fn deliver_head_and_complete_acq1(
    runs: &mut PgRunStore,
    run_id: Uuid,
    commit_history: bool,
) -> Uuid {
    let step1 = runs.https_step(run_id, 1).unwrap();
    let res = runs
        .read_committed_https_result(run_id, 1)
        .unwrap()
        .expect("committed HEAD result");
    let op = OperationId(step1.head_terrain_operation_id.unwrap());
    let mut ms = PgMissionStore::new(native::client("DW_TEST_DATABASE_URL"));
    let mut ts = PgTerrainStore::new(native::client("DW_TERRAIN_DATABASE_URL"));
    let ev = PgHttpsTerrainStore::new(&mut ts)
        .record_https(&mut ms, &res, op)
        .unwrap();
    if commit_history {
        let mut tj = native::client("DW_TRAJECTORY_DATABASE_URL");
        assert_eq!(
            record_https_terrain_history(&mut tj, &ev).unwrap(),
            HistoryStatus::Completed
        );
        runs.complete_phase(run_id, RunPhase::AcquisitionOne)
            .unwrap();
    }
    ev.event_id.0
}

fn host_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

pub(crate) fn run_public_head_step(
    a: &mut Client,
    run_id: Uuid,
    outcome: HttpsOutcome,
    status_code: u16,
) -> PublicHeadProtocol {
    let mut store = PgHttpsAttemptStore::new(broker());
    let mut proto = PublicHeadProtocol::new(outcome, status_code);
    let offset = db_now_ms(a) - host_now_ms();
    let mut clk = || Ok(host_now_ms() + offset + 10);
    acquire_with_clock(&mut store, &mut proto, run_id, 1, &mut clk).expect("public head acquire");
    proto
}

pub(crate) fn assert_unknown_and_recovery(a: &mut Client) {
    let (camp, mut runs) = setup_public_run(a, 120);
    let _ = drive_d1_select_head(a, &camp, &mut runs);
    let mut store = PgHttpsAttemptStore::new(broker());
    let mut proto = PublicHeadProtocol::new(HttpsOutcome::HeadResponse, 200)
        .with_fault(FaultStage::AfterMayStartPollErr("https_ipc_failure"));
    let offset = db_now_ms(a) - host_now_ms();
    let mut clk = || Ok(host_now_ms() + offset + 10);
    let err = acquire_with_clock(&mut store, &mut proto, camp.run_id, 1, &mut clk).unwrap_err();
    assert_eq!(err, Fail::State("https_ipc_failure"));
    assert_eq!(proto.stop_calls, 1);
    runs.mark_https_effect_unknown(camp.run_id, 1, "head", "https_ipc_failure")
        .unwrap();
    // Unresolved possibly_started attempt without result_recorded keeps fence engaged against generic capacity release;
    // run_unknown is the authorized terminal transition.
    assert!(
        runs.release_protected_capacity(camp.run_id, 1, "unknown")
            .is_err()
    );
    runs.unknown(camp.run_id, RunPhase::AcquisitionOne).unwrap();
    let held: Value = a
        .query_one(
            "SELECT execution.https_loop_protected_held($1,$2)",
            &[&camp.e, &camp.c],
        )
        .unwrap()
        .get(0);
    // Unresolved unknown step retains its protected capacity hold until terminal release.
    assert_eq!(held["calls"], 2);
    let run_s = camp.run_id.to_string();
    let (ok_i, insp) = https_support::cli(&["m1-run-inspect", "--run", &run_s]);
    let (ok_r1, rec1) = https_support::cli(&["m1-run-recover", "--run", &run_s]);
    let (ok_r2, rec2) = https_support::cli(&["m1-run-recover", "--run", &run_s]);
    assert!(ok_i && ok_r1 && ok_r2);
    assert_eq!((&rec1, &rec2), (&insp, &insp));
    assert_eq!(insp["status"], "unknown");
}
