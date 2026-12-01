//! Explicit synthetic HTTPS boundary port implementing `HttpsBoundary` in memory.
#![allow(dead_code)]

use crate::https_support;
use crate::native;
use crate::pub_fixture::{assert_db_raise, broker, db_now_ms};
use crate::public_head_fixture::{
    PublicCampaign, attempt_event_phases, drive_d1_select_head, setup_public_run,
};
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

#[derive(Debug, PartialEq)]
struct UnknownDurableWitness {
    step_attempt: Option<Uuid>,
    step_status: String,
    step_outcome: Option<String>,
    step_result: Option<Uuid>,
    session_count: i64,
    session_id: Uuid,
    session_gen: i64,
    ctrl_phase: String,
    possibly_started: bool,
    granted_phase: Option<String>,
    disposal_confirmed: bool,
    event_phases: Vec<String>,
    result_count: i64,
    fence_gen: i64,
    fence_epoch: i64,
    charged: Value,
    held_calls: i64,
    callbacks: (usize, usize, usize, usize, usize),
}

fn unknown_durable_witness(
    a: &mut Client,
    runs: &mut PgRunStore,
    camp: &PublicCampaign,
    proto: &PublicHeadProtocol,
) -> UnknownDurableWitness {
    let step = runs.https_step(camp.run_id, 1).unwrap();
    let row = a
        .query_one(
            "SELECT s.sc, s.attempt, s.generation, c.phase, c.possibly_started, c.granted_phase, \
                    c.disposal_confirmed, (SELECT count(*) FROM execution.live_https_results WHERE run_id=$1), \
                    f.generation, f.epoch, execution.inference_capacity_snapshot($2,$3)->'charged', \
                    (execution.https_loop_protected_held($2,$3)->>'calls')::bigint \
             FROM (SELECT count(*) OVER() sc, attempt, generation FROM execution.live_effect_sessions WHERE run_id=$1) s \
             JOIN execution.live_effect_control c ON c.attempt=s.attempt \
             JOIN execution.session_fences f ON f.engagement_id=$2 AND f.campaign_id=$3",
            &[&camp.run_id, &camp.e, &camp.c],
        )
        .unwrap();
    let att: Uuid = row.get(1);
    let event_phases = attempt_event_phases(a, att);
    UnknownDurableWitness {
        step_attempt: step.head_attempt_id,
        step_status: step.status,
        step_outcome: step.head_outcome,
        step_result: step.head_result_id,
        session_count: row.get(0),
        session_id: att,
        session_gen: row.get(2),
        ctrl_phase: row.get(3),
        possibly_started: row.get(4),
        granted_phase: row.get(5),
        disposal_confirmed: row.get(6),
        event_phases,
        result_count: row.get(7),
        fence_gen: row.get(8),
        fence_epoch: row.get(9),
        charged: row.get(10),
        held_calls: row.get(11),
        callbacks: (
            proto.ready_calls,
            proto.start_calls,
            proto.poll_calls,
            proto.ack_calls,
            proto.stop_calls,
        ),
    }
}

pub(crate) fn assert_unknown_and_recovery(a: &mut Client) {
    let (mut camp, mut runs) = setup_public_run(a, 120);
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
    camp.finish_lease();
    runs.unknown(camp.run_id, RunPhase::AcquisitionOne).unwrap();
    let before_rec = unknown_durable_witness(a, &mut runs, &camp, &proto);
    assert_eq!(before_rec.step_attempt, Some(before_rec.session_id));
    assert_eq!(before_rec.session_count, 1);
    assert!(before_rec.possibly_started && before_rec.disposal_confirmed);
    assert_eq!(before_rec.ctrl_phase, "closed");
    assert_eq!(before_rec.granted_phase.as_deref(), Some("connect"));
    assert_eq!(before_rec.event_phases, ["reserved", "may_start", "closed"]);
    assert_eq!(before_rec.result_count, 0);
    assert_eq!(before_rec.held_calls, 2);

    let run_s = camp.run_id.to_string();
    let (ok_i, insp) = https_support::cli(&["m1-run-inspect", "--run", &run_s]);
    assert!(ok_i && insp["status"] == "unknown");
    assert_eq!(
        unknown_durable_witness(a, &mut runs, &camp, &proto),
        before_rec
    );
    for _ in 0..2 {
        let (ok_r, rec) = https_support::cli(&["m1-run-recover", "--run", &run_s]);
        assert!(ok_r && rec == insp);
        assert_eq!(
            unknown_durable_witness(a, &mut runs, &camp, &proto),
            before_rec
        );
    }
}

