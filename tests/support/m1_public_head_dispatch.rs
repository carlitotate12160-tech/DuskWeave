use super::tests::{prepare_step2, sample_run_record, seed_run};
use super::*;
use duskweave::m1_autonomous_context::{AutonomousContext, RunContextBinding};
use duskweave::m1_inference_profile::{HTTPS_LAB_RUN_PROFILE, HTTPS_PUBLIC_RUN_PROFILE};
use duskweave::m1_reasoning::inference::{self, InferenceInput, Provider, Received, Scope};
use duskweave::m1_reasoning::postgres::{Basis, PgBroker, PgDecisionStore};
use duskweave::m1_reasoning::postgres_terrain::TerrainBasis;
use duskweave::m1_reasoning::proposal::{ProposalBasis, RecordingPremises};
use duskweave::m1_reasoning::request::{BoundCall, reference_ids};
use duskweave::m1_reasoning::response;
use duskweave::mission::OperationId;
use duskweave::postgres_inference_budget::PgInferenceReservationStore;
use duskweave::postgres_mission::{PgContextReader, PgMissionStore};
use duskweave::postgres_trajectory::PgTrajectory;
use postgres::Client;
use serde_json::{Value, json};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn pg(var: &str) -> Client {
    std::env::var(var)
        .expect("dsn")
        .parse::<postgres::Config>()
        .unwrap()
        .connect(postgres::NoTls)
        .unwrap()
}

fn pg_admin() -> Client {
    let mut cfg: postgres::Config = std::env::var("DW_TEST_ADMIN_DATABASE_URL")
        .unwrap()
        .parse()
        .unwrap();
    let db: postgres::Config = std::env::var("DW_TEST_DATABASE_URL")
        .unwrap()
        .parse()
        .unwrap();
    cfg.dbname(db.get_dbname().unwrap());
    cfg.connect(postgres::NoTls).unwrap()
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

struct StepOneDnsBasis(TerrainBasis);

impl ProposalBasis for StepOneDnsBasis {
    fn reference_eligible(&self, r: &str) -> bool {
        self.0.reference_eligible(r)
    }
    fn manifest_eligible(&self, r: &str) -> bool {
        r == "dns_udp" || r == duskweave::m1_https::INTENT_HTTPS_HEAD_V1
    }
    fn safe_explanation(&self, s: &str) -> bool {
        self.0.safe_explanation(s)
    }
    fn current_authority_and_premises(&mut self) -> Result<(), &'static str> {
        self.0.current_authority_and_premises()
    }
    fn before_provider_release(&mut self) -> Result<(), &'static str> {
        self.0.recording_integrity().map(|_| ())
    }
    fn current_authority_for_references(&mut self, r: &[String]) -> Result<(), &'static str> {
        self.0.recording_references(r)
    }
    fn recording_premises(&mut self) -> Result<RecordingPremises, &'static str> {
        self.0.recording_integrity()
    }
    fn expected_proposal_version(&self) -> &'static str {
        duskweave::m1_https::VERSION_HTTPS_LOOP
    }
}

struct StepOneDnsProvider;

impl Provider for StepOneDnsProvider {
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
            "hypothesis": "Initial DNS check before HEAD.",
            "considered_alternative": "Host unreachable.",
            "references": ["mission", "asset_0"],
            "expected_observation": "Qualified DNS claim.",
            "falsifying_observation": "No answer.",
            "uncertainty": "Synthetic owner test.",
            "rationale": "Establish dns_udp step for mode refusal test.",
            "next_intent": {
                "category": "observe_more",
                "references": ["mission", "asset_0"],
                "manifest_reference": "dns_udp",
                "view_request": null,
                "dependency_refresh": "none"
            }
        });
        let env = json!({
            "status": "completed",
            "model": "deepseek-v4-pro",
            "output": [{"type": "message", "role": "assistant", "status": "completed", "content": [{"type": "output_text", "text": prop.to_string()}]}],
            "usage": {"input_tokens": 10, "output_tokens": 20}
        });
        let raw = serde_json::to_vec(&env).unwrap();
        let mut received = response::admit_envelope(&raw, raw.len(), Duration::ZERO, basis)?;
        received.usage.requested_model = "deepseek-v4-pro";
        Ok(received)
    }
}

