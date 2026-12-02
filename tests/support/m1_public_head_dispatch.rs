use super::tests::{prepare_step2, sample_run_record, seed_run};
use super::*;
use duskweave::m1_autonomous_context::{AutonomousContext, RunContextBinding};
use duskweave::m1_inference_profile::{
    HTTPS_LAB_RUN_PROFILE, HTTPS_PUBLIC_RUN_PROFILE, PRO_V2_PROFILE,
};
use duskweave::m1_reasoning::inference::{self, InferenceInput, Provider, Received, Scope};
use duskweave::m1_reasoning::postgres::{Basis, PgBroker, PgDecisionStore};
use duskweave::m1_reasoning::postgres_terrain::TerrainBasis;
use duskweave::m1_reasoning::proposal::{ProposalBasis, RecordingPremises};
use duskweave::m1_reasoning::request::{BoundCall, reference_ids};
use duskweave::m1_reasoning::response;
use duskweave::m1_run::RunRequest;
use duskweave::m1_terrain_input::parse_terrain_dns_request;
use duskweave::mission::OperationId;
use duskweave::postgres_inference_budget::PgInferenceReservationStore;
use duskweave::postgres_m1_terrain::PgTerrainStore;
use duskweave::postgres_mission::{PgAllocator, PgContextReader, PgMissionStore};
use duskweave::postgres_terrain_history::record_terrain_history;
use duskweave::postgres_trajectory::PgTrajectory;
use duskweave::registration::OperationAllocator;
use duskweave::trajectory::HistoryStatus;
use postgres::Client;
use serde_json::{Value, json};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(super) fn pg(var: &str) -> Client {
    std::env::var(var)
        .expect("dsn")
        .parse::<postgres::Config>()
        .unwrap()
        .connect(postgres::NoTls)
        .unwrap()
}

