//! Real CLI and restricted PostgreSQL startup custody: parent lease heartbeat,
//! abandoned preparation, an SQL-admissible stale second decision and bad state.
use super::history_fault::{TempFile, write_json};
use super::{
    OwnedControlRoot, assert_state, cli, defer_json, defer_server, local_control_fixture, pg_now_s,
    req_count, run_m1, terrain_b_json, terrain_cmd, two_asset_campaign, with_new_run_id,
};
use crate::{https_support, run_support, terrain::terrain_support::native};
use duskweave::m1_run::{RunPhase, RunRecord, RunRequest};
use duskweave::mission::{CampaignId, EngagementId};
use duskweave::postgres_m1_run::PgRunStore;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::{Child, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use uuid::Uuid;

const TIMING: &str = "reasoning-bounded-pro-v2";

fn request(q: &Value) -> RunRequest {
    RunRequest::parse(&serde_json::to_vec(q).unwrap()).unwrap()
}

fn count(admin: &mut postgres::Client, sql: &str, run: Uuid) -> i64 {
    admin.query_one(sql, &[&run]).unwrap().get(0)
}

fn phase_rows(admin: &mut postgres::Client, run: Uuid, status: &str) -> i64 {
    admin
        .query_one(
            "SELECT count(*) FROM execution.autonomous_phases WHERE run_id=$1 AND status=$2",
            &[&run, &status],
        )
        .unwrap()
        .get(0)
}

/// Owns the permanent campaign lock so the parent's preparation must wait.
fn hold_campaign_lock(root: &Path, e: EngagementId, c: CampaignId) -> fs::File {
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(root.join(format!("{}.{}.premise.lock", e.0, c.0)))
        .unwrap();
    file.lock().unwrap();
    file
}

fn spawn_run(root: &Path, q: &Value) -> (TempFile, Child) {
    let input = write_json("startup", q);
    let child = run_support::command()
        .env("DW_M1_RUN_CONTROL_ROOT", root)
        .args(["m1-run", "--input", input.0.to_str().unwrap()])
        .args(["--timing-profile", TIMING])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    (input, child)
}

fn wait_for(child: &mut Child, label: &str, mut observed: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !observed() {
        assert!(Instant::now() < end, "{label}: timed out");
        assert!(
            child.try_wait().unwrap().is_none(),
            "{label}: parent exited"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Two lease advances after phase start show the parent renewing while it waits.
fn wait_two_heartbeats(admin: &mut postgres::Client, child: &mut Child, run: Uuid) {
    let lease = "SELECT lease_until_ms FROM execution.autonomous_control WHERE run_id=$1";
    let mut seen = count(admin, lease, run);
    let mut advances = 0;
    wait_for(child, "lease heartbeat during preparation", || {
        let current = count(admin, lease, run);
        advances += u32::from(current > seen);
        seen = current;
        advances >= 2
    });
}

fn binding_dir(root: &Path, run: Uuid) -> std::path::PathBuf {
    root.join(format!("{run}.premise-binding"))
}

#[ignore]
#[test]
fn parent_renews_the_lease_while_preparation_waits_and_completes_after_release() {
    let _guard = native::qualified_existing_db();
    let (_server, reqs) = defer_server();
    let (q, e, c) = two_asset_campaign(0xf20a);
    let run = request(&q).run_id;
    let root = OwnedControlRoot(run_support::control_root());
    let mut admin = native::admin();
    let lock = hold_campaign_lock(&root.0, e, c);
    let (_input, mut parent) = spawn_run(&root.0, &q);
    wait_for(&mut parent, "decision phase start", || {
        phase_rows(&mut admin, run, "started") == 1
    });

    wait_two_heartbeats(&mut admin, &mut parent, run);
    assert!(
        !binding_dir(&root.0, run).exists(),
        "still blocked on the lock"
    );
    assert_eq!(phase_rows(&mut admin, run, "claimed"), 0);
    assert_eq!(req_count(&reqs), 0);
    drop(lock);

    let (ok, receipt) = super::parse_receipt(&parent.wait_with_output().unwrap());
    assert!(ok, "{receipt}");
    assert_eq!(receipt["status"], "deferred");
    assert_eq!(receipt["decision_count"], 1);
    assert_eq!(req_count(&reqs), 1);
}

#[ignore]
#[test]
fn failed_renewal_abandons_blocked_preparation_without_a_later_spawn() {
    let _guard = native::qualified_existing_db();
    let (_server, reqs) = defer_server();
    let (q, e, c) = two_asset_campaign(0xf20b);
    let run = request(&q).run_id;
    let root = OwnedControlRoot(run_support::control_root());
    let mut admin = native::admin();
    let lock = hold_campaign_lock(&root.0, e, c);
    let (_input, mut parent) = spawn_run(&root.0, &q);
    wait_for(&mut parent, "decision phase start", || {
        phase_rows(&mut admin, run, "started") == 1
    });
    wait_two_heartbeats(&mut admin, &mut parent, run);
    run_support::broker_store().stop(run).unwrap();

    let out = parent.wait_with_output().unwrap();
    assert!(!out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("error=run_stopped"), "{stdout}");
    // The parent has exited: only durable outcomes remain to check.
    assert!(!binding_dir(&root.0, run).exists());
    assert_eq!(phase_rows(&mut admin, run, "claimed"), 0);
    assert_eq!(req_count(&reqs), 0);
    drop(lock);
}

/// The fixed child with the parent's pipe held open, as the supervisor holds it.
fn run_phase(root: &Path, run: Uuid, phase: RunPhase) -> (bool, String) {
    let mut child = run_support::command()
        .env("DW_M1_RUN_CONTROL_ROOT", root)
        .args(["m1-run-phase", "--run", &run.to_string()])
        .args(["--phase", phase.name(), "--timing-profile", TIMING])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let parent_pipe = child.stdin.take();
    let out = child.wait_with_output().unwrap();
    drop(parent_pipe);
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

fn complete(store: &mut PgRunStore, root: &Path, run: Uuid, phase: RunPhase) {
    store.start_phase(run, phase).unwrap();
    let (ok, out) = run_phase(root, run, phase);
    assert!(ok, "{}: {out}", phase.name());
    store.complete_phase(run, phase).unwrap();
}

struct SecondDecision {
    record: RunRecord,
    root: OwnedControlRoot,
    scope: (EngagementId, CampaignId),
    lease: run_support::LeaseCustodian,
}

/// Completed predecessors, a current lease and an unclaimed second decision,
/// all through the restricted store and the fixed child.
fn unclaimed_second_decision(slot: u128) -> SecondDecision {
    let (q, e, c) = two_asset_campaign(slot);
    let mut store = run_support::broker_store();
    let record = run_support::start_with(&mut store, &q);
    let lease = run_support::LeaseCustodian::start(&record, run_support::broker_store());
    let root = OwnedControlRoot(run_support::control_root());
    local_control_fixture::initialize(&root.0, &record.request);
    let run = record.request.run_id;
    complete(&mut store, &root.0, run, RunPhase::DecisionOne);
    store.resolve_https_step_action(&record, 1).unwrap();
    store.protect_next_decision(run, 1).unwrap();
    complete(&mut store, &root.0, run, RunPhase::AcquisitionOne);
    store.start_phase(run, RunPhase::DecisionTwo).unwrap();
    SecondDecision {
        record,
        root,
        scope: (e, c),
        lease,
    }
}

fn assert_claimed(run: Uuid) {
    let claimed: i64 = native::admin()
        .query_one(
            "SELECT count(*) FROM execution.autonomous_phases \
             WHERE run_id=$1 AND phase='decision_two' AND status='claimed'",
            &[&run],
        )
        .unwrap()
        .get(0);
    assert_eq!(claimed, 1, "SQL admitted the child before local control");
}

#[ignore]
#[test]
fn sql_admissible_second_decision_is_refused_only_by_its_stale_baseline() {
    let _guard = native::qualified_existing_db();
    let second = Arc::new(AtomicBool::new(false));
    let choose = second.clone();
    let (_server, reqs) = https_support::start_server(move |_| {
        if choose.load(Ordering::SeqCst) {
            return defer_json();
        }
        https_support::proposal_json(
            "D1 DNS.",
            json!(["asset_0"]),
            "observe_more",
            json!(["mission", "asset_0"]),
            Some("dns_udp"),
            "none",
        )
    });
    let stale = unclaimed_second_decision(0xf20c);
    let current = unclaimed_second_decision(0xf20d);
    second.store(true, Ordering::SeqCst);
    let calls = req_count(&reqs);

    // A confirmed refusal drives the real guard through begin and resolve
    // without a Terrain commit or SQL fence change.
    let run = stale.record.request.run_id;
    let baseline_file = binding_dir(&stale.root.0, run).join("binding.json");
    let baseline = fs::read(&baseline_file).unwrap();
    let (e, c) = stale.scope;
    let refused = terrain_b_json(e, c, pg_now_s() - 5, 99);
    let (ok, receipt) = terrain_cmd(&stale.root.0, &[], "m1-terrain-record", &refused, "new");
    assert!(!ok);
    assert_eq!(receipt["publication"], "not_committed");
    assert!(receipt.get("local_control").is_none(), "{receipt}");
    assert_state(&stale.root.0, e, c, Some(1), false);
    let (ok, out) = run_phase(&stale.root.0, run, RunPhase::DecisionTwo);
    assert!(!ok);
    assert!(out.contains("error=run_control_stopped"), "{out}");
    assert_claimed(run);
    assert_eq!(req_count(&reqs), calls);
    assert_eq!(fs::read(&baseline_file).unwrap(), baseline);

    // Positive control: the same preparation without an advance reaches the provider.
    let run = current.record.request.run_id;
    let (ok, out) = run_phase(&current.root.0, run, RunPhase::DecisionTwo);
    assert!(ok, "{out}");
    assert_claimed(run);
    assert_eq!(req_count(&reqs), calls + 1);
    stale.lease.finish().unwrap();
    current.lease.finish().unwrap();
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

    // Valid private state first (initialization ends with a current check),
    // then only its contents are corrupted.
    let (q2, e2, c2) = two_asset_campaign(0xf209);
    let r2 = OwnedControlRoot(run_support::control_root());
    let prior = request(&with_new_run_id(&q2));
    local_control_fixture::initialize(&r2.0, &prior);
    assert!(!local_control_fixture::is_stopped(&r2.0, &prior));
    let state =
        r2.0.join(format!("{}.{}.premise", e2.0, c2.0))
            .join("state.json");
    fs::write(&state, b"{corrupt").unwrap();
    let (ok2, rec2) = run_m1(&r2.0, &q2);
    assert!(!ok2);
    assert_eq!(rec2["diagnostics"][0]["cause"], "unavailable");
    assert_eq!(rec2["diagnostics"][0]["cause_source"], "unavailable");
    let run2 = request(&q2).run_id;
    assert_eq!(phase_rows(&mut native::admin(), run2, "claimed"), 0);
    assert!(!binding_dir(&r2.0, run2).exists());
    assert_eq!(fs::read(&state).unwrap(), b"{corrupt");
    assert_eq!(req_count(&reqs), 0);
}
