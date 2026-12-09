//! Current-public (0042) overlay, corrected D1 binding, ceiling campaigns and saved-call inspection.

use crate::native;
use crate::pub_fixture::{
    ALL_ROLES, broker, can_exec, catalog_row, db_now_ms, expected_fn_sha256,
    public_registration_json, register_campaign, sample_release, seed_public_qual, sha256_hex,
};
use crate::public_head_fixture::{
    PUBLIC_TARGET_IPV4, PublicCampaign, PublicProposalProvider, admit_operator_reviewed_dns,
    ensure_0041, start_registered_campaign,
};
use crate::public_head_protocol::PublicHeadLoopBasis;
use duskweave::m1_autonomous_context::{AutonomousContext, RunContextBinding};
use duskweave::m1_context::https_loop::{self, PreparedHttpsLoop};
use duskweave::m1_inference_profile::{HTTPS_PUBLIC_RUN_PROFILE, PRO_V2_PROFILE};
use duskweave::m1_reasoning::inference::{self, InferenceInput, Receipt, Reservation, Scope};
use duskweave::m1_reasoning::postgres::{Basis, PgBroker, PgDecisionStore};
use duskweave::m1_reasoning::postgres_terrain::TerrainBasis;
use duskweave::m1_reasoning::{inference_intent, request};
use duskweave::m1_run::RunRequest;
use duskweave::mission::{CampaignId, EngagementId, OperationId};
use duskweave::postgres_inference_budget::PgInferenceReservationStore;
use duskweave::postgres_m1_run::PgRunStore;
use duskweave::postgres_mission::{PgAllocator, PgContextReader, PgMissionStore};
use duskweave::postgres_trajectory::PgTrajectory;
use duskweave::registration::OperationAllocator;
use postgres::Client;
use serde_json::Value;
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(crate) const SQL_0042: &str =
    include_str!("../../migrations/0042_public_https_decision_context.sql");
const PACK_FN: &str = "execution.assert_autonomous_pack";
const SNAPSHOT_FN: &str = "execution.public_https_effect_snapshot";

pub(crate) fn is_at_0042(a: &mut Client) -> bool {
    let sql = "SELECT to_regprocedure('execution.public_https_effect_snapshot(uuid,uuid,uuid,uuid)') IS NOT NULL";
    let present: bool = a.query_one(sql, &[]).unwrap().get(0);
    let exact = |a: &mut Client, f| {
        catalog_row(a, f).get::<_, String>(6) == expected_fn_sha256(SQL_0042, f)
    };
    present && exact(a, PACK_FN) && exact(a, SNAPSHOT_FN)
}

/// Apply the exact 0042 overlay over a 0041 database; idempotent for the shared fixture.
pub(crate) fn ensure_0042(a: &mut Client) {
    ensure_0041(a);
    if !is_at_0042(a) {
        a.batch_execute(SQL_0042).expect("apply exact 0042 overlay");
        assert!(is_at_0042(a));
    }
}

/// Prepare through the real reader without binding, so refusals stay observable.
pub(crate) fn prepare_public(
    req: &RunRequest,
    decision: Uuid,
    predecessor: Option<Value>,
) -> duskweave::Res<PreparedHttpsLoop> {
    ensure_0042(&mut native::admin());
    let lb = req.live_binding.as_ref().expect("public live_binding");
    let mission = &req.context.mission;
    let auto = AutonomousContext {
        binding: RunContextBinding {
            engagement_id: EngagementId(mission.engagement_id.0),
            campaign_id: CampaignId(mission.campaign_id.0),
            run_profile: HTTPS_PUBLIC_RUN_PROFILE.into(),
            execution_mode: "live".into(),
            inference_profile: Some(PRO_V2_PROFILE.into()),
            release_sha256: lb.release_sha256.clone(),
            qualification_ref: lb.qualification_ref,
        },
        predecessor,
    };
    let mut reader = PgContextReader::new(broker());
    let (ctx, op) = (&req.context, OperationId(decision));
    https_loop::prepare(&mut reader, ctx, op, req.run_id, &auto)
}

