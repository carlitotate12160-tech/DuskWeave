#[path = "control_lifecycle_history_fault.rs"]
mod history_fault;
#[path = "../support/m1_local_control_fixture.rs"]
mod local_control_fixture;

use crate::{
    https_support, run_support,
    terrain::terrain_support::{self, native},
};
use duskweave::m1_run::RunRequest;
use duskweave::mission::{CampaignId, EngagementId};
use history_fault::{TempFile, parse_receipt, write_json};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};
use uuid::Uuid;

struct OwnedControlRoot(PathBuf);
impl Drop for OwnedControlRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn cli(root: Option<&Path>, extra: &[(&str, &str)], args: &[&str]) -> (bool, Value) {
    let mut cmd = run_support::command();
    if let Some(root) = root {
        cmd.env("DW_M1_RUN_CONTROL_ROOT", root);
    }
    for (k, v) in extra {
        cmd.env(k, v);
    }
    parse_receipt(&cmd.args(args).output().unwrap())
}

fn run_m1(root: &Path, q: &Value) -> (bool, Value) {
    let f = write_json("run", q);
    let p = f.0.to_str().unwrap();
    let prof = "reasoning-bounded-pro-v2";
    cli(
        Some(root),
        &[],
        &["m1-run", "--input", p, "--timing-profile", prof],
    )
}

fn terrain_cmd(root: &Path, ex: &[(&str, &str)], cmd: &str, r: &Value, op: &str) -> (bool, Value) {
    let f = write_json("terrain", r);
    cli(
        Some(root),
        ex,
        &[cmd, "--input", f.0.to_str().unwrap(), "--operation", op],
    )
}

