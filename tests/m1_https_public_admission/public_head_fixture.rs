//! Cohesive synthetic public HEAD campaign/DNS intake, decision publication, and feedback helpers.
#![allow(dead_code)]

use crate::native;
use crate::pub_fixture::{
    PUBLIC_RECIPIENT, PUBLIC_RESOLVER, bind_public_d1_input, broker, db_now_ms,
    ensure_0039_then_0040, expected_fn_sha256, public_registration_json, public_run_request_json,
    register_campaign, sample_release, seed_public_qual,
};
use crate::public_head_protocol::PublicHeadLoopBasis;
use duskweave::m1_autonomous_context::{AutonomousContext, RunContextBinding};
use duskweave::m1_context::https_loop::{self, PreparedHttpsLoop};
use duskweave::m1_https::VERSION_HTTPS_LOOP;
use duskweave::m1_inference_profile::{
    HTTPS_PUBLIC_RUN_PROFILE, PRO_V2_PROFILE, PRO_V2_TIMING_PROFILE,
};
use duskweave::m1_reasoning::inference::{
    self, InferenceInput, Provider, Receipt, Received, Scope, Usage,
};
use duskweave::m1_reasoning::inference_intent;
use duskweave::m1_reasoning::postgres::{Basis, PgBroker, PgDecisionStore};
use duskweave::m1_reasoning::postgres_terrain::TerrainBasis;
use duskweave::m1_reasoning::proposal::{self, ProposalBasis};
use duskweave::m1_reasoning::request::BoundCall;
use duskweave::m1_run::{RunPhase, RunRecord, RunRequest};
use duskweave::m1_terrain_input::parse_terrain_dns_request;
use duskweave::mission::{CampaignId, EngagementId, OperationId};
use duskweave::postgres_inference_budget::PgInferenceReservationStore;
use duskweave::postgres_m1_run::PgRunStore;
use duskweave::postgres_m1_run::https_loop::StepAction;
use duskweave::postgres_m1_terrain::PgTerrainStore;
use duskweave::postgres_mission::{PgAllocator, PgContextReader, PgMissionStore};
use duskweave::postgres_terrain_history::record_terrain_history;
use duskweave::postgres_trajectory::PgTrajectory;
use duskweave::registration::OperationAllocator;
use duskweave::trajectory::HistoryStatus;
use postgres::Client;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(crate) const SQL_0041: &str =
    include_str!("../../migrations/0041_https_public_head_lineage.sql");
pub(crate) const PUBLIC_TARGET_IPV4: &str = "93.184.216.34";

pub(crate) const FOUR_FUNCTIONS_0041: &[(&str, bool, &str, bool)] = &[
    ("terrain.current_dns_context_view", true, "v", true),
    ("execution.private_live_attempt_bound", true, "s", false),
    (
        "execution.private_live_https_result_shape",
        false,
        "i",
        false,
    ),
    ("execution.live_https_loop_head_reserve", true, "v", true),
];

pub(crate) fn is_at_0041(a: &mut Client) -> bool {
    let sha: String =
        crate::pub_fixture::catalog_row(a, "execution.live_https_loop_head_reserve").get(6);
    sha == expected_fn_sha256(SQL_0041, "execution.live_https_loop_head_reserve")
}

pub(crate) fn ensure_0041(a: &mut Client) {
    ensure_0039_then_0040(a);
    if !is_at_0041(a) {
        a.batch_execute(SQL_0041).expect("apply exact 0041 overlay");
        assert!(is_at_0041(a));
    }
}