/// Prepare and bind a current-public step input (the D1 and D2 consumers share this path).
pub(crate) fn bind_public_prepared(
    runs: &mut PgRunStore,
    req: &RunRequest,
    decision: Uuid,
    predecessor: Option<Value>,
) -> (PreparedHttpsLoop, String) {
    let prep = prepare_public(req, decision, predecessor).expect("public https_loop::prepare");
    let hash = sha256_hex(&serde_json::to_vec(&req.context).unwrap());
    let m = &req.context.mission;
    let map = &prep.endpoint_map;
    let pack = prep.prepared.utf8().as_bytes();
    let ids = (m.engagement_id.0, m.campaign_id.0, decision, req.run_id);
    let bound = runs.bind_https_input(ids.0, ids.1, ids.2, ids.3, &hash, map, pack);
    bound.unwrap();
    (prep, hash)
}

pub(crate) fn bind_public_d1_input(
    runs: &mut PgRunStore,
    req: &RunRequest,
    d1: Uuid,
) -> (PreparedHttpsLoop, String) {
    bind_public_prepared(runs, req, d1, None)
}

/// A leased public run whose campaign HEAD ceiling is `ceiling` (<= tcp_connections).
pub(crate) fn setup_ceiling_run(
    a: &mut Client,
    ceiling: i64,
    ttl: i64,
) -> (PublicCampaign, PgRunStore) {
    setup_ceiling_run_ips(a, ceiling, ttl, PUBLIC_TARGET_IPV4)
}

/// As `setup_ceiling_run`, with the operator-reviewed DNS answers listed comma-separated.
pub(crate) fn setup_ceiling_run_ips(
    a: &mut Client,
    ceiling: i64,
    ttl: i64,
    ips: &str,
) -> (PublicCampaign, PgRunStore) {
    ensure_0042(a);
    let [e, c, run_id, qref] = [(); 4].map(|_| Uuid::new_v4());
    let (rel, now_ms) = (sample_release(), db_now_ms(a));
    seed_public_qual(a, qref, &rel);
    let mut reg = public_registration_json(e, c, qref, &rel, now_ms / 1000);
    reg["m1_permission"]["campaign_limits"]["head_requests"] = ceiling.into();
    register_campaign(&reg).unwrap();
    let dns = admit_operator_reviewed_dns(&reg, ips, ttl, now_ms / 1000 - 5, 0, true);
    let (camp, runs, _, _) =
        start_registered_campaign(e, c, run_id, qref, rel, now_ms, reg, true, dns.0, dns.1);
    (camp, runs)
}

/// Broker-visible accounting snapshot for `decision` of `run`.
pub(crate) fn snapshot(
    cli: &mut Client,
    ids: [Uuid; 3],
    run: Uuid,
) -> Result<Value, postgres::Error> {
    let sql = "SELECT execution.public_https_effect_snapshot($1,$2,$3,$4)";
    cli.query_one(sql, &[&ids[0], &ids[1], &ids[2], &run])
        .map(|r| r.get(0))
}

pub(crate) fn pack_json(prep: &PreparedHttpsLoop) -> Value {
    serde_json::from_str(prep.prepared.utf8()).unwrap()
}

pub(crate) fn scope_of(pack: &Value) -> Scope {
    let id = |k: &str| Uuid::parse_str(pack[k].as_str().unwrap()).unwrap();
    Scope {
        engagement: id("engagement_id"),
        campaign: id("campaign_id"),
        decision: id("decision_id"),
        mission_revision: pack["mission_revision"].as_u64().unwrap(),
        permission: id("permission_id"),
    }
}

type StoredCall = (String, String, String, String);

