//! Public HEAD synthetic provider, real inference composition, and lease-bound diagnostics.
#![allow(dead_code)]

use crate::native;
use crate::pub_fixture::{PUBLIC_RECIPIENT, PUBLIC_RESOLVER, broker, db_now_ms};
use crate::public_head_fixture::{
    PublicCampaign, bind_public_step_input, setup_public_run_unleased,
};
use crate::public_head_protocol::PublicHeadLoopBasis;
use duskweave::m1_context::https_loop::PreparedHttpsLoop;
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
use duskweave::m1_run::RunPhase;
use duskweave::postgres_inference_budget::PgInferenceReservationStore;
use duskweave::postgres_m1_run::PgRunStore;
use duskweave::postgres_m1_run::https_loop::StepAction;
use duskweave::postgres_mission::{PgAllocator, PgMissionStore};
use duskweave::postgres_trajectory::PgTrajectory;
use duskweave::registration::OperationAllocator;
use postgres::Client;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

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

fn safe_stage_evidence(
    a: &mut Client,
    camp: &PublicCampaign,
    phase: RunPhase,
    decision_id: Uuid,
    disposition: &str,
) -> String {
    let row = a
        .query_one(
            "SELECT r.deadline_at_ms, ac.lease_until_ms, ac.status, \
                    floor(extract(epoch FROM clock_timestamp())*1000)::bigint, \
                    EXISTS(SELECT 1 FROM execution.inference_reservations ir \
                           WHERE ir.engagement_id=r.e AND ir.campaign_id=r.c AND ir.operation_id=$2) \
             FROM execution.autonomous_runs r \
             JOIN execution.autonomous_control ac USING (run_id) \
             WHERE r.run_id=$1",
            &[&camp.run_id, &decision_id],
        )
        .unwrap();
    format!(
        "stage={} disposition={disposition} run_deadline_at_ms={} lease_until_ms={} db_now_ms={} control_status={} reservation_exists={}",
        phase.name(),
        row.get::<_, i64>(0),
        row.get::<_, i64>(1),
        row.get::<_, i64>(3),
        row.get::<_, String>(2),
        row.get::<_, bool>(4),
    )
}

struct OpenedDecisionStores {
    broker_client: Client,
    mission_store: PgMissionStore,
    res_client: Client,
    basis_client: Client,
    dec_store: PgDecisionStore,
    history: PgTrajectory,
    alloc: PgAllocator,
    win_client: Client,
}

