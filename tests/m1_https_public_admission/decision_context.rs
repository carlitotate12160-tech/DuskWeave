//! Corrected public HTTPS decision context: producer -> pack/template -> SQL admission -> saved call.
use crate::decision_context_fixture::{
    AdmissionProbe, ENVELOPE_MUTATIONS, SQL_0042, assert_corrected_call, assert_counts,
    assert_old_calls_bind, assert_port_acl, bind_public_d1_input, ensure_0042, infer_unchecked,
    intent_cfg, is_at_0042, measure, other_campaign_calls, pack_json, prepare_public, proc_digests,
    setup_ceiling_run, setup_ceiling_run_ips, snapshot, stored_calls, table_counts,
    verify_saved_calls,
};
use crate::pub_fixture::{assert_db_raise, broker, db_now_ms, defer_proposal_json};
use crate::public_head_fixture::{
    PUBLIC_TARGET_IPV4, PublicCampaign, PublicProposalProvider, bind_public_step_input,
    commit_public_decision, drive_d1_select_head, ensure_0041, setup_public_run,
    setup_public_run_unleased, start_registered_campaign,
};
use crate::public_head_protocol::{deliver_head_and_complete_acq1, run_public_head_step};
use crate::{https_support, native};
use duskweave::m1_context::https_loop::PreparedHttpsLoop;
use duskweave::m1_https::ipc::HttpsOutcome;
use duskweave::m1_run::RunPhase;
use duskweave::mission::OperationId;
use duskweave::postgres_m1_run::PgRunStore;
use duskweave::postgres_m1_run::https_loop::StepAction;
use postgres::Client;
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

fn effects(pack: &Value) -> &Value {
    &pack["remaining_capacity"]["effects"]
}

fn avail<'a>(pack: &'a Value, reference: &str) -> &'a Value {
    let all = pack["manifests"].as_array().unwrap();
    &all.iter().find(|m| m["reference"] == reference).unwrap()["availability"]
}

fn start_decision(runs: &mut PgRunStore, camp: &PublicCampaign, phase: RunPhase) {
    runs.start_phase(camp.run_id, phase).unwrap();
    runs.claim_phase(camp.run_id, phase, &camp.rel).unwrap();
}

fn reserve_head(run: Uuid, step: i32) -> Result<Value, postgres::Error> {
    let sql = "SELECT execution.live_https_loop_head_reserve($1,$2)";
    broker().query_one(sql, &[&run, &step]).map(|r| r.get(0))
}

#[ignore]
#[test]
fn native_public_d1_corrected_context_first_proof() {
    let _guard = native::qualified_existing_db();
    let mut a = native::admin();
    ensure_0042(&mut a);
    let (mut camp, mut runs) = setup_public_run(&mut a, 120);
    start_decision(&mut runs, &camp, RunPhase::DecisionOne);
    let d1 = runs.https_step(camp.run_id, 1).unwrap().decision_id;
    let (prep, hash) = bind_public_d1_input(&mut runs, &camp.req, d1);
    let pack = pack_json(&prep);
    let eff = effects(&pack);
    assert_eq!(eff["version"], "m1_public_https_effect_snapshot_v1");
    assert_eq!(eff["evaluated_at"], pack["evaluated_at"]);
    assert_eq!(
        (&eff["step_index"], &eff["head"]["run_limit"]),
        (&json!(1), &json!(2))
    );
    assert_counts(eff, [0, 0, 2], [0, 0, 3], true);
    assert_eq!(eff["head"]["campaign_limit"], 2);
    assert_eq!(eff["run_deadline_at_ms"], camp.now_ms + 600_000);
    assert_eq!(eff["authority_until_ms"], eff["run_deadline_at_ms"]);
    assert_eq!(pack["remaining_capacity"]["reservation_granted"], false);
    assert_eq!(avail(&pack, "dns_udp"), "unavailable");
    assert_eq!(avail(&pack, "https-head-v1"), "qualified");
    let refs = pack["references"].as_array().unwrap();
    let source = |id: &str| refs.iter().find(|r| r["id"] == id).unwrap()["source"].clone();
    assert_eq!(source("terrain_0"), "operator_reviewed_dns");
    assert_eq!(source("endpoint_0"), "issued_endpoint_binding");
    measure(prep.prepared.utf8().as_bytes());

    let mut prov = PublicProposalProvider::d1_head();
    let phase = RunPhase::DecisionOne;
    let (receipt, ..) = commit_public_decision(
        &mut a,
        &camp,
        &mut runs,
        phase,
        d1,
        (&prep, hash),
        &mut prov,
    );
    assert_eq!(receipt.proposal_disposition, "validated_proposal");
    let calls = verify_saved_calls(&mut a, camp.e, camp.c, d1);
    assert_eq!(calls.len(), 1);
    assert_corrected_call(&calls[0], true);
    camp.finish_lease();
}