fn prepare_step1_dns(runs: &mut PgRunStore, rec: &RunRecord, reg: &Value) {
    let run_id = rec.request.run_id;
    runs.start_phase(run_id, RunPhase::DecisionOne).unwrap();
    runs.claim_phase(run_id, RunPhase::DecisionOne, &"a".repeat(64))
        .unwrap();
    let d1 = runs.https_step(run_id, 1).unwrap().decision_id;
    let qref = rec.request.live_binding.as_ref().unwrap().qualification_ref;
    let auto = AutonomousContext {
        binding: RunContextBinding {
            engagement_id: rec.request.context.mission.engagement_id,
            campaign_id: rec.request.context.mission.campaign_id,
            run_profile: HTTPS_LAB_RUN_PROFILE.into(),
            execution_mode: "live".into(),
            inference_profile: rec.request.inference_profile.clone(),
            release_sha256: "a".repeat(64),
            qualification_ref: qref,
        },
        predecessor: None,
    };
    let mut reader = PgContextReader::new(pg("DW_INFERENCE_BROKER_DATABASE_URL"));
    let prep = duskweave::m1_context::https_loop::prepare(
        &mut reader,
        &rec.request.context,
        OperationId(d1),
        run_id,
        &auto,
    )
    .unwrap();
    let pack = prep.prepared.utf8().as_bytes();
    runs.bind_https_input(
        rec.request.context.mission.engagement_id.0,
        rec.request.context.mission.campaign_id.0,
        d1,
        run_id,
        &"c".repeat(64),
        &prep.endpoint_map,
        pack,
    )
    .unwrap();
    let perm_id: Uuid =
        serde_json::from_value(reg["m1_inference_permission"]["permission_id"].clone()).unwrap();
    let scope = Scope {
        engagement: rec.request.context.mission.engagement_id.0,
        campaign: rec.request.context.mission.campaign_id.0,
        decision: d1,
        mission_revision: 1,
        permission: perm_id,
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut port = PgBroker {
        client: pg("DW_INFERENCE_BROKER_DATABASE_URL"),
        mission: PgMissionStore::new(pg("DW_TEST_DATABASE_URL")),
        reservations: PgInferenceReservationStore::new(pg("DW_INFERENCE_BROKER_DATABASE_URL")),
        request: rec.request.context.mission.clone(),
        deadline,
    };
    let mut basis = StepOneDnsBasis(TerrainBasis {
        mission: Basis {
            client: pg("DW_INFERENCE_BROKER_DATABASE_URL"),
            scope: scope.clone(),
            references: reference_ids(pack).unwrap(),
            deadline,
        },
        dependencies: prep.prepared.terrain_dependencies().to_vec(),
    });
    let mut store = PgDecisionStore {
        client: pg("DW_COGNITION_DATABASE_URL"),
        input_hash: "c".repeat(64),
    };
    let mut traj = PgTrajectory::new(pg("DW_TRAJECTORY_DATABASE_URL"));
    let receipt = inference::infer(
        &mut port,
        &mut StepOneDnsProvider,
        &mut basis,
        &mut store,
        &mut traj,
        InferenceInput {
            scope: &scope,
            pack,
            event_id: Uuid::new_v4(),
            occurred_at_ms: now_ms() as u64,
            source_mode: "blind".into(),
        },
    );
    assert_eq!(receipt.publication, "committed");
    runs.complete_phase(run_id, RunPhase::DecisionOne).unwrap();
    let _ = runs.resolve_https_step_action(rec, 1).unwrap();
    runs.start_phase(run_id, RunPhase::AcquisitionOne).unwrap();
    runs.claim_phase(run_id, RunPhase::AcquisitionOne, &"a".repeat(64))
        .unwrap();
}

#[test]
fn public_head_mode_predicate_and_router_accept_or_reject_expected_tuples() {
    let mut rec = sample_run_record();
    assert!(matches!(live_loop_mode(&rec), Ok(LiveLoopMode::Lab)));

    rec.request.run_profile = HTTPS_PUBLIC_RUN_PROFILE.into();
    assert!(matches!(live_loop_mode(&rec), Ok(LiveLoopMode::Public)));

    rec.request.execution_mode = "controlled_fixture".into();
    assert_eq!(
        live_loop_mode(&rec).err(),
        Some(Fail::State("live_effect_refused"))
    );
    assert_eq!(
        super::super::acquire(&rec, RunPhase::AcquisitionOne).err(),
        Some(Fail::State("fixture_source_refused"))
    );

    rec.request.execution_mode = "live".into();
    rec.request.run_profile = "autonomous-dns-genai-live-v1".into();
    assert_eq!(
        super::super::acquire(&rec, RunPhase::AcquisitionOne).err(),
        Some(Fail::State("fixture_source_refused"))
    );
    assert_eq!(
        acquire(&rec, RunPhase::AcquisitionOne).err(),
        Some(Fail::State("live_effect_refused"))
    );
}

fn assert_refuses_initial_dns(admin: &mut Client) {
    let (mut pub_dns, reg_dns, mut runs_dns) = seed_run(Uuid::new_v4());
    prepare_step1_dns(&mut runs_dns, &pub_dns, &reg_dns);
    pub_dns.request.run_profile = HTTPS_PUBLIC_RUN_PROFILE.into();
    let (mut dns_cb, mut head_cb, mut d_dns_cb, mut d_head_cb) = (0u32, 0u32, 0u32, 0u32);
    let err = acquire_with(
        &mut runs_dns,
        &pub_dns,
        RunPhase::AcquisitionOne,
        &mut LiveOps {
            run_dns: &mut |_, _, _| {
                dns_cb += 1;
                Ok(())
            },
            run_head: &mut |_, _| {
                head_cb += 1;
                Ok(())
            },
            deliver_dns: &mut |_, _| {
                d_dns_cb += 1;
                Ok(())
            },
            deliver_head: &mut |_, _, _| {
                d_head_cb += 1;
                Ok(())
            },
        },
    )
    .expect_err("public mode must refuse initial dns_udp");
    assert_eq!(err, Fail::State("live_effect_refused"));
    assert_eq!((dns_cb, head_cb, d_dns_cb, d_head_cb), (0, 0, 0, 0));
    let dns_sessions: i64 = admin
        .query_one(
            "SELECT count(*) FROM execution.live_effect_sessions WHERE run_id=$1",
            &[&pub_dns.request.run_id],
        )
        .unwrap()
        .get(0);
    assert_eq!(dns_sessions, 0);
    let st1 = runs_dns.https_step(pub_dns.request.run_id, 1).unwrap();
    assert_ne!(st1.status, "unknown");
    assert!(st1.dns_attempt_id.is_none() && st1.head_attempt_id.is_none());
    let _ = runs_dns.stop(pub_dns.request.run_id);
}

fn assert_blocks_stale_refresh(admin: &mut Client) {
    let (mut pub_ref, mut runs_ref) = prepare_step2(1, "dns_once_if_stale");
    assert!(matches!(
        runs_ref.https_refresh_decision(pub_ref.request.run_id, 2),
        Ok(RefreshDecision::NeedRefresh { .. })
    ));
    pub_ref.request.run_profile = HTTPS_PUBLIC_RUN_PROFILE.into();
    let (mut dns_cb, mut head_cb, mut d_dns_cb, mut d_head_cb) = (0u32, 0u32, 0u32, 0u32);
    acquire_with(
        &mut runs_ref,
        &pub_ref,
        RunPhase::AcquisitionTwo,
        &mut LiveOps {
            run_dns: &mut |_, _, _| {
                dns_cb += 1;
                Ok(())
            },
            run_head: &mut |_, _| {
                head_cb += 1;
                Ok(())
            },
            deliver_dns: &mut |_, _| {
                d_dns_cb += 1;
                Ok(())
            },
            deliver_head: &mut |_, _, _| {
                d_head_cb += 1;
                Ok(())
            },
        },
    )
    .expect("public mode must block stale HEAD refresh cleanly");
    assert_eq!((dns_cb, head_cb, d_dns_cb, d_head_cb), (0, 0, 0, 0));
    let step2_sessions: i64 = admin
        .query_one(
            "SELECT count(*) FROM execution.live_effect_sessions WHERE run_id=$1 AND step_index=2",
            &[&pub_ref.request.run_id],
        )
        .unwrap()
        .get(0);
    assert_eq!(step2_sessions, 0);
    let st2 = runs_ref.https_step(pub_ref.request.run_id, 2).unwrap();
    assert_eq!(st2.head_outcome.as_deref(), Some("blocked"));
    assert_eq!(st2.disposition.as_deref(), Some("live_effect_refused"));
    assert_ne!(st2.status, "unknown");
    assert!(st2.refresh_attempt_id.is_none() && st2.head_attempt_id.is_none());
    let _ = runs_ref.stop(pub_ref.request.run_id);
}

#[ignore = "requires schema 0041"]
#[test]
fn public_mode_refuses_dns_and_refresh_before_callbacks() {
    let mut admin = pg_admin();
    assert_refuses_initial_dns(&mut admin);
    assert_blocks_stale_refresh(&mut admin);
}
