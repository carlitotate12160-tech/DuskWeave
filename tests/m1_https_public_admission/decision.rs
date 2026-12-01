//! Complete synthetic D1 defer witness and real-CLI unqualified host-refusal proof.
use crate::pub_fixture::{
    HttpsLoopBasis, SyntheticDeferProvider, broker, db_now_ms, ensure_0039_then_0040,
    public_registration_json, public_run_request_json, register_campaign, sample_release,
    seed_public_qual, sha256_hex, write_private_file_mode_dsns,
};
use crate::{https_support, native, run_support};
use duskweave::m1_autonomous_context::{AutonomousContext, RunContextBinding};
use duskweave::m1_context::https_loop;
use duskweave::m1_https::VERSION_HTTPS_LOOP;
use duskweave::m1_inference_profile::{
    HTTPS_PUBLIC_RUN_PROFILE, PRO_V2_PROFILE, PRO_V2_TIMING_PROFILE,
};
use duskweave::m1_reasoning::inference::{self, InferenceInput, Reservation, Scope};
use duskweave::m1_reasoning::inference_intent;
use duskweave::m1_reasoning::postgres::{Basis, PgBroker, PgDecisionStore};
use duskweave::m1_reasoning::postgres_terrain::TerrainBasis;
use duskweave::m1_run::{RunPhase, RunRequest};
use duskweave::mission::{CampaignId, EngagementId, OperationId};
use duskweave::postgres_inference_budget::PgInferenceReservationStore;
use duskweave::postgres_m1_run::PgRunStore;
use duskweave::postgres_m1_run::https_loop::StepAction;
use duskweave::postgres_mission::{PgAllocator, PgContextReader, PgMissionStore};
use duskweave::postgres_trajectory::PgTrajectory;
use duskweave::registration::OperationAllocator;
use postgres::Client;
use serde_json::Value;
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq)]
struct ImmutableSnapshot {
    decision: (String, String),
    history: (String, String),
    binding: (String, String),
    calls: Vec<(String, String, String)>,
    reservations: Vec<(i64, String)>,
    effect_counts: [i64; 5],
    charged: Value,
    held: Value,
}

fn immutable_snapshot(
    a: &mut Client,
    run_id: Uuid,
    e: Uuid,
    c: Uuid,
    d1: Uuid,
) -> ImmutableSnapshot {
    let dec = a
        .query_one(
            "SELECT event::text, payload::text FROM cognition.reasoning_decisions WHERE e=$1 AND c=$2 AND d=$3",
            &[&e, &c, &d1],
        )
        .unwrap();
    let hist = a
        .query_one(
            "SELECT event_id::text, contract::text FROM trajectory.reasoning_history \
             WHERE engagement_id=$1 AND campaign_id=$2 AND operation_id=$3 AND status='accepted'",
            &[&e, &c, &d1],
        )
        .unwrap();
    let bind = a
        .query_one(
            "SELECT pack_digest, template_digest FROM execution.native_input_bindings WHERE e=$1 AND c=$2 AND d=$3",
            &[&e, &c, &d1],
        )
        .unwrap();
    let calls = a
        .query(
            "SELECT call::text, binding, state FROM execution.inference_calls WHERE e=$1 AND c=$2 AND d=$3 ORDER BY call",
            &[&e, &c, &d1],
        )
        .unwrap()
        .into_iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    let reservations = a
        .query(
            "SELECT record_revision, kind FROM execution.inference_reservations \
             WHERE engagement_id=$1 AND campaign_id=$2 AND operation_id=$3 ORDER BY record_revision",
            &[&e, &c, &d1],
        )
        .unwrap()
        .into_iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let effect_counts = [
        "SELECT count(*) FROM execution.live_effect_sessions WHERE run_id=$1",
        "SELECT count(*) FROM execution.live_dns_results WHERE run_id=$1",
        "SELECT count(*) FROM execution.live_https_results WHERE run_id=$1",
        "SELECT count(*) FROM execution.fixture_dns_attempts WHERE run_id=$1",
        "SELECT count(*) FROM execution.fixture_https_attempts WHERE run_id=$1",
    ]
    .map(|sql| a.query_one(sql, &[&run_id]).unwrap().get(0));
    let charged: Value = a
        .query_one(
            "SELECT execution.inference_capacity_snapshot($1,$2)->'charged'",
            &[&e, &c],
        )
        .unwrap()
        .get(0);
    let held: Value = a
        .query_one(
            "SELECT execution.https_loop_protected_held($1,$2)",
            &[&e, &c],
        )
        .unwrap()
        .get(0);
    ImmutableSnapshot {
        decision: (dec.get(0), dec.get(1)),
        history: (hist.get(0), hist.get(1)),
        binding: (bind.get(0), bind.get(1)),
        calls,
        reservations,
        effect_counts,
        charged,
        held,
    }
}