#[ignore]
#[test]
fn native_public_head_ceiling_one_accounting_and_cross_scope() {
    let _guard = native::qualified_existing_db();
    let mut a = native::admin();
    let (mut camp, mut runs) = setup_ceiling_run(&mut a, 1, 120);
    let (d1_prep, ..) = drive_d1_select_head(&mut a, &camp, &mut runs);
    assert_counts(effects(&pack_json(&d1_prep)), [0, 0, 1], [0, 0, 3], true);
    let step = |runs: &mut PgRunStore, n| runs.https_step(camp.run_id, n).unwrap().decision_id;
    let (d1, d2) = (step(&mut runs, 1), step(&mut runs, 2));
    let mut brk = broker();
    let mut at = |d: Uuid| snapshot(&mut brk, [camp.e, camp.c, d], camp.run_id).unwrap();
    assert_counts(&at(d2), [0, 0, 1], [0, 0, 3], true);
    reserve_head(camp.run_id, 1).unwrap();
    // Reserved, never started: charged exactly as 0041 admission charges it.
    let (s1, s2) = (at(d1), at(d2));
    assert_counts(&s2, [1, 1, 0], [1, 1, 2], true);
    assert_counts(&s1, [1, 1, 0], [1, 1, 2], false);
    assert_eq!(
        (&s1["step_index"], &s2["step_index"]),
        (&json!(1), &json!(2))
    );

    // Another campaign is unaffected, and a foreign scope tuple is refused, not answered.
    let (mut other, mut other_runs) = setup_ceiling_run(&mut a, 1, 120);
    start_decision(&mut other_runs, &other, RunPhase::DecisionOne);
    let od1 = other_runs.https_step(other.run_id, 1).unwrap().decision_id;
    let o = snapshot(&mut brk, [other.e, other.c, od1], other.run_id).unwrap();
    assert_counts(&o, [0, 0, 1], [0, 0, 3], true);
    assert!(snapshot(&mut brk, [camp.e, camp.c, od1], camp.run_id).is_err());
    other.finish_lease();
    camp.finish_lease();
}

const MAX_ENDPOINT_SET: &str = "93.184.216.34,93.184.216.35,93.184.216.36,93.184.216.37";

struct StepTwo {
    camp: PublicCampaign,
    runs: PgRunStore,
    d2: Uuid,
    prep: PreparedHttpsLoop,
    hash: String,
}

impl StepTwo {
    /// One real HEAD attempt and predecessor feedback later, prepare the corrected D2 pack.
    fn drive(a: &mut Client, ceiling: i64) -> Self {
        Self::drive_with(a, ceiling, PUBLIC_TARGET_IPV4)
    }

    fn drive_with(a: &mut Client, ceiling: i64, ips: &str) -> Self {
        let (camp, mut runs) = setup_ceiling_run_ips(a, ceiling, 120, ips);
        let _ = drive_d1_select_head(a, &camp, &mut runs);
        let _ = run_public_head_step(a, camp.run_id, HttpsOutcome::HeadResponse, 200);
        let _ = deliver_head_and_complete_acq1(&mut runs, camp.run_id, true);
        start_decision(&mut runs, &camp, RunPhase::DecisionTwo);
        let pred = runs.https_predecessor(camp.run_id, 2).unwrap();
        let d2 = runs.https_step(camp.run_id, 2).unwrap().decision_id;
        let (prep, hash) = bind_public_step_input(&mut runs, &camp.req, d2, pred);
        Self {
            camp,
            runs,
            d2,
            prep,
            hash,
        }
    }