impl OpenedDecisionStores {
    fn open(input_hash: String) -> Self {
        Self {
            broker_client: broker(),
            mission_store: PgMissionStore::new(native::client("DW_TEST_DATABASE_URL")),
            res_client: broker(),
            basis_client: broker(),
            dec_store: PgDecisionStore {
                client: native::client("DW_COGNITION_DATABASE_URL"),
                input_hash,
            },
            history: PgTrajectory::new(native::client("DW_TRAJECTORY_DATABASE_URL")),
            alloc: PgAllocator::new(native::client("DW_TEST_DATABASE_URL")),
            win_client: broker(),
        }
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
    let mut stores = OpenedDecisionStores::open(input_hash);
    let refs: Vec<String> = pack_val["references"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["id"].as_str().map(str::to_owned))
        .collect();
    let window_ms: i64 = stores
        .win_client
        .query_one(
            "SELECT execution.inference_window_ms($1,$2,$3)",
            &[&camp.e, &camp.c, &decision_id],
        )
        .unwrap()
        .get(0);
    let deadline = Instant::now() + Duration::from_millis(window_ms as u64);
    let mut pg_broker = PgBroker {
        client: stores.broker_client,
        mission: stores.mission_store,
        reservations: PgInferenceReservationStore::new(stores.res_client),
        request: camp.req.context.mission.clone(),
        deadline,
    };
    let mut basis = PublicHeadLoopBasis(TerrainBasis {
        mission: Basis {
            client: stores.basis_client,
            scope: scope.clone(),
            references: refs,
            deadline,
        },
        dependencies: prep.prepared.terrain_dependencies().to_vec(),
    });
    let ev_id = OperationAllocator::allocate(&mut stores.alloc).unwrap();
    let receipt = inference::infer(
        &mut pg_broker,
        prov,
        &mut basis,
        &mut stores.dec_store,
        &mut stores.history,
        InferenceInput {
            scope: &scope,
            pack,
            event_id: ev_id,
            occurred_at_ms: db_now_ms(a) as u64,
            source_mode: "blind".into(),
        },
    );
    assert_eq!(
        receipt.proposal_disposition,
        "validated_proposal",
        "{}",
        safe_stage_evidence(a, camp, phase, decision_id, receipt.proposal_disposition)
    );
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
    let prep_start = Instant::now();
    let (prep, hash) = bind_public_step_input(runs, &camp.req, d1, None);
    assert!(
        prep_start.elapsed() <= Duration::from_millis(5000),
        "D1 preparation exceeded 5000ms: {}ms",
        prep_start.elapsed().as_millis()
    );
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

pub(crate) fn assert_missing_lease_expires_at_bound(a: &mut Client) {
    let (camp, mut runs) = setup_public_run_unleased(a, 120);
    runs.start_phase(camp.run_id, RunPhase::DecisionOne)
        .unwrap();
    runs.claim_phase(camp.run_id, RunPhase::DecisionOne, &camp.rel)
        .unwrap();
    let d1 = runs.https_step(camp.run_id, 1).unwrap().decision_id;
    let (prep, hash) = bind_public_step_input(&mut runs, &camp.req, d1, None);
    let lease_until_ms: i64 = a
        .query_one(
            "SELECT lease_until_ms FROM execution.autonomous_control WHERE run_id=$1",
            &[&camp.run_id],
        )
        .unwrap()
        .get(0);
    while db_now_ms(a) <= lease_until_ms + 25 {
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut stores = OpenedDecisionStores::open(hash);
    let mut brk_win = broker();
    let err = brk_win
        .query_one(
            "SELECT execution.inference_window_ms($1,$2,$3)",
            &[&camp.e, &camp.c, &d1],
        )
        .expect_err("unmaintained 2s lease must refuse inference window after original bound");
    assert!(err.as_db_error().is_some());
    let pack = prep.prepared.utf8().as_bytes();
    let refs: Vec<String> = serde_json::from_slice::<Value>(pack).unwrap()["references"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["id"].as_str().map(str::to_owned))
        .collect();
    let scope = Scope {
        engagement: camp.e,
        campaign: camp.c,
        decision: d1,
        mission_revision: 1,
        permission: camp.req.context.mission.permission_id,
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut pg_broker = PgBroker {
        client: stores.broker_client,
        mission: stores.mission_store,
        reservations: PgInferenceReservationStore::new(stores.res_client),
        request: camp.req.context.mission.clone(),
        deadline,
    };
    let mut basis = PublicHeadLoopBasis(TerrainBasis {
        mission: Basis {
            client: stores.basis_client,
            scope: scope.clone(),
            references: refs,
            deadline,
        },
        dependencies: prep.prepared.terrain_dependencies().to_vec(),
    });
    let mut prov = PublicProposalProvider::d1_head();
    let ev_id = OperationAllocator::allocate(&mut stores.alloc).unwrap();
    let receipt = inference::infer(
        &mut pg_broker,
        &mut prov,
        &mut basis,
        &mut stores.dec_store,
        &mut stores.history,
        InferenceInput {
            scope: &scope,
            pack,
            event_id: ev_id,
            occurred_at_ms: db_now_ms(a) as u64,
            source_mode: "blind".into(),
        },
    );
    assert_eq!(
        receipt.proposal_disposition,
        "inference_reservation_unknown"
    );
    let ev = safe_stage_evidence(
        a,
        &camp,
        RunPhase::DecisionOne,
        d1,
        receipt.proposal_disposition,
    );
    assert!(
        ev.contains("reservation_exists=false") && !ev.contains("postgres://"),
        "{ev}"
    );
}