/// Stored calls verbatim: pack, configuration, body, binding.
pub(crate) fn stored_calls(a: &mut Client, e: Uuid, c: Uuid, d: Option<Uuid>) -> Vec<StoredCall> {
    let sql = "SELECT p, configuration, body, binding FROM execution.inference_calls \
               WHERE e=$1 AND c=$2 AND ($3::uuid IS NULL OR d=$3) ORDER BY call";
    let rows = a.query(sql, &[&e, &c, &d]).unwrap();
    rows.iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect()
}

/// Stored calls of every campaign except `skip`, kept for before/after upgrade comparison.
pub(crate) fn other_campaign_calls(
    a: &mut Client,
    skip: Uuid,
) -> Vec<(Uuid, Uuid, Vec<StoredCall>)> {
    let sql = "SELECT DISTINCT e, c FROM execution.inference_calls WHERE c <> $1 ORDER BY 1, 2";
    let ids: Vec<(Uuid, Uuid)> = a
        .query(sql, &[&skip])
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let verified = |a: &mut Client, e, c| {
        assert_old_calls_bind(a, e, c);
        stored_calls(a, e, c, None)
    };
    ids.into_iter()
        .map(|(e, c)| (e, c, verified(a, e, c)))
        .collect()
}

/// Every stored call replayed through the production binding verifier; returns the intents.
pub(crate) fn verify_saved_calls(a: &mut Client, e: Uuid, c: Uuid, d: Uuid) -> Vec<Value> {
    let verify = |(p, cfg, body, binding): StoredCall| {
        let intent: Value = serde_json::from_str(&cfg).unwrap();
        let repair = intent["call_role"] == "repair";
        request::verify_binding(&p, &cfg, &body, &binding, repair)
            .expect("stored call must pass binding verification");
        intent
    };
    stored_calls(a, e, c, Some(d))
        .into_iter()
        .map(verify)
        .collect()
}

fn reservation(generation: u64) -> Reservation {
    Reservation {
        generation,
        generation_call: Uuid::from_u128(1),
        repair_call: Uuid::from_u128(2),
        shared_deadline: Instant::now() + Duration::from_secs(60),
    }
}

/// Serialized UTF-8 sizes through the production binder with maximal identity digits:
/// `[pack, generation configuration, repair configuration, preflight bound]`.
pub(crate) fn measure(pack: &[u8]) -> [usize; 4] {
    let scope = scope_of(&serde_json::from_slice(pack).unwrap());
    let res = reservation(u64::MAX);
    let bind = |call, codes: Option<&[&str]>| {
        let bound = inference_intent::bind(&scope, &res, call, pack, codes).unwrap();
        bound.configuration.len()
    };
    let generation = bind(res.generation_call, None);
    let repair = bind(res.repair_call, Some(&["unexpected_view_request"; 8]));
    let bound = inference_intent::preflight(pack, 8192, 16384).unwrap();
    assert!(pack.len() <= 8192 && generation <= bound && repair <= bound && bound <= 16384);
    println!(
        "PUBLIC_CONTEXT_BYTES pack={} generation={generation} repair={repair} bound={bound}",
        pack.len()
    );
    [pack.len(), generation, repair, bound]
}

/// Stored-intent configuration for the generation call, as the production binder builds it.
pub(crate) fn intent_cfg(pack: &[u8]) -> Value {
    let scope = scope_of(&serde_json::from_slice(pack).unwrap());
    let res = reservation(1);
    let bound = inference_intent::bind(&scope, &res, res.generation_call, pack, None).unwrap();
    serde_json::from_slice(&bound.configuration).unwrap()
}