fn spawn_terrain(root: &Path, req: &Value) -> (TempFile, Child) {
    let f = write_json("spawn-terrain", req);
    let p = f.0.to_str().unwrap();
    let child = run_support::command()
        .env("DW_M1_RUN_CONTROL_ROOT", root)
        .args(["m1-terrain-record", "--input", p, "--operation", "new"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    (f, child)
}

fn defer_json() -> Value {
    https_support::proposal_json(
        "Defer.",
        json!(["asset_0"]),
        "defer",
        json!(["asset_0"]),
        None,
        "none",
    )
}

fn defer_server() -> (crate::fixture::Server, Arc<Mutex<Vec<Value>>>) {
    https_support::start_server(|_| defer_json())
}

fn two_asset_campaign(slot: u128) -> (Value, EngagementId, CampaignId) {
    let (a, b) = (Uuid::from_u128(0x21), Uuid::from_u128(0x22));
    let mut q = https_support::registered_with(slot, |raw| {
        raw["included_assets"] = json!([a, b]);
        raw["m1_permission"]["contact_rules"] = json!([
            {"asset_ref": a, "rule": {"exact": "www.example.invalid"}, "priority": 1},
            {"asset_ref": b, "rule": {"exact": "side.example.invalid"}, "priority": 2}
        ]);
    });
    q["context"]["candidates"]
        .as_array_mut()
        .unwrap()
        .truncate(1);
    q["seed_names"].as_array_mut().unwrap().truncate(1);
    let m = &q["context"]["mission"];
    let e = EngagementId(Uuid::parse_str(m["engagement_id"].as_str().unwrap()).unwrap());
    let c = CampaignId(Uuid::parse_str(m["campaign_id"].as_str().unwrap()).unwrap());
    (q, e, c)
}

fn terrain_b_json(e: EngagementId, c: CampaignId, perceived_at: i64, rev: u32) -> Value {
    let mut req = terrain_support::dns_request_json(e, c, perceived_at);
    req["subject_name"] = json!("side.example.invalid");
    req["asset_ref"] = json!(Uuid::from_u128(0x22));
    req["expected_claim_revision"] = json!(rev);
    req
}

fn pg_now_s() -> i64 {
    let sql = "SELECT floor(extract(epoch FROM clock_timestamp()))::bigint";
    native::admin().query_one(sql, &[]).unwrap().get(0)
}

fn premise_state(root: &Path, e: EngagementId, c: CampaignId) -> Option<Value> {
    let p = root
        .join(format!("{}.{}.premise", e.0, c.0))
        .join("state.json");
    serde_json::from_slice(&fs::read(p).ok()?).ok()
}

fn assert_state(r: &Path, e: EngagementId, c: CampaignId, g: Option<u64>, p: bool) {
    let s = premise_state(r, e, c).unwrap();
    if let Some(expected) = g {
        assert_eq!(s["generation"], expected);
    }
    assert_eq!(s["pending"], p);
}

fn wait_until(child: &mut Child, label: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(6);
    while !cond() {
        assert!(Instant::now() < deadline, "{label}: timed out");
        assert!(child.try_wait().unwrap().is_none(), "{label}: child exited");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait_pending(root: &Path, e: EngagementId, c: CampaignId, child: &mut Child) {
    wait_until(child, "pending state", || {
        premise_state(root, e, c).is_some_and(|s| s["generation"] == 1 && s["pending"] == true)
    });
}

fn with_new_run_id(base: &Value) -> Value {
    let mut next = base.clone();
    next["run_id"] = json!(run_support::consent_id());
    next["deadline_at_ms"] = json!(pg_now_s() * 1000 + 635_000);
    next
}

fn req_count(reqs: &Arc<Mutex<Vec<Value>>>) -> usize {
    reqs.lock().unwrap().len()
}

fn wait_req_count(reqs: &Arc<Mutex<Vec<Value>>>, min_count: usize) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while req_count(reqs) < min_count {
        assert!(Instant::now() < deadline, "mock server reqs timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn assert_lock_held(root: &Path, e: EngagementId, c: CampaignId) {
    let path = root.join(format!("{}.{}.premise.lock", e.0, c.0));
    let probe = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    assert!(matches!(
        probe.try_lock(),
        Err(fs::TryLockError::WouldBlock)
    ));
}

fn scope_count(sql: &str, e: EngagementId, c: CampaignId) -> i64 {
    native::admin()
        .query_one(sql, &[&e.0, &c.0])
        .unwrap()
        .get(0)
}

fn assert_deferred_run(root: &Path, q: &Value) {
    let (ok_r, rec_r) = run_m1(root, q);
    assert!(ok_r, "m1-run failed: {rec_r}");
    assert_eq!(rec_r["status"], "deferred");
    assert_eq!(rec_r["decision_count"], 1);
    assert_eq!(rec_r["decision_history_count"], 1);
    assert_eq!(rec_r["dns_effect_count"], 0);
    assert_eq!(rec_r["head_effect_count"], 0);
    let run_id = Uuid::parse_str(q["run_id"].as_str().unwrap()).unwrap();
    let row = native::admin()
        .query_one(
            "SELECT (SELECT count(*) FROM execution.https_loop_steps WHERE run_id=$1 AND status='terminal' AND disposition='deferred'), \
             (SELECT count(*) FROM trajectory.reasoning_history th JOIN execution.https_loop_steps s ON s.decision_id=th.operation_id WHERE s.run_id=$1 AND th.status='accepted'), \
             (SELECT count(*) FROM execution.fixture_dns_attempts WHERE run_id=$1), \
             (SELECT count(*) FROM execution.fixture_https_attempts WHERE run_id=$1)",
            &[&run_id],
        )
        .unwrap();
    let counts = (
        row.get::<_, i64>(0),
        row.get::<_, i64>(1),
        row.get::<_, i64>(2),
        row.get::<_, i64>(3),
    );
    assert_eq!(counts, (1, 1, 0, 0));
}

fn record_terrain_ok(root: &Path, e: EngagementId, c: CampaignId, perceived_at: i64, rev: u32) {
    let req = terrain_b_json(e, c, perceived_at, rev);
    let (ok_t, rec_t) = terrain_cmd(root, &[], "m1-terrain-record", &req, "new");
    assert!(ok_t, "m1-terrain-record failed: {rec_t}");
    assert_eq!(rec_t["publication"], "committed");
    assert_eq!(rec_t["history"], "completed");
    assert!(rec_t.get("local_control").is_none(), "{rec_t}");
}

#[ignore]
#[test]
fn completed_terrain_intake_under_shared_control_root_permits_new_m1_run() {
    let _guard = native::qualified_existing_db();
    let (_server, reqs) = defer_server();
    let (q1, e, c) = two_asset_campaign(0xf201);
    let root = OwnedControlRoot(run_support::control_root());
    let stop_marker = root.0.join(format!("{}.{}.campaign-stop", e.0, c.0));

    let now = pg_now_s();
    record_terrain_ok(&root.0, e, c, now - 10, 0);
    assert_deferred_run(&root.0, &q1);
    assert_eq!(req_count(&reqs), 1);
    assert!(!stop_marker.exists());

    // Multiple completed intakes still permit a genuinely new run on the same shared root.
    record_terrain_ok(&root.0, e, c, now - 2, 1);
    assert_state(&root.0, e, c, Some(2), false);
    assert_deferred_run(&root.0, &with_new_run_id(&q1));
    assert_eq!(req_count(&reqs), 2);
    assert!(!stop_marker.exists());
}

#[ignore]
#[test]
fn active_and_between_phase_run_stops_after_terrain_generation_advance() {
    let _guard = native::qualified_existing_db();
    let (q1, e, c) = two_asset_campaign(0xf202);
    let root = OwnedControlRoot(run_support::control_root());
    let root_cb = root.0.clone();
    let calls = AtomicUsize::new(0);
    let perceived = pg_now_s() - 5;
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let (_server, reqs) = https_support::start_server(move |_| {
        let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
        if n == 1 {
            return https_support::proposal_json(
                "D1 DNS.",
                json!(["asset_0"]),
                "observe_more",
                json!(["mission", "asset_0"]),
                Some("dns_udp"),
                "none",
            );
        }
        if n == 2 {
            record_terrain_ok(&root_cb, e, c, perceived, 0);
            let _ = done_tx.send(());
        }
        defer_json()
    });

    let (ok_r1, rec_r1) = run_m1(&root.0, &q1);
    assert!(!ok_r1);
    assert_ne!(rec_r1["status"], "completed");
    assert_eq!(rec_r1["head_effect_count"], 0);
    done_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("terrain intake completed");
    wait_req_count(&reqs, 2);
    assert_eq!(req_count(&reqs), 2);

    // Direct between-phase child on the invalidated run cannot rebaseline or call SDK.
    let run1_id = q1["run_id"].as_str().unwrap();
    let p2_args = [
        "m1-run-phase",
        "--run",
        run1_id,
        "--phase",
        "decision_two",
        "--timing-profile",
        "reasoning-bounded-pro-v2",
    ];
    assert!(!cli(Some(&root.0), &[], &p2_args).0);
    assert_eq!(req_count(&reqs), 2);
    assert_state(&root.0, e, c, Some(1), false);
    let stop_marker = root.0.join(format!("{}.{}.campaign-stop", e.0, c.0));
    assert!(!stop_marker.exists());

    // An unresolved unknown prior run remains guarded by DB run_start without calling SDK.
    let (ok_r2, rec_r2) = run_m1(&root.0, &with_new_run_id(&q1));
    assert!(!ok_r2);
    assert_eq!(rec_r2["stdout"], "error=run_start_refused");
    assert_eq!(req_count(&reqs), 2);
}

#[ignore]
#[test]
fn held_sql_fence_invalidates_old_run_and_blocks_racing_start_before_sql_completes() {
    let _guard = native::qualified_existing_db();
    let (_server, reqs) = defer_server();
    let (q1, e, c) = two_asset_campaign(0xf203);
    let req1 = RunRequest::parse(&serde_json::to_vec(&q1).unwrap()).unwrap();
    let mut broker = run_support::broker_store();
    assert!(broker.start(&req1, &run_support::release()).unwrap());
    let root = OwnedControlRoot(run_support::control_root());
    local_control_fixture::initialize(&root.0, &req1);

    let key = format!("{}:{}", e.0, c.0);
    let mut locker = native::admin();
    run_support::lock_scope(&mut locker, &key);
    let (_f, mut writer) = spawn_terrain(&root.0, &terrain_b_json(e, c, pg_now_s() - 5, 0));
    wait_pending(&root.0, e, c, &mut writer);

    wait_until(&mut writer, "advisory fence", || {
        locker
            .query_one(
                "SELECT EXISTS(SELECT 1 FROM pg_locks l JOIN pg_stat_activity a ON a.pid=l.pid \
                 WHERE l.locktype='advisory' AND NOT l.granted AND a.datname=current_database())",
                &[],
            )
            .unwrap()
            .get(0)
    });
    let st: String = locker
        .query_one(
            "SELECT status FROM execution.autonomous_control WHERE run_id=$1",
            &[&req1.run_id],
        )
        .unwrap()
        .get(0);
    assert_eq!(st, "running");
    assert!(local_control_fixture::is_stopped(&root.0, &req1));
    assert_lock_held(&root.0, e, c);

    run_support::unlock_scope(&mut locker, &key);
    let out = writer.wait_with_output().unwrap();
    let (ok_w, rec_w) = parse_receipt(&out);
    assert!(ok_w, "{rec_w}");
    assert_eq!(rec_w["publication"], "committed");
    assert_eq!(rec_w["history"], "completed");
    assert!(rec_w.get("local_control").is_none(), "{rec_w}");
    assert_state(&root.0, e, c, Some(1), false);
    assert!(local_control_fixture::is_stopped(&root.0, &req1));
    broker.stop(req1.run_id).unwrap();

    assert_deferred_run(&root.0, &with_new_run_id(&q1));
    assert_eq!(req_count(&reqs), 1);
}

#[ignore]
#[test]
fn killed_writer_generic_failure_history_pending_and_confirmed_refusal_dispose_honestly() {
    let _guard = native::qualified_existing_db();
    let (_server, reqs) = defer_server();

    // A. Killed pending writer releases OS lock, retains pending, and cred-free recover stays no-op.
    let (q_kill, ek, ck) = two_asset_campaign(0xf204);
    let rk = OwnedControlRoot(run_support::control_root());
    let req_k = terrain_b_json(ek, ck, pg_now_s() - 5, 0);
    let key_k = format!("{}:{}", ek.0, ck.0);
    let mut locker = native::admin();
    run_support::lock_scope(&mut locker, &key_k);
    let (_fk, mut child) = spawn_terrain(&rk.0, &req_k);
    wait_pending(&rk.0, ek, ck, &mut child);
    child.kill().unwrap();
    child.wait().unwrap();
    run_support::unlock_scope(&mut locker, &key_k);

    let (ok_t2, rec_t2) = terrain_cmd(&rk.0, &[], "m1-terrain-record", &req_k, "new");
    assert!(!ok_t2);
    assert_eq!(rec_t2["reason"], "run_control_unresolved");
    assert_eq!(rec_t2["local_control"], "unresolved");
    assert!(!run_m1(&rk.0, &q_kill).0);
    let run_id = q_kill["run_id"].as_str().unwrap();
    let (ok_rec, rec_rec) = cli(None, &[], &["m1-run-recover", "--run", run_id]);
    assert!(ok_rec);
    assert_eq!(rec_rec["status"], "unknown");
    assert_eq!(rec_rec["dns_effect_count"], 0);
    assert_eq!(rec_rec["head_effect_count"], 0);
    assert_eq!(req_count(&reqs), 0);
    assert_state(&rk.0, ek, ck, None, true);

    // B. Generic failure after begin retains pending without SQL commit.
    let (_, eg, cg) = two_asset_campaign(0xf205);
    let rg = OwnedControlRoot(run_support::control_root());
    let req_g = terrain_b_json(eg, cg, pg_now_s() - 5, 0);
    let bad_db = [("DW_TERRAIN_DATABASE_URL", "invalid-dsn")];
    let (ok_g, rec_g) = terrain_cmd(&rg.0, &bad_db, "m1-terrain-record", &req_g, "new");
    assert!(!ok_g);
    assert_eq!(rec_g["publication"], "not_committed");
    assert_eq!(rec_g["local_control"], "unresolved");
    assert_state(&rg.0, eg, cg, None, true);

    // C. History-pending preserves committed SQL receipt, retains pending, and recover leaves pending.
    let (_, eh, ch) = two_asset_campaign(0xf206);
    let rh = OwnedControlRoot(run_support::control_root());
    let req_h = terrain_b_json(eh, ch, pg_now_s() - 5, 0);
    let fault = history_fault::HistoryFaultWriter::start_and_observe(&rh.0, &req_h);
    let outbox_sql =
        "SELECT count(*) FROM terrain.outbox WHERE engagement_id=$1 AND campaign_id=$2";
    let hist_sql = "SELECT count(*) FROM trajectory.terrain_history WHERE engagement_id=$1 AND campaign_id=$2 AND status='accepted'";
    assert_eq!(scope_count(outbox_sql, eh, ch), 1);
    assert_eq!(scope_count(hist_sql, eh, ch), 0);
    assert_state(&rh.0, eh, ch, None, true);
    let (ok_h, rec_h) = fault.close_relay_and_finish();
    assert!(!ok_h);
    assert_eq!(rec_h["publication"], "committed");
    assert_eq!(rec_h["history"], "pending");
    assert_eq!(rec_h["local_control"], "unresolved");
    assert_state(&rh.0, eh, ch, None, true);
    let op_h = rec_h["operation_id"].as_str().unwrap();
    let (ok_hr, rec_hr) = terrain_cmd(&rh.0, &[], "m1-terrain-recover", &req_h, op_h);
    assert!(ok_hr);
    assert_eq!(rec_hr["history"], "completed");
    assert_eq!(scope_count(hist_sql, eh, ch), 1);
    assert_state(&rh.0, eh, ch, None, true);

    // D. Confirmed refusal resolves pending=false so a distinct run can bind.
    let (q_ref, er, cr) = two_asset_campaign(0xf207);
    let rr = OwnedControlRoot(run_support::control_root());
    let req_r = terrain_b_json(er, cr, pg_now_s() - 5, 99);
    let (ok_ref, rec_ref) = terrain_cmd(&rr.0, &[], "m1-terrain-record", &req_r, "new");
    assert!(!ok_ref);
    assert_eq!(rec_ref["result"], "refused");
    assert_eq!(rec_ref["publication"], "not_committed");
    assert_eq!(rec_ref["history"], "not_recorded");
    assert!(rec_ref.get("local_control").is_none());
    assert_state(&rr.0, er, cr, None, false);
    assert_deferred_run(&rr.0, &q_ref);
    assert_eq!(req_count(&reqs), 1);
}

#[ignore]
#[test]
fn startup_with_permanent_marker_records_local_stop_and_bad_state_stays_unavailable() {
    let _guard = native::qualified_existing_db();
    let (_server, reqs) = defer_server();

    let (q1, e1, c1) = two_asset_campaign(0xf208);
    let r1 = OwnedControlRoot(run_support::control_root());
    fs::write(
        r1.0.join(format!("{}.{}.campaign-stop", e1.0, c1.0)),
        b"STOP\n",
    )
    .unwrap();
    let (ok1, rec1) = run_m1(&r1.0, &q1);
    assert!(!ok1);
    assert_eq!(rec1["status"], "unknown");
    let d1 = &rec1["diagnostics"][0];
    assert_eq!(d1["cause"], "local_stop");
    assert_eq!(d1["cause_source"], "parent_observed");
    assert_eq!(d1["readiness_observed"], false);
    assert!(d1["child_error"].is_null());
    assert!(d1["exit_code"].is_null());
    assert!(d1["elapsed_ms"].is_null());
    let run1 = q1["run_id"].as_str().unwrap();
    for cmd in ["m1-run-inspect", "m1-run-recover"] {
        let (ok_ro, ro) = cli(None, &[], &[cmd, "--run", run1]);
        assert!(ok_ro);
        assert_eq!(ro["diagnostics"], rec1["diagnostics"]);
        assert_eq!(ro["dns_effect_count"], 0);
        assert_eq!(ro["head_effect_count"], 0);
    }

    let (q2, e2, c2) = two_asset_campaign(0xf209);
    let r2 = OwnedControlRoot(run_support::control_root());
    let pdir = r2.0.join(format!("{}.{}.premise", e2.0, c2.0));
    fs::create_dir(&pdir).unwrap();
    fs::write(pdir.join("state.json"), b"{corrupt").unwrap();
    let (ok2, rec2) = run_m1(&r2.0, &q2);
    assert!(!ok2);
    assert_eq!(rec2["diagnostics"][0]["cause"], "unavailable");
    assert_eq!(rec2["diagnostics"][0]["cause_source"], "unavailable");
    assert_eq!(req_count(&reqs), 0);
}