pub(super) fn pg_admin() -> Client {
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

pub(super) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

pub(super) struct HttpsBasis(pub TerrainBasis);

impl ProposalBasis for HttpsBasis {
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

pub(super) fn infer_step1<P: Provider>(
    runs: &mut PgRunStore,
    rec: &RunRecord,
    run_profile: &str,
    perm: Uuid,
    qref: Uuid,
    rel: &str,
    provider: &mut P,
) {
    let run_id = rec.request.run_id;
    let e = rec.request.context.mission.engagement_id.0;
    let c = rec.request.context.mission.campaign_id.0;
    runs.start_phase(run_id, RunPhase::DecisionOne).unwrap();
    runs.claim_phase(run_id, RunPhase::DecisionOne, rel)
        .unwrap();
    let d1 = runs.https_step(run_id, 1).unwrap().decision_id;
    let auto = AutonomousContext {
        binding: RunContextBinding {
            engagement_id: rec.request.context.mission.engagement_id,
            campaign_id: rec.request.context.mission.campaign_id,
            run_profile: run_profile.into(),
            execution_mode: "live".into(),
            inference_profile: rec.request.inference_profile.clone(),
            release_sha256: rel.into(),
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
    runs.bind_https_input(e, c, d1, run_id, &"c".repeat(64), &prep.endpoint_map, pack)
        .unwrap();
    let scope = Scope {
        engagement: e,
        campaign: c,
        decision: d1,
        mission_revision: 1,
        permission: perm,
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut port = PgBroker {
        client: pg("DW_INFERENCE_BROKER_DATABASE_URL"),
        mission: PgMissionStore::new(pg("DW_TEST_DATABASE_URL")),
        reservations: PgInferenceReservationStore::new(pg("DW_INFERENCE_BROKER_DATABASE_URL")),
        request: rec.request.context.mission.clone(),
        deadline,
    };
    let mut basis = HttpsBasis(TerrainBasis {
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
        provider,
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
}

fn prepare_step1_dns(runs: &mut PgRunStore, rec: &RunRecord, reg: &Value) {
    let qref = rec.request.live_binding.as_ref().unwrap().qualification_ref;
    let perm: Uuid =
        serde_json::from_value(reg["m1_inference_permission"]["permission_id"].clone()).unwrap();
    infer_step1(
        runs,
        rec,
        HTTPS_LAB_RUN_PROFILE,
        perm,
        qref,
        &"a".repeat(64),
        &mut StepOneDnsProvider,
    );
    runs.start_phase(rec.request.run_id, RunPhase::AcquisitionOne)
        .unwrap();
    runs.claim_phase(
        rec.request.run_id,
        RunPhase::AcquisitionOne,
        &"a".repeat(64),
    )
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

fn call_acquire_counting(
    runs: &mut PgRunStore,
    rec: &RunRecord,
    phase: RunPhase,
) -> (Res<()>, [u32; 4]) {
    let (mut c0, mut c1, mut c2, mut c3) = (0u32, 0u32, 0u32, 0u32);
    let res = acquire_with(
        runs,
        rec,
        phase,
        &mut LiveOps {
            run_dns: &mut |_, _, _| {
                c0 += 1;
                Ok(())
            },
            run_head: &mut |_, _| {
                c1 += 1;
                Ok(())
            },
            deliver_dns: &mut |_, _| {
                c2 += 1;
                Ok(())
            },
            deliver_head: &mut |_, _, _| {
                c3 += 1;
                Ok(())
            },
        },
    );
    (res, [c0, c1, c2, c3])
}

fn assert_refuses_initial_dns(admin: &mut Client) {
    let (mut pub_dns, reg_dns, mut runs_dns) = seed_run(Uuid::new_v4());
    prepare_step1_dns(&mut runs_dns, &pub_dns, &reg_dns);
    pub_dns.request.run_profile = HTTPS_PUBLIC_RUN_PROFILE.into();
    let (res, counts) = call_acquire_counting(&mut runs_dns, &pub_dns, RunPhase::AcquisitionOne);
    assert_eq!(
        res.expect_err("public mode must refuse initial dns_udp"),
        Fail::State("live_effect_refused")
    );
    assert_eq!(counts, [0, 0, 0, 0]);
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
    let (res, counts) = call_acquire_counting(&mut runs_ref, &pub_ref, RunPhase::AcquisitionTwo);
    res.expect("public mode must block stale HEAD refresh cleanly");
    assert_eq!(counts, [0, 0, 0, 0]);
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

fn assert_public_not_needed_head_routes_to_real_controller(admin: &mut Client) {
    let (pub_head, mut runs_head) = super::public_head_failure_tests::seed_public_head_ready(admin);
    let persisted = admin
        .query_one(
            "SELECT r.request->>'run_profile', q.run_profile, q.purpose \
             FROM execution.autonomous_runs r \
             JOIN execution.live_qualifications q USING (qualification_ref) WHERE r.run_id=$1",
            &[&pub_head.request.run_id],
        )
        .expect("persisted public run and qualification");
    assert_eq!(
        (
            persisted.get::<_, String>(0).as_str(),
            persisted.get::<_, String>(1).as_str(),
            persisted.get::<_, String>(2).as_str(),
        ),
        (HTTPS_PUBLIC_RUN_PROFILE, HTTPS_PUBLIC_RUN_PROFILE, "LIVE")
    );
    assert!(matches!(
        runs_head.https_refresh_decision(pub_head.request.run_id, 1),
        Ok(RefreshDecision::NotNeeded)
    ));
    let err = acquire(&pub_head, RunPhase::AcquisitionOne).expect_err(
        "public NotNeeded HEAD must enter real controller and fail closed without host root",
    );
    assert!(
        matches!(
            err,
            Fail::State("live_stop_ingress_unavailable")
                | Fail::Config("live_host_unavailable" | "live_host_platform_unqualified")
        ),
        "unexpected host boundary error: {err:?}"
    );
    let row = admin
        .query_one(
            "SELECT s.attempt, c.possibly_started FROM execution.live_effect_sessions s \
             JOIN execution.live_effect_control c USING (attempt) WHERE s.run_id=$1 AND s.step_index=1",
            &[&pub_head.request.run_id],
        )
        .expect("real controller must reserve step 1 session");
    let att: Uuid = row.get(0);
    assert!(
        !row.get::<_, bool>(1),
        "host boundary failure must precede may_start"
    );
    let st1 = runs_head.https_step(pub_head.request.run_id, 1).unwrap();
    assert_eq!(
        (
            st1.head_attempt_id,
            st1.status.as_str(),
            st1.head_outcome.as_deref()
        ),
        (Some(att), "unknown", Some("unknown"))
    );
    let _ = runs_head.stop(pub_head.request.run_id);
}

pub(super) fn seed_public_head_ready<P: Provider>(
    admin: &mut Client,
    provider: &mut P,
) -> (RunRecord, PgRunStore) {
    let [e, c, run_id, qref, op, auth, perm, goal, asset, vantage] =
        [(); 10].map(|_| Uuid::new_v4());
    let (rel, hex, now) = ("a".repeat(64), "b".repeat(64), now_ms());
    let (s, ip): (i64, std::net::IpAddr) = (now / 1000, "1.1.1.1".parse().unwrap());
    admin.execute(
        "INSERT INTO execution.live_qualifications (qualification_ref,run_profile,purpose,release_sha256,launcher_sha256,capture_sha256,exporter_sha256,image_digest,manifest_sha256,boot_id,resolver_ipv4,valid_from_ms,valid_until_ms) VALUES ($1,$2,'LIVE',$3,$4,$4,$4,$5,$4,$6,$7,$8,$9)",
        &[&qref, &HTTPS_PUBLIC_RUN_PROFILE, &rel, &hex, &format!("sha256:{hex}"), &Uuid::from_u128(1), &ip, &(now - 60_000), &(now + 3_600_000)],
    ).unwrap();
    let reg: Value = serde_json::from_str(&format!(
        r#"{{"engagement_id":"{e}","campaign_id":"{c}","operator_ref":"{op}","authority_ref":"{auth}","authority_revision":1,"goal_ref":"{goal}","included_assets":["{asset}"],"excluded_assets":[],"exercise_mode":"blind","starts_at":{},"ends_at":{},"m1_permission":{{"policy_version":1,"ct_base_domain":"example.invalid","provider_disclosure":"crt_sh","vantage_ref":"{vantage}","resolver_ipv4":"1.1.1.1","approved_path":"/","starts_at":{},"ends_at":{},"excluded_names":[],"concurrency":1,"contact_rules":[{{"asset_ref":"{asset}","rule":{{"exact":"probe.example.invalid"}},"priority":1}}],"discovery_rules":[{{"label_suffix":"example.invalid"}}],"campaign_limits":{{"episodes":3,"provider_calls":8,"dns_questions":3,"dns_followups":1,"tcp_connections":2,"head_requests":2}}}},"m1_inference_permission":{{"version":"m1_https_loop_v1","permission_id":"{perm}","engagement_id":"{e}","campaign_id":"{c}","operator_ref":"{op}","authority_ref":"{auth}","authority_revision":1,"mission_revision":1,"goal_ref":"{goal}","exercise_mode":"blind","run_profile":"{HTTPS_PUBLIC_RUN_PROFILE}","execution_mode":"live","profile":"{PRO_V2_PROFILE}","recipient":"https://api.deepseek.com/responses","starts_at":{},"ends_at":{},"provider_terms_approved":true,"provider_terms_ref":"{}","field_classes":["mission_question_constraints","scoped_opaque_references","owner_qualified_summaries","admitted_operator_premises","manifest_availability","omissions_unknown","capacity","admitted_repair_fields_codes","admitted_campaign_decision_feedback"],"live_binding":{{"qualification_ref":"{qref}","release_sha256":"{rel}","resolver_ipv4":"1.1.1.1"}},"campaign_limits":{{"calls":8,"output_token_capacity":65536,"wall_time_ms":996000,"request_bytes":131072,"response_bytes":524288}},"operation_limits":{{"context_bytes":8192,"candidates":8,"request_bytes":16384,"configuration_bytes":16384,"response_bytes":65536,"calls_per_decision":2,"output_tokens_per_call":8192,"decision_wall_time_ms":249000,"per_call_wall_time_ms":122000,"soft_completion_ms":120000,"shared_wall_time_ms":244000,"phase_wall_time_ms":254000,"connect_time_ms":5000,"proposal_bytes":8192,"repair_bytes":2048,"text_field_bytes":1024,"repair_error_codes":8,"json_depth":32,"collection_entries":64,"concurrency":1,"cancel_grace_ms":2000,"accounting_window_ms":3000}}}}}}"#,
        s - 120, s + 3600, s - 90, s + 3500, s - 90, s + 3500, Uuid::new_v4()
    )).unwrap();
    let (mut alloc, mut miss, mut traj) = (
        PgAllocator::new(pg("DW_TEST_DATABASE_URL")),
        PgMissionStore::new(pg("DW_TEST_DATABASE_URL")),
        PgTrajectory::new(pg("DW_TEST_DATABASE_URL")),
    );
    let op_reg = duskweave::registration::prepare_operation(&mut alloc).unwrap();
    let input = duskweave::input::parse_register(&serde_json::to_vec(&reg).unwrap()).unwrap();
    assert_eq!(
        duskweave::registration::register(&mut alloc, &mut miss, &mut traj, op_reg, &input)
            .unwrap()
            .history,
        HistoryStatus::Completed
    );
    let dns = json!({
        "version": "m1_terrain_dns_observation_v1", "engagement_id": e, "campaign_id": c,
        "operator_ref": op, "expected_mission_revision": 1, "goal_ref": goal, "exercise_mode": "blind",
        "correlation_id": Uuid::new_v4(), "source_kind": "operator_reviewed_dns",
        "vantage_ref": vantage, "resolver_ipv4": "1.1.1.1", "subject_name": "probe.example.invalid",
        "asset_ref": asset, "expected_claim_revision": 0, "perceived_at": s - 5, "uncertainty_seconds": 1,
        "transport": "udp", "qtype": "A", "qclass": "IN", "rcode": "noerror",
        "truncated": false, "completeness": "complete", "limitations": ["single_vantage_only"],
        "answers": [{"ipv4": "93.184.216.34", "ttl_seconds": 120}]
    });
    let parsed = parse_terrain_dns_request(&serde_json::to_vec(&dns).unwrap()).unwrap();
    let dns_op = OperationId(OperationAllocator::allocate(&mut alloc).unwrap());
    let (ev, _, _, _) = PgTerrainStore::new(pg("DW_TERRAIN_DATABASE_URL"))
        .record_dns(&mut miss, &parsed, dns_op)
        .unwrap()
        .unwrap();
    assert_eq!(
        record_terrain_history(&mut pg("DW_TRAJECTORY_DATABASE_URL"), &ev).unwrap(),
        HistoryStatus::Completed
    );
    let req_val = json!({
        "version": "m1_https_loop_v1", "run_id": run_id, "run_profile": HTTPS_PUBLIC_RUN_PROFILE,
        "execution_mode": "live", "inference_profile": PRO_V2_PROFILE, "deadline_at_ms": now + 600_000,
        "live_binding": {"qualification_ref": qref, "release_sha256": rel, "resolver_ipv4": "1.1.1.1"},
        "context": {"version": "m1_context_prepare_request_v1", "mission": {"version": "m1_inference_reservation_request_v1", "engagement_id": e, "campaign_id": c, "operator_ref": op, "expected_mission_revision": 1, "permission_id": perm, "goal_ref": goal, "exercise_mode": "blind"}, "candidates": [{"asset_ref": asset, "priority": "high"}]},
        "seed_names": [{"asset_ref": asset, "name": "probe.example.invalid"}]
    });
    let mut runs = PgRunStore::new(pg("DW_INFERENCE_BROKER_DATABASE_URL"));
    assert!(
        runs.start(
            &RunRequest::parse(&serde_json::to_vec(&req_val).unwrap()).unwrap(),
            &rel
        )
        .unwrap()
    );
    let rec = runs.inspect(run_id).unwrap();
    infer_step1(
        &mut runs,
        &rec,
        HTTPS_PUBLIC_RUN_PROFILE,
        perm,
        qref,
        &rel,
        provider,
    );
    runs.protect_next_decision(run_id, 1).unwrap();
    runs.start_phase(run_id, RunPhase::AcquisitionOne).unwrap();
    runs.claim_phase(run_id, RunPhase::AcquisitionOne, &rel)
        .unwrap();
    (rec, runs)
}

#[ignore = "requires schema 0041"]
#[test]
fn public_mode_refuses_dns_and_refresh_before_callbacks() {
    let mut admin = pg_admin();
    assert_refuses_initial_dns(&mut admin);
    assert_blocks_stale_refresh(&mut admin);
    assert_public_not_needed_head_routes_to_real_controller(&mut admin);
    super::public_head_failure_tests::run_pg_failure_cases(&mut admin);
}