/// Envelope and manifest mutations the SQL admission must refuse: (label, pointer, replacement).
const EFF: &str = "/remaining_capacity/effects";
#[rustfmt::skip]
pub(crate) const ENVELOPE_MUTATIONS: &[(&str, &str, Option<&str>)] = &[
    ("stripped", EFF, None),
    ("unknown_version", "/remaining_capacity/effects/version", Some("\"v2\"")),
    ("extra_key", "/remaining_capacity/effects/extra", Some("1")),
    ("missing_key", "/remaining_capacity/effects/head/remaining", None),
    ("string_number", "/remaining_capacity/effects/head/run_charged", Some("\"0\"")),
    ("negative_number", "/remaining_capacity/effects/head/run_charged", Some("-1")),
    ("fractional_number", "/remaining_capacity/effects/head/run_limit", Some("2.5")),
    ("remaining_arithmetic", "/remaining_capacity/effects/head/remaining", Some("1")),
    ("campaign_limit", "/remaining_capacity/effects/head/campaign_limit", Some("3")),
    ("step_index", "/remaining_capacity/effects/step_index", Some("2")),
    ("evaluated_at", "/remaining_capacity/effects/evaluated_at", Some("1")),
    ("new_episode_flag", "/remaining_capacity/effects/episodes/new_episode_required", Some("false")),
    ("run_deadline", "/remaining_capacity/effects/run_deadline_at_ms", Some("1")),
    ("authority_until", "/remaining_capacity/effects/authority_until_ms", Some("1")),
    ("reservation_granted", "/remaining_capacity/reservation_granted", Some("true")),
    ("dns_advertised", "/manifests/0/availability", Some("\"qualified\"")),
    ("head_misstated", "/manifests/1/availability", Some("\"budget_exhausted\"")),
];

/// Calls the unchanged pack admission as the Broker login through a test-only definer
/// wrapper (the function itself is executable by no role); the wrapper schema lives only
/// in the disposable test database.
pub(crate) struct AdmissionProbe(Client);

impl AdmissionProbe {
    pub(crate) fn new(a: &mut Client) -> Self {
        a.batch_execute(
            "CREATE SCHEMA IF NOT EXISTS dw_probe; \
             CREATE OR REPLACE FUNCTION dw_probe.chk(e uuid, c uuid, d uuid, p jsonb, cfg jsonb) \
             RETURNS void LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp \
             AS $$ SELECT execution.assert_autonomous_pack(e, c, d, p, cfg) $$; \
             GRANT USAGE ON SCHEMA dw_probe TO dw_m1_broker; \
             GRANT EXECUTE ON FUNCTION dw_probe.chk(uuid, uuid, uuid, jsonb, jsonb) TO dw_m1_broker;",
        )
        .expect("test-only admission wrapper");
        Self(broker())
    }

    pub(crate) fn check(
        &mut self,
        ids: [Uuid; 3],
        pack: &Value,
        cfg: &Value,
    ) -> Result<(), String> {
        let sql = "SELECT dw_probe.chk($1,$2,$3,$4,$5)";
        let sent = self
            .0
            .query_one(sql, &[&ids[0], &ids[1], &ids[2], pack, cfg]);
        sent.map(|_| ()).map_err(|e| {
            let db = e.as_db_error();
            db.map_or_else(|| e.to_string(), |d| d.message().to_owned())
        })
    }
}

/// Catalog and ACL contract of the new Broker-only accounting port.
pub(crate) fn assert_port_acl(a: &mut Client) {
    let row = catalog_row(a, SNAPSHOT_FN);
    let (cfg, oid): (Vec<String>, u32) = (row.get(2), row.get(5));
    assert!(row.get::<_, bool>(0), "security definer");
    assert_eq!(row.get::<_, String>(1), "s", "STABLE");
    assert!(cfg.iter().any(|c| c == "search_path=pg_catalog, pg_temp"));
    assert!(
        !row.get::<_, bool>(3) && !row.get::<_, bool>(7),
        "PUBLIC/pg_roles"
    );
    let owner: u32 = catalog_row(a, "execution.run_record").get(4);
    assert_eq!(row.get::<_, u32>(4), owner);
    for role in ALL_ROLES {
        assert_eq!(can_exec(a, role, oid), *role == "dw_m1_broker", "{role}");
    }
    let siblings = [
        "DW_TEST_DATABASE_URL",
        "DW_COGNITION_DATABASE_URL",
        "DW_TERRAIN_DATABASE_URL",
        "DW_TRAJECTORY_DATABASE_URL",
        "DW_STOP_WRITER_DATABASE_URL",
    ];
    for var in siblings {
        let id = Uuid::from_u128(7);
        let err = snapshot(&mut native::client(var), [id; 3], id).expect_err(var);
        assert_eq!(
            err.code(),
            Some(&postgres::error::SqlState::INSUFFICIENT_PRIVILEGE)
        );
    }
}