pub(crate) fn admit_operator_reviewed_dns(
    reg: &Value,
    ipv4: &str,
    ttl_seconds: i64,
    perceived_at: i64,
    expected_rev: u32,
    commit_history: bool,
) -> (OperationId, Value) {
    let e = Uuid::parse_str(reg["engagement_id"].as_str().unwrap()).unwrap();
    let c = Uuid::parse_str(reg["campaign_id"].as_str().unwrap()).unwrap();
    let op_ref = Uuid::parse_str(reg["operator_ref"].as_str().unwrap()).unwrap();
    let goal_ref = Uuid::parse_str(reg["goal_ref"].as_str().unwrap()).unwrap();
    let asset = Uuid::parse_str(reg["included_assets"][0].as_str().unwrap()).unwrap();
    let vantage = Uuid::parse_str(reg["m1_permission"]["vantage_ref"].as_str().unwrap()).unwrap();
    let resolver = reg["m1_permission"]["resolver_ipv4"].as_str().unwrap();
    let subject = reg["m1_permission"]["contact_rules"][0]["rule"]["exact"]
        .as_str()
        .unwrap();

    let dns_json = json!({
        "version": "m1_terrain_dns_observation_v1",
        "engagement_id": e,
        "campaign_id": c,
        "operator_ref": op_ref,
        "expected_mission_revision": 1,
        "goal_ref": goal_ref,
        "exercise_mode": "blind",
        "correlation_id": Uuid::new_v4(),
        "source_kind": "operator_reviewed_dns",
        "vantage_ref": vantage,
        "resolver_ipv4": resolver,
        "subject_name": subject,
        "asset_ref": asset,
        "expected_claim_revision": expected_rev,
        "perceived_at": perceived_at,
        "uncertainty_seconds": 1,
        "transport": "udp",
        "qtype": "A",
        "qclass": "IN",
        "rcode": "noerror",
        "truncated": false,
        "completeness": "complete",
        "limitations": ["single_vantage_only"],
        "answers": [{"ipv4": ipv4, "ttl_seconds": ttl_seconds}]
    });
    let parsed = parse_terrain_dns_request(&serde_json::to_vec(&dns_json).unwrap()).unwrap();
    let mut alloc = PgAllocator::new(native::client("DW_TEST_DATABASE_URL"));
    let op = OperationId(OperationAllocator::allocate(&mut alloc).unwrap());
    let mut ms = PgMissionStore::new(native::client("DW_TEST_DATABASE_URL"));
    let mut ts = PgTerrainStore::new(native::client("DW_TERRAIN_DATABASE_URL"));
    let (ev, _, _, _) = ts
        .record_dns(&mut ms, &parsed, op)
        .expect("record operator_reviewed_dns")
        .expect("admitted operator_reviewed_dns");
    if commit_history {
        let mut tj = native::client("DW_TRAJECTORY_DATABASE_URL");
        assert_eq!(
            record_terrain_history(&mut tj, &ev).unwrap(),
            HistoryStatus::Completed
        );
    }
    (op, dns_json)
}

pub(crate) struct PublicCampaign {
    pub e: Uuid,
    pub c: Uuid,
    pub run_id: Uuid,
    pub qref: Uuid,
    pub rel: String,
    pub now_ms: i64,
    pub reg: Value,
    pub req: RunRequest,
    pub rec: RunRecord,
}

pub(crate) fn setup_public_run(a: &mut Client, ttl_seconds: i64) -> (PublicCampaign, PgRunStore) {
    let (e, c, run_id, qref) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let rel = sample_release();
    seed_public_qual(a, qref, &rel);
    let now_ms = db_now_ms(a);
    let reg = public_registration_json(e, c, qref, &rel, now_ms / 1000);
    register_campaign(&reg).unwrap();
    let _ = admit_operator_reviewed_dns(
        &reg,
        PUBLIC_TARGET_IPV4,
        ttl_seconds,
        (now_ms / 1000) - 5,
        0,
        true,
    );
    let req_v = public_run_request_json(&reg, run_id, qref, &rel, now_ms + 600_000);
    let req = RunRequest::parse(&serde_json::to_vec(&req_v).unwrap()).unwrap();
    let mut runs = PgRunStore::new(broker());
    assert!(runs.start(&req, &rel).unwrap());
    let rec = runs.inspect(run_id).unwrap();
    (
        PublicCampaign {
            e,
            c,
            run_id,
            qref,
            rel,
            now_ms,
            reg,
            req,
            rec,
        },
        runs,
    )
}

pub(crate) fn bind_public_step_input(
    runs: &mut PgRunStore,
    req: &RunRequest,
    decision_id: Uuid,
    predecessor: Option<Value>,
) -> (PreparedHttpsLoop, String) {
    if predecessor.is_none() {
        return bind_public_d1_input(runs, req, decision_id);
    }
    let e = req.context.mission.engagement_id.0;
    let c = req.context.mission.campaign_id.0;
    let lb = req.live_binding.as_ref().expect("public live_binding");
    let auto = AutonomousContext {
        binding: RunContextBinding {
            engagement_id: EngagementId(e),
            campaign_id: CampaignId(c),
            run_profile: HTTPS_PUBLIC_RUN_PROFILE.into(),
            execution_mode: "live".into(),
            inference_profile: Some(PRO_V2_PROFILE.into()),
            release_sha256: lb.release_sha256.clone(),
            qualification_ref: lb.qualification_ref,
        },
        predecessor,
    };
    let mut reader = PgContextReader::new(broker());
    let prep = https_loop::prepare(
        &mut reader,
        &req.context,
        OperationId(decision_id),
        req.run_id,
        &auto,
    )
    .expect("public D2 https_loop::prepare");
    let input_hash = crate::pub_fixture::sha256_hex(&serde_json::to_vec(&req.context).unwrap());
    runs.bind_https_input(
        e,
        c,
        decision_id,
        req.run_id,
        &input_hash,
        &prep.endpoint_map,
        prep.prepared.utf8().as_bytes(),
    )
    .unwrap();
    assert_eq!(
        runs.convert_protected_capacity(e, c, decision_id).unwrap(),
        "converted"
    );
    (prep, input_hash)
}