fn measure_repair_and_verify_sql(
    a: &mut Client,
    scope: &Scope,
    pack_bytes: &[u8],
    gen_call_id: Uuid,
    gen_digest: &str,
) -> (usize, usize) {
    let row = a
        .query_one(
            "SELECT generation, generation_call_id, repair_call_id \
             FROM execution.inference_reservations \
             WHERE engagement_id=$1 AND campaign_id=$2 AND operation_id=$3 AND record_revision=1",
            &[&scope.engagement, &scope.campaign, &scope.decision],
        )
        .unwrap();
    let res = Reservation {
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
    let preflight_bound = inference_intent::preflight(pack_bytes, 8192, 16384).unwrap();
    let pack_str = std::str::from_utf8(pack_bytes).unwrap();
    let rep_cfg = std::str::from_utf8(&rep_call.configuration).unwrap();
    let rep_ok: bool = a
        .query_one(
            "SELECT execution.genai_binding_valid($1,$2,$3,$4,$5,$6,'',$7)",
            &[
                &scope.engagement,
                &scope.campaign,
                &scope.decision,
                &res.repair_call,
                &pack_str,
                &rep_cfg,
                &rep_call.digest,
            ],
        )
        .unwrap()
        .get(0);
    assert!(rep_ok, "repair intent must pass SQL genai_binding_valid");
    let stored_gen: (String, String) = a
        .query_one(
            "SELECT configuration, binding FROM execution.inference_calls WHERE e=$1 AND c=$2 AND d=$3 AND call=$4",
            &[&scope.engagement, &scope.campaign, &scope.decision, &gen_call_id],
        )
        .map(|r| (r.get(0), r.get(1)))
        .unwrap();
    assert_eq!(stored_gen.1, gen_digest);
    let gen_ok: bool = a
        .query_one(
            "SELECT execution.genai_binding_valid($1,$2,$3,$4,$5,$6,'',$7)",
            &[
                &scope.engagement,
                &scope.campaign,
                &scope.decision,
                &gen_call_id,
                &pack_str,
                &stored_gen.0,
                &stored_gen.1,
            ],
        )
        .unwrap()
        .get(0);
    assert!(
        gen_ok,
        "stored generation intent must pass SQL genai_binding_valid"
    );
    (rep_call.configuration.len(), preflight_bound)
}

#[ignore]
#[test]
fn native_public_d1_defer_publication_and_zero_replay() {
    let _guard = native::qualified_existing_db();
    let mut a = native::admin();
    ensure_0039_then_0040(&mut a);

    let (e, c, run_id, qref) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let rel = sample_release();
    seed_public_qual(&mut a, qref, &rel);
    let now_ms = db_now_ms(&mut a);

    let reg = public_registration_json(e, c, qref, &rel, now_ms / 1000);
    let reg_bytes = serde_json::to_vec(&reg).unwrap();
    assert!(reg_bytes.len() <= 16384);
    register_campaign(&reg).unwrap();

    let req_v = public_run_request_json(&reg, run_id, qref, &rel, now_ms + 600_000);
    let req_bytes = serde_json::to_vec(&req_v).unwrap();
    assert!(req_bytes.len() <= 16384);
    let req = RunRequest::parse(&req_bytes).unwrap();

    let mut runs = PgRunStore::new(broker());
    assert!(runs.start(&req, &rel).unwrap());
    let record = runs.inspect(run_id).unwrap();
    runs.start_phase(run_id, RunPhase::DecisionOne).unwrap();
    runs.claim_phase(run_id, RunPhase::DecisionOne, &rel)
        .unwrap();
    let d1 = runs.https_step(run_id, 1).unwrap().decision_id;

    let auto = AutonomousContext {
        binding: RunContextBinding {
            engagement_id: EngagementId(e),
            campaign_id: CampaignId(c),
            run_profile: HTTPS_PUBLIC_RUN_PROFILE.into(),
            execution_mode: "live".into(),
            inference_profile: Some(PRO_V2_PROFILE.into()),
            release_sha256: rel.clone(),
            qualification_ref: qref,
        },
        predecessor: None,
    };
    let mut reader = PgContextReader::new(broker());
    let prep = https_loop::prepare(&mut reader, &req.context, OperationId(d1), run_id, &auto)
        .expect("public https_loop::prepare");
    assert!(prep.endpoint_map.bindings.is_empty() && prep.endpoint_map.assets.len() == 1);
    let pack_bytes = prep.prepared.utf8().as_bytes();
    let pack_val: Value = serde_json::from_slice(pack_bytes).unwrap();
    assert_eq!(pack_val["version"], VERSION_HTTPS_LOOP);
    assert_eq!(pack_val["run_profile"], HTTPS_PUBLIC_RUN_PROFILE);
    assert_eq!(pack_val["execution_mode"], "live");
    assert_eq!(pack_val["inference_profile"], PRO_V2_PROFILE);
    assert_eq!(pack_val["qualification_purpose"], "LIVE");
    assert!(pack_bytes.len() <= 8192);

    let input_hash = sha256_hex(&serde_json::to_vec(&req.context).unwrap());
    runs.bind_https_input(
        e,
        c,
        d1,
        run_id,
        &input_hash,
        &prep.endpoint_map,
        pack_bytes,
    )
    .unwrap();
    assert_eq!(
        runs.convert_protected_capacity(e, c, d1).unwrap(),
        "not_applicable"
    );

    let scope = Scope {
        engagement: e,
        campaign: c,
        decision: d1,
        mission_revision: 1,
        permission: req.context.mission.permission_id,
    };
    let window_ms: i64 = broker()
        .query_one(
            "SELECT execution.inference_window_ms($1,$2,$3)",
            &[&e, &c, &d1],
        )
        .unwrap()
        .get(0);
    assert!(window_ms > 0 && window_ms <= 244_000);
    let deadline = Instant::now() + Duration::from_millis(window_ms as u64);

    let mut pg_broker = PgBroker {
        client: broker(),
        mission: PgMissionStore::new(native::client("DW_TEST_DATABASE_URL")),
        reservations: PgInferenceReservationStore::new(broker()),
        request: req.context.mission.clone(),
        deadline,
    };
    let mut provider = SyntheticDeferProvider {
        calls: 0,
        last_gen_bytes: 0,
        last_digest: String::new(),
        last_call_id: None,
    };
    let references: Vec<String> = pack_val["references"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["id"].as_str().map(str::to_owned))
        .collect();
    let mut basis = HttpsLoopBasis(TerrainBasis {
        mission: Basis {
            client: broker(),
            scope: scope.clone(),
            references,
            deadline,
        },
        dependencies: prep.prepared.terrain_dependencies().to_vec(),
    });
    let mut dec_store = PgDecisionStore {
        client: native::client("DW_COGNITION_DATABASE_URL"),
        input_hash,
    };
    let mut history = PgTrajectory::new(native::client("DW_TRAJECTORY_DATABASE_URL"));
    let event_id = PgAllocator::new(native::client("DW_TEST_DATABASE_URL"))
        .allocate()
        .unwrap();
    let receipt = inference::infer(
        &mut pg_broker,
        &mut provider,
        &mut basis,
        &mut dec_store,
        &mut history,
        InferenceInput {
            scope: &scope,
            pack: pack_bytes,
            event_id,
            occurred_at_ms: db_now_ms(&mut a) as u64,
            source_mode: "blind".into(),
        },
    );
    assert_eq!(receipt.proposal_disposition, "validated_proposal");
    assert_eq!(receipt.publication, "committed");
    assert_eq!(receipt.history, "completed");
    assert_eq!(
        receipt.consumption,
        "completed_charged_unused_repair_reserved"
    );
    assert!(!receipt.dispatch_granted && provider.calls == 1);

    let (rep_bytes, preflight_bound) = measure_repair_and_verify_sql(
        &mut a,
        &scope,
        pack_bytes,
        provider.last_call_id.unwrap(),
        &provider.last_digest,
    );
    assert!(provider.last_gen_bytes <= 16384 && rep_bytes <= 16384 && preflight_bound <= 16384);
    println!(
        "PUBLIC_ADMISSION_BYTES reg={} run_req={} pack={} gen_intent={} rep_intent={} preflight_8repair={} window_ms={}",
        reg_bytes.len(),
        req_bytes.len(),
        pack_bytes.len(),
        provider.last_gen_bytes,
        rep_bytes,
        preflight_bound,
        window_ms
    );

    runs.complete_phase(run_id, RunPhase::DecisionOne).unwrap();
    let StepAction::Terminal {
        step_index: 1,
        reason,
    } = runs.resolve_https_step_action(&record, 1).unwrap()
    else {
        panic!("expected D1 terminal defer action");
    };
    assert_eq!(reason, "deferred");
    runs.terminate_https_loop(run_id, 1, reason).unwrap();

    let (ctrl_status, lease_ms): (String, i64) = a
        .query_one(
            "SELECT status, lease_until_ms FROM execution.autonomous_control WHERE run_id=$1",
            &[&run_id],
        )
        .map(|r| (r.get(0), r.get(1)))
        .unwrap();
    assert_eq!((ctrl_status.as_str(), lease_ms), ("deferred", 0));
    let closure_count: i64 = a
        .query_one(
            "SELECT count(*) FROM execution.inference_closures WHERE e=$1 AND c=$2 AND d=$3",
            &[&e, &c, &d1],
        )
        .unwrap()
        .get(0);
    assert_eq!(closure_count, 1);

    let snap_before = immutable_snapshot(&mut a, run_id, e, c, d1);
    assert_eq!(snap_before.effect_counts, [0, 0, 0, 0, 0]);
    assert_eq!(snap_before.calls.len(), 1);

    let run_str = run_id.to_string();
    let (ok_i1, r_i1) = https_support::cli(&["m1-run-inspect", "--run", &run_str]);
    let (ok_r1, r_r1) = https_support::cli(&["m1-run-recover", "--run", &run_str]);
    let (ok_r2, r_r2) = https_support::cli(&["m1-run-recover", "--run", &run_str]);
    let (ok_i2, r_i2) = https_support::cli(&["m1-run-inspect", "--run", &run_str]);
    assert!(ok_i1 && ok_r1 && ok_r2 && ok_i2);
    assert_eq!((&r_r1, &r_r2, &r_i2), (&r_i1, &r_i1, &r_i1));
    assert_eq!(r_i1["status"], "deferred");
    assert_eq!(r_i1["live_qualified"], true);
    assert_eq!(r_i1["decision_count"], 1);
    assert_eq!(r_i1["decision_history_count"], 1);
    assert_eq!(r_i1["dns_effect_count"], 0);
    assert_eq!(r_i1["head_effect_count"], 0);
    assert_eq!(r_i1["dispatch_granted"], false);
    assert_eq!(immutable_snapshot(&mut a, run_id, e, c, d1), snap_before);
}

#[ignore]
#[test]
fn native_public_cli_unqualified_host_zero_effects() {
    let _guard = native::qualified_existing_db();
    let mut a = native::admin();
    ensure_0039_then_0040(&mut a);

    let bin = std::env::var("DW_TEST_RUN_BINARY")
        .unwrap_or_else(|_| env!("CARGO_BIN_EXE_duskweave").to_owned());
    let bin_sha = sha256_hex(&std::fs::read(&bin).expect("read duskweave binary"));
    let (e, c, run_id, qref) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    seed_public_qual(&mut a, qref, &bin_sha);
    let now_ms = db_now_ms(&mut a);
    let reg = public_registration_json(e, c, qref, &bin_sha, now_ms / 1000);
    register_campaign(&reg).unwrap();
    let req_v = public_run_request_json(&reg, run_id, qref, &bin_sha, now_ms + 600_000);
    let req_path = run_support::path(&req_v);
    let (_dsn_dir, file_envs) = write_private_file_mode_dsns();

    let mut cmd = std::process::Command::new(&bin);
    cmd.args([
        "m1-run",
        "--input",
        req_path.to_str().unwrap(),
        "--timing-profile",
        PRO_V2_TIMING_PROFILE,
    ]);
    for drop_env in [
        "DEEPSEEK_API_KEY",
        "DW_DATABASE_URL",
        "DW_INFERENCE_BROKER_DATABASE_URL",
        "DW_COGNITION_DATABASE_URL",
        "DW_TRAJECTORY_DATABASE_URL",
        "DW_TERRAIN_DATABASE_URL",
        "DW_STOP_WRITER_DATABASE_URL",
    ] {
        cmd.env_remove(drop_env);
    }
    cmd.env("DW_DATABASE_CONFIG_MODE", "file");
    cmd.env("DW_M1_RUN_CONTROL_ROOT", run_support::control_root());
    for (k, p) in &file_envs {
        cmd.env(k, p);
    }
    let out = cmd.output().expect("spawn duskweave m1-run");
    let _ = std::fs::remove_file(&req_path);
    assert!(!out.status.success(), "unqualified host must refuse m1-run");
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        combined.contains("error=live_host_unavailable")
            || combined.contains("error=live_host_unqualified"),
        "expected closed host qualification refusal, got: {combined}"
    );
    for (tbl, pred, id) in [
        ("execution.autonomous_runs", "run_id=$1", run_id),
        ("execution.live_effect_sessions", "run_id=$1", run_id),
        ("execution.live_dns_results", "run_id=$1", run_id),
        ("execution.live_https_results", "run_id=$1", run_id),
        ("execution.inference_reservations", "campaign_id=$1", c),
        ("execution.inference_calls", "c=$1", c),
        ("cognition.reasoning_decisions", "c=$1", c),
    ] {
        let count: i64 = a
            .query_one(&format!("SELECT count(*) FROM {tbl} WHERE {pred}"), &[&id])
            .unwrap()
            .get(0);
        assert_eq!(
            count, 0,
            "unqualified refusal must leave zero rows in {tbl}"
        );
    }
}