/// Row counts of the history-bearing tables an upgrade must leave untouched.
pub(crate) fn table_counts(a: &mut Client) -> [i64; 5] {
    let row = a
        .query_one(
            "SELECT (SELECT count(*) FROM execution.autonomous_runs), \
                    (SELECT count(*) FROM execution.https_loop_steps), \
                    (SELECT count(*) FROM execution.live_effect_sessions), \
                    (SELECT count(*) FROM cognition.reasoning_decisions), \
                    (SELECT count(*) FROM trajectory.reasoning_history)",
            &[],
        )
        .unwrap();
    std::array::from_fn(|i| row.get(i))
}

/// Body digest of every procedure in the project schemas, keyed by signature.
pub(crate) fn proc_digests(a: &mut Client) -> std::collections::BTreeMap<String, String> {
    let sql = "SELECT n.nspname || '.' || p.proname || '(' || pg_catalog.oidvectortypes(p.proargtypes) || ')', \
               encode(sha256(convert_to(replace(p.prosrc, E'\\r\\n', E'\\n'), 'UTF8')), 'hex') \
               FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
               WHERE n.nspname IN ('mission','trajectory','execution','cognition','terrain')";
    let rows = a.query(sql, &[]).unwrap();
    rows.into_iter().map(|r| (r.get(0), r.get(1))).collect()
}

/// Every old decision's stored calls verify, and its rebuilt repair intent still binds in SQL.
pub(crate) fn assert_old_calls_bind(a: &mut Client, e: Uuid, c: Uuid) -> usize {
    let sql = "SELECT DISTINCT d FROM execution.inference_calls WHERE e=$1 AND c=$2";
    let decisions: Vec<Uuid> = a
        .query(sql, &[&e, &c])
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    for d in &decisions {
        let pack = verify_saved_calls(a, e, c, *d);
        assert!(!pack.is_empty());
        let (pack, ..) = stored_calls(a, e, c, Some(*d)).remove(0);
        let sql = "SELECT generation, generation_call_id, repair_call_id \
                   FROM execution.inference_reservations \
                   WHERE engagement_id=$1 AND campaign_id=$2 AND operation_id=$3 AND record_revision=1";
        let row = a.query_one(sql, &[&e, &c, d]).unwrap();
        let res = Reservation {
            generation: row.get::<_, i64>(0) as u64,
            generation_call: row.get(1),
            repair_call: row.get(2),
            shared_deadline: Instant::now() + Duration::from_secs(60),
        };
        let scope = scope_of(&serde_json::from_str(&pack).unwrap());
        let codes = Some(&["proposal_shape"][..]);
        let rep =
            inference_intent::bind(&scope, &res, res.repair_call, pack.as_bytes(), codes).unwrap();
        let cfg = std::str::from_utf8(&rep.configuration).unwrap();
        let sql = "SELECT execution.genai_binding_valid($1,$2,$3,$4,$5,$6,'',$7)";
        let ok: bool = a
            .query_one(
                sql,
                &[&e, &c, d, &res.repair_call, &pack, &cfg, &rep.digest],
            )
            .unwrap()
            .get(0);
        assert!(ok, "old repair intent must still bind");
    }
    decisions.len()
}

