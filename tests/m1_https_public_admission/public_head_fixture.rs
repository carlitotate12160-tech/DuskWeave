//! Cohesive synthetic public HEAD campaign/DNS intake, decision publication, and feedback helpers.
#![allow(dead_code)]

use crate::native;
use crate::pub_fixture::{
    bind_public_d1_input, broker, db_now_ms, ensure_0039_then_0040, expected_fn_sha256,
    public_registration_json, public_run_request_json, register_campaign, sample_release,
    seed_public_qual,
};
pub(crate) use crate::public_head_decision::{
    PublicProposalProvider, commit_public_decision, drive_d1_select_head,
};
use crate::run_support::LeaseCustodian;
use duskweave::m1_autonomous_context::{AutonomousContext, RunContextBinding};
use duskweave::m1_context::https_loop::{self, PreparedHttpsLoop};
use duskweave::m1_inference_profile::{HTTPS_PUBLIC_RUN_PROFILE, PRO_V2_PROFILE};
use duskweave::m1_run::{RunRecord, RunRequest};
use duskweave::m1_terrain_input::parse_terrain_dns_request;
use duskweave::mission::{CampaignId, EngagementId, MissionRegistered, OperationId};
use duskweave::postgres_m1_run::PgRunStore;
use duskweave::postgres_m1_terrain::PgTerrainStore;
use duskweave::postgres_mission::{PgAllocator, PgContextReader, PgMissionStore};
use duskweave::postgres_terrain_history::record_terrain_history;
use duskweave::registration::{MissionStore, OperationAllocator};
use duskweave::trajectory::HistoryStatus;
use postgres::Client;
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) const SQL_0041: &str =
    include_str!("../../migrations/0041_https_public_head_lineage.sql");
pub(crate) const PUBLIC_TARGET_IPV4: &str = "93.184.216.34";