pub(crate) fn assert_guarded_block_sql(a: &mut Client) {
    let assert_block_err = |b: &mut Client, r: Uuid, msg: &str| {
        let e = b
            .execute(
                "SELECT execution.block_https_loop_head($1,1,'live_effect_refused')",
                &[&r],
            )
            .unwrap_err();
        assert_db_raise(e, "run_terminal_unknown", msg);
    };
    let stop_sql = |b: &mut Client, att: Uuid, g: i64, ok: bool| {
        b.execute(
            "SELECT execution.live_attempt_stop($1,$2,$3)",
            &[&att, &g, &ok],
        )
        .unwrap();
    };
    let reserve_case = |adm: &mut Client, brk: &mut Client| {
        let (camp, mut runs) = setup_public_run(adm, 120);
        let _ = drive_d1_select_head(adm, &camp, &mut runs);
        let rec: Value = brk
            .query_one(
                "SELECT execution.live_https_loop_head_reserve($1,1)",
                &[&camp.run_id],
            )
            .unwrap()
            .get(0);
        let ipc: HttpsIpcRequest = serde_json::from_value(rec["request"].clone()).unwrap();
        let g = ipc.session_generation as i64;
        (camp, runs, ipc.attempt, g)
    };
    let mut brk = broker();
    // Never-started closed+disposed succeeds; reserved and unconfirmed stop reject.
    let (mut camp1, mut runs1, att1, g1) = reserve_case(a, &mut brk);
    assert_block_err(&mut brk, camp1.run_id, "cannot block reserved");
    stop_sql(&mut brk, att1, g1, false);
    assert_block_err(&mut brk, camp1.run_id, "cannot block unconfirmed");
    stop_sql(&mut brk, att1, g1, true);
    brk.execute(
        "SELECT execution.block_https_loop_head($1,1,'live_effect_refused')",
        &[&camp1.run_id],
    )
    .unwrap();
    let st1 = runs1.https_step(camp1.run_id, 1).unwrap();
    assert_eq!(
        (
            st1.head_attempt_id,
            st1.head_outcome.as_deref(),
            st1.disposition.as_deref()
        ),
        (Some(att1), Some("blocked"), Some("live_effect_refused"))
    );
    camp1.finish_lease();
    let _ = runs1.stop(camp1.run_id);

    // Possibly-started attempt cannot be blocked by direct SQL even after close_disposed.
    let (mut camp2, mut runs2, att2, g2) = reserve_case(a, &mut brk);
    let _: i64 = brk
        .query_one(
            "SELECT execution.live_attempt_may_start($1,$2)",
            &[&att2, &g2],
        )
        .unwrap()
        .get(0);
    stop_sql(&mut brk, att2, g2, true);
    assert_block_err(&mut brk, camp2.run_id, "cannot block possibly_started");
    let st2 = runs2.https_step(camp2.run_id, 1).unwrap();
    let started: bool = a
        .query_one(
            "SELECT possibly_started FROM execution.live_effect_control WHERE attempt=$1",
            &[&att2],
        )
        .unwrap()
        .get(0);
    assert!(st2.head_outcome.is_none() && started);
    camp2.finish_lease();
    let _ = runs2.stop(camp2.run_id);
}