    fn commit(&mut self, a: &mut Client, prov: &mut PublicProposalProvider) {
        let bound = (&self.prep, self.hash.clone());
        let phase = RunPhase::DecisionTwo;
        let _ = commit_public_decision(a, &self.camp, &mut self.runs, phase, self.d2, bound, prov);
    }

    /// Resolve the committed D2 action, protect step 3 and enter the second acquisition phase.
    fn enter_acquisition_two(&mut self) {
        let act = self
            .runs
            .resolve_https_step_action(&self.camp.rec, 2)
            .unwrap();
        assert!(matches!(act, StepAction::AcquireHead { step_index: 2, .. }));
        self.runs
            .protect_next_decision(self.camp.run_id, 2)
            .unwrap();
        start_decision(&mut self.runs, &self.camp, RunPhase::AcquisitionTwo);
    }
}

fn d2_head_proposal() -> PublicProposalProvider {
    let mut p = PublicProposalProvider::d2_defer();
    p.proposal["hypothesis"] = json!("A second bounded HEAD on endpoint_0 follows feedback.");
    p.proposal["next_intent"] = json!({"category": "validate",
        "references": ["asset_0", "endpoint_0"],
        "manifest_reference": "https-head-v1", "dependency_refresh": "none"});
    p
}

#[ignore]
#[test]
fn native_public_run_cap_two_episodes_and_feedback_context() {
    let _guard = native::qualified_existing_db();
    let mut a = native::admin();
    // The full four-endpoint set is the largest reference set a public pack can issue.
    let mut s = StepTwo::drive_with(&mut a, 2, MAX_ENDPOINT_SET);
    let pack = pack_json(&s.prep);
    let refs = pack["references"].as_array().unwrap();
    let endpoints = refs
        .iter()
        .filter(|r| r["id"].as_str().unwrap().starts_with("endpoint_"));
    assert_eq!(endpoints.count(), 4, "{refs:?}");
    assert_counts(effects(&pack), [1, 1, 1], [1, 1, 2], true);
    assert_eq!(avail(&pack, "https-head-v1"), "qualified");
    assert_eq!(
        pack["predecessor"]["selected_endpoint_reference"],
        "endpoint_0"
    );
    measure(s.prep.prepared.utf8().as_bytes());
    s.commit(&mut a, &mut d2_head_proposal());
    s.enter_acquisition_two();
    reserve_head(s.camp.run_id, 2).unwrap();
    let d3 = s.runs.https_step(s.camp.run_id, 3).unwrap().decision_id;
    let snap = snapshot(&mut broker(), [s.camp.e, s.camp.c, d3], s.camp.run_id).unwrap();
    // Run cap 2 reached while the campaign ceiling (2) is also consumed.
    assert_eq!(snap["step_index"], 3);
    assert_counts(&snap, [2, 2, 0], [2, 2, 1], true);
    s.camp.finish_lease();
}