/// Run one real inference without asserting its disposition, for refusal observation.
pub(crate) fn infer_unchecked(
    a: &mut Client,
    camp: &PublicCampaign,
    decision: Uuid,
    bound: (&PreparedHttpsLoop, String),
    provider: &mut PublicProposalProvider,
) -> Receipt {
    let (prep, input_hash) = bound;
    let pack = prep.prepared.utf8().as_bytes();
    let pack_val: Value = serde_json::from_slice(pack).unwrap();
    let scope = scope_of(&pack_val);
    let ids = pack_val["references"].as_array().unwrap().iter();
    let references = ids
        .filter_map(|r| r["id"].as_str().map(str::to_owned))
        .collect();
    let sql = "SELECT execution.inference_window_ms($1,$2,$3)";
    let window: i64 = broker()
        .query_one(sql, &[&camp.e, &camp.c, &decision])
        .unwrap()
        .get(0);
    let deadline = Instant::now() + Duration::from_millis(window as u64);
    let mut pg_broker = PgBroker {
        client: broker(),
        mission: PgMissionStore::new(native::client("DW_TEST_DATABASE_URL")),
        reservations: PgInferenceReservationStore::new(broker()),
        request: camp.req.context.mission.clone(),
        deadline,
    };
    let mission = Basis {
        client: broker(),
        scope: scope.clone(),
        references,
        deadline,
    };
    let dependencies = prep.prepared.terrain_dependencies().to_vec();
    let mut basis = PublicHeadLoopBasis(TerrainBasis {
        mission,
        dependencies,
    });
    let cognition = native::client("DW_COGNITION_DATABASE_URL");
    let mut store = PgDecisionStore {
        client: cognition,
        input_hash,
    };
    let mut history = PgTrajectory::new(native::client("DW_TRAJECTORY_DATABASE_URL"));
    let mut alloc = PgAllocator::new(native::client("DW_TEST_DATABASE_URL"));
    let event_id = alloc.allocate().unwrap();
    let occurred_at_ms = db_now_ms(a) as u64;
    let input = InferenceInput {
        scope: &scope,
        pack,
        event_id,
        occurred_at_ms,
        source_mode: "blind".into(),
    };
    inference::infer(
        &mut pg_broker,
        provider,
        &mut basis,
        &mut store,
        &mut history,
        input,
    )
}

/// `[run_charged, campaign_charged, remaining]` for `head` or `episodes`.
pub(crate) fn counts(snap: &Value, key: &str) -> [i64; 3] {
    ["run_charged", "campaign_charged", "remaining"].map(|k| snap[key][k].as_i64().unwrap())
}

pub(crate) fn assert_counts(snap: &Value, head: [i64; 3], episodes: [i64; 3], new_episode: bool) {
    assert_eq!(counts(snap, "head"), head, "{snap}");
    assert_eq!(counts(snap, "episodes"), episodes, "{snap}");
    assert_eq!(snap["episodes"]["new_episode_required"], new_episode);
}

/// The stored call must carry the corrected semantics and keep the template identity.
pub(crate) fn assert_corrected_call(intent: &Value, head_offered: bool) {
    let text = intent["instructions"].as_str().unwrap();
    for needle in [
        "DNS is unavailable in this run",
        "operator-supplied DNS intake",
        "not access, a foothold, whole-host reachability or objective fulfillment",
        "effects holds separate HEAD and episode capacity",
        "is not a reservation or grant",
    ] {
        assert!(text.contains(needle), "missing: {needle}");
    }
    assert!(!text.contains("dns_once_if_stale"));
    let schema = serde_json::to_string(&intent["schema"]).unwrap();
    assert!(!schema.contains("dns_once_if_stale") && !schema.contains("dns_udp"));
    assert_eq!(schema.contains("https-head-v1"), head_offered, "{schema}");
    assert_eq!(intent["template_version"], "m1-https-loop-v1");
    assert_eq!(intent["schema_version"], "m1_https_loop_v1");
}