pub(crate) const FIVE_FUNCTIONS_0041: &[(&str, bool, &str, bool)] = &[
    ("terrain.current_dns_context_view", true, "v", true),
    ("execution.private_live_attempt_bound", true, "s", false),
    (
        "execution.private_live_https_result_shape",
        false,
        "i",
        false,
    ),
    ("execution.live_https_loop_head_reserve", true, "v", true),
    ("execution.block_https_loop_head", true, "v", true),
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

#[allow(clippy::too_many_arguments)]
pub(crate) fn admit_dns_for_asset(
    reg: &Value,
    asset_idx: usize,
    subject: &str,
    source_kind: &str,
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
    let asset = Uuid::parse_str(reg["included_assets"][asset_idx].as_str().unwrap()).unwrap();
    let vantage = Uuid::parse_str(reg["m1_permission"]["vantage_ref"].as_str().unwrap()).unwrap();
    let resolver = reg["m1_permission"]["resolver_ipv4"].as_str().unwrap();
    let dns_json = json!({
        "version": "m1_terrain_dns_observation_v1",
        "engagement_id": e, "campaign_id": c, "operator_ref": op_ref,
        "expected_mission_revision": 1, "goal_ref": goal_ref, "exercise_mode": "blind",
        "correlation_id": Uuid::new_v4(), "source_kind": source_kind,
        "vantage_ref": vantage, "resolver_ipv4": resolver, "subject_name": subject,
        "asset_ref": asset, "expected_claim_revision": expected_rev,
        "perceived_at": perceived_at, "uncertainty_seconds": 1,
        "transport": "udp", "qtype": "A", "qclass": "IN", "rcode": "noerror",
        "truncated": false, "completeness": "complete",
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
        .expect("record dns")
        .expect("admitted dns");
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
    pub lease: Option<LeaseCustodian>,
}

impl PublicCampaign {
    pub(crate) fn finish_lease(&mut self) {
        if let Some(custodian) = self.lease.take() {
            custodian.finish().unwrap();
        }
    }
}

fn init_public_campaign(
    a: &mut Client,
    ttl_seconds: i64,
    with_lease: bool,
    commit_history: bool,
) -> (PublicCampaign, PgRunStore, OperationId, Value) {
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
    let (dns_op, dns_json) = admit_operator_reviewed_dns(
        &reg,
        PUBLIC_TARGET_IPV4,
        ttl_seconds,
        (now_ms / 1000) - 5,
        0,
        commit_history,
    );
    start_registered_campaign(
        e, c, run_id, qref, rel, now_ms, reg, with_lease, dns_op, dns_json,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn start_registered_campaign(
    e: Uuid,
    c: Uuid,
    run_id: Uuid,
    qref: Uuid,
    rel: String,
    now_ms: i64,
    reg: Value,
    with_lease: bool,
    dns_op: OperationId,
    dns_json: Value,
) -> (PublicCampaign, PgRunStore, OperationId, Value) {
    let req_v = public_run_request_json(&reg, run_id, qref, &rel, now_ms + 600_000);
    let req = RunRequest::parse(&serde_json::to_vec(&req_v).unwrap()).unwrap();
    let custodian_client = broker();
    let mut runs = PgRunStore::new(broker());
    assert!(runs.start(&req, &rel).unwrap());
    let rec = runs.inspect(run_id).unwrap();
    let lease = with_lease.then(|| LeaseCustodian::start(&rec, PgRunStore::new(custodian_client)));
    let camp = PublicCampaign {
        e,
        c,
        run_id,
        qref,
        rel,
        now_ms,
        reg,
        req,
        rec,
        lease,
    };
    (camp, runs, dns_op, dns_json)
}

pub(crate) fn setup_public_run(a: &mut Client, ttl_seconds: i64) -> (PublicCampaign, PgRunStore) {
    let (camp, runs, _, _) = init_public_campaign(a, ttl_seconds, true, true);
    (camp, runs)
}

pub(crate) fn setup_public_run_unleased(
    a: &mut Client,
    ttl_seconds: i64,
) -> (PublicCampaign, PgRunStore) {
    let (camp, runs, _, _) = init_public_campaign(a, ttl_seconds, false, true);
    (camp, runs)
}

pub(crate) fn setup_public_run_with_dns(
    a: &mut Client,
    ttl_seconds: i64,
    commit_history: bool,
) -> (PublicCampaign, PgRunStore, OperationId, Value) {
    init_public_campaign(a, ttl_seconds, false, commit_history)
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

pub(crate) fn load_mission(ms: &mut PgMissionStore, e: Uuid, c: Uuid) -> MissionRegistered {
    let mv = ms
        .mission_view(EngagementId(e), CampaignId(c))
        .unwrap()
        .unwrap();
    ms.outbox_event(EngagementId(e), CampaignId(c), mv.operation_id)
        .unwrap()
        .unwrap()
}

pub(crate) fn mission_for(reg: &Value) -> (Uuid, Uuid, MissionRegistered) {
    let e = Uuid::parse_str(reg["engagement_id"].as_str().unwrap()).unwrap();
    let c = Uuid::parse_str(reg["campaign_id"].as_str().unwrap()).unwrap();
    register_campaign(reg).unwrap();
    let mut ms = PgMissionStore::new(native::client("DW_TEST_DATABASE_URL"));
    (e, c, load_mission(&mut ms, e, c))
}

#[allow(clippy::type_complexity)]
pub(crate) fn setup_two_rev_public_run(
    a: &mut Client,
) -> (
    PublicCampaign,
    PgRunStore,
    (OperationId, Value),
    (OperationId, Value),
) {
    let [e, c, run_id, qref] = [(); 4].map(|_| Uuid::new_v4());
    let (rel, now_ms) = (sample_release(), db_now_ms(a));
    seed_public_qual(a, qref, &rel);
    let reg = public_registration_json(e, c, qref, &rel, now_ms / 1000);
    register_campaign(&reg).unwrap();
    let rev1 =
        admit_operator_reviewed_dns(&reg, PUBLIC_TARGET_IPV4, 120, now_ms / 1000 - 5, 0, true);
    let rev2 =
        admit_operator_reviewed_dns(&reg, PUBLIC_TARGET_IPV4, 120, now_ms / 1000 - 3, 1, true);
    let (camp, mut runs, _, _) = start_registered_campaign(
        e,
        c,
        run_id,
        qref,
        rel,
        now_ms,
        reg,
        true,
        rev1.0,
        json!(null),
    );
    let _ = drive_d1_select_head(a, &camp, &mut runs);
    (camp, runs, rev1, rev2)
}

#[derive(Debug, PartialEq)]
pub(crate) struct HeadSnapshot {
    pub ic_cnt: i64,
    pub ob_cnt: i64,
    pub cc_rev: i32,
    pub cc_claim_id: Uuid,
    pub cc_conflicted: bool,
    pub sess_cnt: i64,
    pub attempt: Uuid,
    pub generation: i64,
    pub ctrl_phase: String,
    pub possibly_started: bool,
    pub granted_phase: Option<String>,
    pub phases: Vec<String>,
    pub res_cnt: i64,
    pub fence_gen: i64,
    pub step_cnt: i64,
}

pub(crate) fn attempt_event_phases(a: &mut Client, attempt: Uuid) -> Vec<String> {
    a.query(
        "SELECT phase FROM execution.live_effect_events WHERE attempt=$1 \
         ORDER BY occurred_at_ms, CASE phase WHEN 'reserved' THEN 0 WHEN 'may_start' THEN 1 \
         WHEN 'result_recorded' THEN 2 WHEN 'stopped' THEN 3 WHEN 'closed' THEN 4 ELSE 5 END",
        &[&attempt],
    )
    .unwrap()
    .into_iter()
    .map(|row| row.get(0))
    .collect()
}

pub(crate) fn head_state_snapshot(
    a: &mut Client,
    e: Uuid,
    c: Uuid,
    run_id: Uuid,
    attempt: Uuid,
    subject: &str,
) -> HeadSnapshot {
    let r = a
        .query_one(
            "SELECT (SELECT count(*) FROM terrain.integrity_conflicts WHERE engagement_id=$1 AND campaign_id=$2), \
                    (SELECT count(*) FROM terrain.outbox WHERE engagement_id=$1 AND campaign_id=$2), \
                    cc.claim_revision, cc.claim_id, cc.conflicted, \
                    (SELECT count(*) FROM execution.live_effect_sessions WHERE run_id=$3), \
                    ls.attempt, ls.generation, lc.phase, lc.possibly_started, lc.granted_phase, \
                    (SELECT count(*) FROM execution.live_https_results WHERE run_id=$3), \
                    sf.generation, \
                    (SELECT count(*) FROM execution.https_loop_steps WHERE run_id=$3) \
             FROM terrain.current_claims cc \
             JOIN execution.live_effect_sessions ls ON ls.run_id=$3 AND ls.attempt=$4 \
             JOIN execution.live_effect_control lc ON lc.attempt=ls.attempt \
             JOIN execution.session_fences sf ON sf.engagement_id=$1 AND sf.campaign_id=$2 \
             WHERE cc.engagement_id=$1 AND cc.campaign_id=$2 AND cc.subject_name=$5",
            &[&e, &c, &run_id, &attempt, &subject],
        )
        .unwrap();
    HeadSnapshot {
        ic_cnt: r.get(0),
        ob_cnt: r.get(1),
        cc_rev: r.get(2),
        cc_claim_id: r.get(3),
        cc_conflicted: r.get(4),
        sess_cnt: r.get(5),
        attempt: r.get(6),
        generation: r.get(7),
        ctrl_phase: r.get(8),
        possibly_started: r.get(9),
        granted_phase: r.get(10),
        phases: attempt_event_phases(a, attempt),
        res_cnt: r.get(11),
        fence_gen: r.get(12),
        step_cnt: r.get(13),
    }
}