#[ignore]
#[test]
fn native_public_exhausted_head_context_and_schema_bypass() {
    let _guard = native::qualified_existing_db();
    let mut a = native::admin();
    let mut s = StepTwo::drive(&mut a, 1);
    let pack = pack_json(&s.prep);
    assert_counts(effects(&pack), [1, 1, 0], [1, 1, 2], true);
    assert_eq!(avail(&pack, "dns_udp"), "unavailable");
    assert_eq!(avail(&pack, "https-head-v1"), "budget_exhausted");
    measure(s.prep.prepared.utf8().as_bytes());
    s.commit(&mut a, &mut PublicProposalProvider::d2_defer());
    let calls = verify_saved_calls(&mut a, s.camp.e, s.camp.c, s.d2);
    assert_eq!(calls.len(), 1);
    assert_corrected_call(&calls[0], false);
    s.camp.finish_lease();

    // A proposal that bypasses the schema is judged by the unchanged final admission.
    // Recorded finding: the proposal layer does not read manifest availability, so the
    // proposal and its HEAD action are admitted; the HEAD admission itself refuses.
    let mut b = StepTwo::drive(&mut a, 1);
    let bound = (&b.prep, b.hash.clone());
    let receipt = infer_unchecked(&mut a, &b.camp, b.d2, bound, &mut d2_head_proposal());
    assert_eq!(receipt.proposal_disposition, "validated_proposal");
    b.runs
        .complete_phase(b.camp.run_id, RunPhase::DecisionTwo)
        .unwrap();
    b.enter_acquisition_two();
    let refused = reserve_head(b.camp.run_id, 2).expect_err("exhausted HEAD must be refused");
    assert_db_raise(
        refused,
        "live_head_exhausted",
        "schema-bypassing HEAD proposal",
    );
    let sql = "SELECT count(*) FROM execution.live_effect_sessions WHERE run_id=$1";
    let sessions: i64 = a.query_one(sql, &[&b.camp.run_id]).unwrap().get(0);
    assert_eq!(sessions, 1, "only the first HEAD attempt exists");
    b.camp.finish_lease();
}

#[ignore]
#[test]
fn native_public_later_run_inherits_campaign_head_charge() {
    let _guard = native::qualified_existing_db();
    let mut a = native::admin();
    let mut s = StepTwo::drive(&mut a, 1);
    s.commit(&mut a, &mut PublicProposalProvider::d2_defer());
    let act = s.runs.resolve_https_step_action(&s.camp.rec, 2).unwrap();
    let StepAction::Terminal {
        step_index: 2,
        reason,
    } = act
    else {
        panic!("expected terminal D2 defer");
    };
    s.camp.finish_lease();
    s.runs
        .terminate_https_loop(s.camp.run_id, 2, reason)
        .unwrap();

    let c = &s.camp;
    let now_ms = db_now_ms(&mut a);
    let (mut next, mut runs2, _, _) = start_registered_campaign(
        c.e,
        c.c,
        Uuid::new_v4(),
        c.qref,
        c.rel.clone(),
        now_ms,
        c.reg.clone(),
        true,
        OperationId(Uuid::nil()),
        json!(null),
    );
    start_decision(&mut runs2, &next, RunPhase::DecisionOne);
    let d1 = runs2.https_step(next.run_id, 1).unwrap().decision_id;
    let (prep, _) = bind_public_d1_input(&mut runs2, &next.req, d1);
    let pack = pack_json(&prep);
    // This run charged nothing itself, yet the campaign ceiling is already consumed.
    assert_counts(effects(&pack), [0, 1, 0], [0, 1, 2], true);
    assert_eq!(avail(&pack, "https-head-v1"), "budget_exhausted");
    next.finish_lease();
}