pub(crate) struct PublicProposalProvider {
    pub proposal: Value,
    pub calls: usize,
    pub gen_cfg_bytes: usize,
    pub gen_digest: String,
    pub call_id: Option<Uuid>,
}

impl PublicProposalProvider {
    pub(crate) fn d1_head() -> Self {
        Self {
            proposal: json!({
                "version": VERSION_HTTPS_LOOP,
                "hypothesis": "Operator-reviewed DNS identifies endpoint_0 on public host.",
                "considered_alternative": "Defer without attempting HEAD verification.",
                "references": ["mission", "asset_0", "endpoint_0"],
                "expected_observation": "Single HTTPS HEAD outcome on endpoint_0.",
                "falsifying_observation": "Refused boundary or connection failure.",
                "uncertainty": "Single endpoint check; DNS premise came from operator_reviewed_dns.",
                "rationale": "Select endpoint_0 for bounded HEAD under public admission.",
                "next_intent": {
                    "category": "validate",
                    "references": ["asset_0", "endpoint_0"],
                    "manifest_reference": "https-head-v1",
                    "dependency_refresh": "none"
                }
            }),
            calls: 0,
            gen_cfg_bytes: 0,
            gen_digest: String::new(),
            call_id: None,
        }
    }

    pub(crate) fn d2_defer() -> Self {
        Self {
            proposal: json!({
                "version": VERSION_HTTPS_LOOP,
                "hypothesis": "D1 HEAD result recorded and reflected in campaign feedback.",
                "considered_alternative": "Attempt extra unbudgeted validation.",
                "references": ["previous_decision", "asset_0", "endpoint_0", "https_0"],
                "expected_observation": "Run concludes after consuming HEAD predecessor feedback.",
                "falsifying_observation": "Missing predecessor feedback or HTTPS observation.",
                "uncertainty": "Single endpoint only; whole host and objective remain unproven.",
                "rationale": "Defer after consuming explicit HTTPS HEAD feedback.",
                "next_intent": {
                    "category": "defer",
                    "references": ["previous_decision", "asset_0", "endpoint_0", "https_0"],
                    "manifest_reference": Value::Null,
                    "dependency_refresh": "none"
                }
            }),
            calls: 0,
            gen_cfg_bytes: 0,
            gen_digest: String::new(),
            call_id: None,
        }
    }
}

impl Provider for PublicProposalProvider {
    fn prepare(&mut self, call: &BoundCall, _deadline: Instant) -> Result<(), &'static str> {
        let intent = inference_intent::verify(call)?;
        assert_eq!(intent["run_profile"], HTTPS_PUBLIC_RUN_PROFILE);
        assert_eq!(intent["profile"], PRO_V2_PROFILE);
        assert_eq!(intent["recipient"], PUBLIC_RECIPIENT);
        assert_eq!(intent["execution_mode"], "live");
        assert_eq!(intent["qualification_purpose"], "LIVE");
        assert_eq!(intent["timing_profile"], PRO_V2_TIMING_PROFILE);
        assert_eq!(intent["live_binding"]["resolver_ipv4"], PUBLIC_RESOLVER);
        self.gen_cfg_bytes = call.configuration.len();
        self.gen_digest = call.digest.clone();
        self.call_id = intent["call_id"]
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok());
        Ok(())
    }

    fn call(
        &mut self,
        _call: &BoundCall,
        _deadline: Instant,
        basis: &mut dyn ProposalBasis,
        release: &mut dyn FnMut() -> Result<(), &'static str>,
    ) -> Result<Received, &'static str> {
        release()?;
        self.calls += 1;
        let raw = serde_json::to_vec(&self.proposal).unwrap();
        Ok(Received {
            admission: proposal::admit(&raw, basis),
            usage: Usage {
                input_tokens: Some(220),
                output_tokens: Some(140),
                reasoning_tokens: Some(30),
                response_bytes: raw.len(),
                wall_time_ms: 18,
                requested_model: "deepseek-v4-pro",
                reported_model: Some("deepseek-v4-pro".into()),
            },
            accounting_confirmed: true,
        })
    }
}