#[ignore]
#[test]
fn native_public_stale_endpoint_is_not_permission() {
    let _guard = native::qualified_existing_db();
    let mut a = native::admin();
    // Prepared after expiry: the premise is no longer offered as an executable HEAD.
    let (mut late, mut late_runs) = setup_ceiling_run(&mut a, 2, 7);
    std::thread::sleep(Duration::from_secs(3));
    start_decision(&mut late_runs, &late, RunPhase::DecisionOne);
    let ld1 = late_runs.https_step(late.run_id, 1).unwrap().decision_id;
    let (prep, hash) = bind_public_d1_input(&mut late_runs, &late.req, ld1);
    let lp = pack_json(&prep);
    assert_eq!(avail(&lp, "https-head-v1"), "stale_premise");
    measure(prep.prepared.utf8().as_bytes());
    let refs = lp["references"].as_array().unwrap();
    assert_eq!(
        refs.iter().find(|r| r["id"] == "endpoint_0").unwrap()["freshness"],
        "expired"
    );
    let mut deferral = PublicProposalProvider::d1_head();
    deferral.proposal = defer_proposal_json();
    deferral.proposal["references"] = json!(["mission"]);
    deferral.proposal["next_intent"]["references"] = json!(["mission"]);
    // Recorded finding: an expired premise is refused for every reference, even a defer.
    let receipt = infer_unchecked(&mut a, &late, ld1, (&prep, hash), &mut deferral);
    assert_eq!(receipt.proposal_disposition, "reference_ineligible");
    assert_corrected_call(&verify_saved_calls(&mut a, late.e, late.c, ld1)[0], false);
    late.finish_lease();

    // Qualified when prepared, expired before the effect: the actual admission refuses.
    let (mut early, mut runs) = setup_ceiling_run(&mut a, 2, 12);
    start_decision(&mut runs, &early, RunPhase::DecisionOne);
    let d1 = runs.https_step(early.run_id, 1).unwrap().decision_id;
    let (prep, hash) = bind_public_d1_input(&mut runs, &early.req, d1);
    let pack = pack_json(&prep);
    assert_eq!(avail(&pack, "https-head-v1"), "qualified");
    let refs = pack["references"].as_array().unwrap();
    let valid_until = refs.iter().find(|r| r["id"] == "endpoint_0").unwrap()["valid_until"]
        .as_i64()
        .unwrap();
    let mut prov = PublicProposalProvider::d1_head();
    let phase = RunPhase::DecisionOne;
    let _ = commit_public_decision(
        &mut a,
        &early,
        &mut runs,
        phase,
        d1,
        (&prep, hash),
        &mut prov,
    );
    let act = runs.resolve_https_step_action(&early.rec, 1).unwrap();
    assert!(matches!(act, StepAction::AcquireHead { step_index: 1, .. }));
    runs.protect_next_decision(early.run_id, 1).unwrap();
    start_decision(&mut runs, &early, RunPhase::AcquisitionOne);
    while db_now_ms(&mut a) <= valid_until * 1000 + 50 {
        std::thread::sleep(Duration::from_millis(200));
    }
    let err = reserve_head(early.run_id, 1).expect_err("expired premise must not become an effect");
    assert_db_raise(
        err,
        "live_premise_ineligible",
        "expired premise at HEAD admission",
    );
    let sql = "SELECT count(*) FROM execution.live_effect_sessions WHERE run_id=$1";
    assert_eq!(
        a.query_one(sql, &[&early.run_id]).unwrap().get::<_, i64>(0),
        0
    );
    early.finish_lease();
}

#[ignore]
#[test]
fn native_public_envelope_refusals_and_port_contract() {
    let _guard = native::qualified_existing_db();
    let mut a = native::admin();
    ensure_0042(&mut a);
    crate::decision_context_fixture::assert_port_acl(&mut a);
    let (mut camp, mut runs) = setup_public_run(&mut a, 120);
    start_decision(&mut runs, &camp, RunPhase::DecisionOne);
    let d1 = runs.https_step(camp.run_id, 1).unwrap().decision_id;
    let (prep, _) = bind_public_d1_input(&mut runs, &camp.req, d1);
    let pack = pack_json(&prep);
    let cfg = intent_cfg(prep.prepared.utf8().as_bytes());
    let mut probe = AdmissionProbe::new(&mut a);
    let mut check = |p: &Value| probe.check([camp.e, camp.c, d1], p, &cfg);
    check(&pack).expect("unmutated corrected pack is admitted");
    for (label, pointer, value) in ENVELOPE_MUTATIONS {
        let mut bad = pack.clone();
        let (parent, key) = pointer.rsplit_once('/').unwrap();
        let holder = bad.pointer_mut(parent).unwrap();
        match value {
            Some(v) => holder[key] = serde_json::from_str(v).unwrap(),
            None => drop(holder.as_object_mut().unwrap().remove(key)),
        }
        let msg = check(&bad).expect_err(label);
        assert_eq!(msg, "run_pack_binding_refused", "{label}");
    }
    // An unavailable snapshot refuses preparation instead of substituting defaults.
    assert!(snapshot(&mut broker(), [camp.e, camp.c, d1], Uuid::new_v4()).is_err());
    camp.finish_lease();
    let (late, _) = setup_public_run_unleased(&mut a, 120);
    std::thread::sleep(Duration::from_secs(3));
    let step = PgRunStore::new(broker())
        .https_step(late.run_id, 1)
        .unwrap()
        .decision_id;
    assert!(prepare_public(&late.req, step, None).is_err());
}