pub(crate) fn commit_public_decision(
    a: &mut Client,
    camp: &PublicCampaign,
    runs: &mut PgRunStore,
    phase: RunPhase,
    decision_id: Uuid,
    bound: (&PreparedHttpsLoop, String),
    prov: &mut PublicProposalProvider,
) -> (Receipt, usize, usize) {
    let (prep, input_hash) = bound;
    let pack = prep.prepared.utf8().as_bytes();
    let pack_val: Value = serde_json::from_slice(pack).unwrap();
    let scope = Scope {
        engagement: camp.e,
        campaign: camp.c,
        decision: decision_id,
        mission_revision: 1,
        permission: camp.req.context.mission.permission_id,
    };
    let window_ms: i64 = broker()
        .query_one(
            "SELECT execution.inference_window_ms($1,$2,$3)",
            &[&camp.e, &camp.c, &decision_id],
        )
        .unwrap()
        .get(0);
    let deadline = Instant::now() + Duration::from_millis(window_ms as u64);
    let mut pg_broker = PgBroker {
        client: broker(),
        mission: PgMissionStore::new(native::client("DW_TEST_DATABASE_URL")),
        reservations: PgInferenceReservationStore::new(broker()),
        request: camp.req.context.mission.clone(),
        deadline,
    };
    let refs: Vec<String> = pack_val["references"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["id"].as_str().map(str::to_owned))
        .collect();
    let mut basis = PublicHeadLoopBasis(TerrainBasis {
        mission: Basis {
            client: broker(),
            scope: scope.clone(),
            references: refs,
            deadline,
        },
        dependencies: prep.prepared.terrain_dependencies().to_vec(),
    });
    let mut dec_store = PgDecisionStore {
        client: native::client("DW_COGNITION_DATABASE_URL"),
        input_hash,
    };
    let mut history = PgTrajectory::new(native::client("DW_TRAJECTORY_DATABASE_URL"));
    let ev_id = PgAllocator::new(native::client("DW_TEST_DATABASE_URL"))
        .allocate()
        .unwrap();
    let receipt = inference::infer(
        &mut pg_broker,
        prov,
        &mut basis,
        &mut dec_store,
        &mut history,
        InferenceInput {
            scope: &scope,
            pack,
            event_id: ev_id,
            occurred_at_ms: db_now_ms(a) as u64,
            source_mode: "blind".into(),
        },
    );
    assert_eq!(receipt.proposal_disposition, "validated_proposal");
    assert_eq!(receipt.publication, "committed");
    runs.complete_phase(camp.run_id, phase).unwrap();
    let rep_bytes = measure_repair_margin(a, &scope, pack, prov.call_id.unwrap(), &prov.gen_digest);
    (receipt, pack.len(), rep_bytes)
}

fn measure_repair_margin(
    a: &mut Client,
    scope: &Scope,
    pack_bytes: &[u8],
    gen_call_id: Uuid,
    gen_digest: &str,
) -> usize {
    let row = a
        .query_one(
            "SELECT generation, generation_call_id, repair_call_id \
             FROM execution.inference_reservations \
             WHERE engagement_id=$1 AND campaign_id=$2 AND operation_id=$3 AND record_revision=1",
            &[&scope.engagement, &scope.campaign, &scope.decision],
        )
        .unwrap();
    let res = duskweave::m1_reasoning::inference::Reservation {
        generation: row.get::<_, i64>(0) as u64,
        generation_call: row.get(1),
        repair_call: row.get(2),
        shared_deadline: Instant::now() + Duration::from_secs(60),
    };
    assert_eq!(res.generation_call, gen_call_id);
    let rep_call = inference_intent::bind(
        scope,
        &res,
        res.repair_call,
        pack_bytes,
        Some(&["proposal_shape"]),
    )
    .unwrap();
    assert_ne!(gen_digest, "");
    rep_call.configuration.len()
}

pub(crate) fn drive_d1_select_head(
    a: &mut Client,
    camp: &PublicCampaign,
    runs: &mut PgRunStore,
) -> (PreparedHttpsLoop, usize, usize, usize) {
    runs.start_phase(camp.run_id, RunPhase::DecisionOne)
        .unwrap();
    runs.claim_phase(camp.run_id, RunPhase::DecisionOne, &camp.rel)
        .unwrap();
    let d1 = runs.https_step(camp.run_id, 1).unwrap().decision_id;
    let (prep, hash) = bind_public_step_input(runs, &camp.req, d1, None);
    let mut prov = PublicProposalProvider::d1_head();
    let (_, pack_len, rep_len) = commit_public_decision(
        a,
        camp,
        runs,
        RunPhase::DecisionOne,
        d1,
        (&prep, hash),
        &mut prov,
    );
    let act = runs.resolve_https_step_action(&camp.rec, 1).unwrap();
    assert!(matches!(act, StepAction::AcquireHead { step_index: 1, .. }));
    runs.protect_next_decision(camp.run_id, 1).unwrap();
    runs.start_phase(camp.run_id, RunPhase::AcquisitionOne)
        .unwrap();
    runs.claim_phase(camp.run_id, RunPhase::AcquisitionOne, &camp.rel)
        .unwrap();
    (prep, pack_len, prov.gen_cfg_bytes, rep_len)
}