#[ignore]
#[test]
fn fresh_0041_to_0042_preserves_empty_state() {
    let _guard = native::qualified_existing_db();
    let mut a = native::admin();
    ensure_0041(&mut a);
    assert!(!is_at_0042(&mut a), "fresh upgrade must start before 0042");
    assert_eq!(table_counts(&mut a), [0; 5]);
    let before = proc_digests(&mut a);
    a.batch_execute(SQL_0042).expect("apply exact 0042");
    assert!(is_at_0042(&mut a));
    assert_eq!(table_counts(&mut a), [0; 5]);
    assert_port_acl(&mut a);
    let after = proc_digests(&mut a);
    let changed: Vec<_> = after
        .iter()
        .filter(|(k, v)| before.get(*k) != Some(*v))
        .collect();
    assert_eq!(changed.len(), 2, "unexpected changed procs: {changed:?}");
    println!("FRESH_0041_TO_0042_WITNESS changed={}", changed.len());
}

#[ignore]
#[test]
fn populated_0041_to_0042_preserves_history() {
    let _guard = native::qualified_existing_db();
    let mut a = native::admin();
    ensure_0041(&mut a);
    assert!(!is_at_0042(&mut a), "needs a pre-0042 DB");
    let (_srv, reqs) = https_support::start_server(https_support::principal_witness_proposal);
    let q = https_support::registered_with(0xf402, |_| {});
    let uuid = |v: &Value| Uuid::parse_str(v.as_str().unwrap()).unwrap();
    let m = &q["context"]["mission"];
    let (run_id, e, c) = (
        uuid(&q["run_id"]),
        uuid(&m["engagement_id"]),
        uuid(&m["campaign_id"]),
    );
    let (ok, receipt) = https_support::run_cli(&q);
    assert!(ok && receipt["status"] == "completed", "{receipt}");
    assert_eq!(reqs.lock().unwrap().len(), 4);
    let (counts, calls) = (table_counts(&mut a), stored_calls(&mut a, e, c, None));
    assert_eq!(calls.len(), 4);
    let charged = |a: &mut Client| -> Value {
        let sql = "SELECT execution.inference_capacity_snapshot($1,$2)->'charged'";
        a.query_one(sql, &[&e, &c]).unwrap().get(0)
    };
    let charged_before = charged(&mut a);
    assert_eq!(assert_old_calls_bind(&mut a, e, c), 4);
    // Calls another binary stored before this one (for example a pre-0042 public run).
    let others = other_campaign_calls(&mut a, c);

    a.batch_execute(SQL_0042).expect("apply 0042");
    assert!(is_at_0042(&mut a));
    assert_port_acl(&mut a);
    assert_eq!(table_counts(&mut a), counts);
    assert_eq!(
        stored_calls(&mut a, e, c, None),
        calls,
        "calls byte-identical"
    );
    assert_eq!(assert_old_calls_bind(&mut a, e, c), 4);
    assert_eq!(
        other_campaign_calls(&mut a, c),
        others,
        "others byte-identical"
    );
    assert_eq!(charged(&mut a), charged_before);
    let id = run_id.to_string();
    let (ok1, r1) = https_support::cli(&["m1-run-recover", "--run", &id]);
    let (ok2, r2) = https_support::cli(&["m1-run-recover", "--run", &id]);
    let (ok3, r3) = https_support::cli(&["m1-run-inspect", "--run", &id]);
    assert!(ok1 && ok2 && ok3);
    assert_eq!((&r1, &r2, &r3), (&receipt, &receipt, &receipt));
    assert_eq!(reqs.lock().unwrap().len(), 4, "no replay on recovery");
    println!(
        "POPULATED_0041_TO_0042_WITNESS run_id={id} counts={counts:?} foreign_campaigns={}",
        others.len()
    );
}
