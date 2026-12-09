//! Provider startup, local STOP, and independently supervised deadlines.
use super::{native, provider_permission, proxy, run_support, terrain, withdrawal};
#[path = "../support/m1_local_control_fixture.rs"]
mod local_control_fixture;
use duskweave::m1_run::RunPhase;
use duskweave::mission::OperationId;
use duskweave::postgres_inference_budget::PgInferenceReservationStore;
use duskweave::postgres_mission::PgMissionStore;
use run_support::*;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(super) fn normal_binary_missing_control_refuses_provider_phase_without_deterministic_fallback()
{
    let _guard = native::db();
    refresh();
    let q = registered_with(0xc903, provider_permission);
    let path = path(&q);
    let output = command()
        .args(["m1-run", "--input", path.to_str().unwrap()])
        .output()
        .unwrap();
    std::fs::remove_file(path).unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("run_control_unqualified"));
    assert!(
        broker_store().inspect(id(&q)).is_err(),
        "missing start configuration must create no run"
    );
}

pub(super) fn qualified_private_control_reaches_selected_provider_and_missing_key_is_durable_not_fallback()
 {
    let _guard = native::db();
    refresh();
    let q = registered_with(0xc905, provider_permission);
    let path = path(&q);
    let root = control_root();
    let launched = Instant::now();
    let output = command()
        .env("DW_M1_RUN_CONTROL_ROOT", &root)
        .args(["m1-run", "--input", path.to_str().unwrap()])
        .output()
        .unwrap();
    std::fs::remove_file(path).unwrap();
    assert!(!output.status.success());
    let rec = broker_store().inspect(id(&q)).unwrap();
    let row = native::admin()
        .query_opt(
            "SELECT payload FROM cognition.reasoning_decisions WHERE d=$1",
            &[&rec.decision_one],
        )
        .unwrap()
        .unwrap_or_else(|| {
            panic!(
                "provider phase failed before publication: {}; diagnostic phase: {}",
                String::from_utf8_lossy(&output.stdout),
                diagnose_phase(&root)
            )
        });
    let decision: Value = row.get(0);
    assert_eq!(
        decision["disposition"],
        "live_key_missing",
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let before = broker_store().summary(id(&q)).unwrap();
    let receipt: Value = String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| serde_json::from_str(line).ok())
        .unwrap();
    assert_eq!(receipt["diagnostics"], before["diagnostics"]);
    assert_eq!(before["diagnostic_publication"], "committed");
    assert_eq!(
        before["diagnostics"][0]["child_error"],
        "run_inference_pending"
    );
    assert_eq!(before["diagnostics"][0]["cause_source"], "child_report");
    assert_eq!(before["diagnostics"][0]["readiness_observed"], true);
    println!(
        "offline_parent_total_ms={} phase_diagnostic={}",
        launched.elapsed().as_millis(),
        before["diagnostics"][0]
    );
    assert_eq!(before["effect_count"], 0);
    assert_eq!(before["inference"], json!([]));
    let (ok, after) = cli("m1-run-recover", "--run", &id(&q).to_string());
    assert!(ok, "{after}");
    assert_eq!(after["effect_count"], 0);
    assert_eq!(after["inference"], json!([]));
    assert_eq!(after["diagnostics"], before["diagnostics"]);
}

fn diagnose_phase(root: &std::path::Path) -> String {
    use std::io::Read;
    use std::process::Stdio;
    let q = registered_with(0xc906, provider_permission);
    let rec = start_only(&q);
    local_control_fixture::initialize(root, &rec.request);
    let custodian = LeaseCustodian::start(&rec, broker_store());
    broker_store()
        .start_phase(rec.request.run_id, RunPhase::DecisionOne)
        .unwrap();
    let mut child = command()
        .env("DW_M1_RUN_CONTROL_ROOT", root)
        .env("DW_M1_RUN_PROVIDER_DECISION", "1")
        .args([
            "m1-run-phase",
            "--run",
            &rec.request.run_id.to_string(),
            "--phase",
            "decision_one",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let end = Instant::now() + Duration::from_secs(8);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= end {
            child.kill().unwrap();
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let status = child.wait().unwrap();
    let mut bytes = Vec::new();
    child
        .stdout
        .take()
        .unwrap()
        .take(16384)
        .read_to_end(&mut bytes)
        .unwrap();
    let _ = custodian.finish();
    format!("status={status} {}", String::from_utf8_lossy(&bytes))
}

pub(super) fn production_stop_withdraw_and_manual_terrain_signal_before_blocked_authority_sql() {
    let _guard = native::db();
    refresh();
    stop_signal_before_sql(0xc940);
    terrain_signal_before_sql(0xc942);
    withdrawal::signal_before_sql(0xc941, false);
}

fn wait_advisory_fence_blocked(
    locker: &mut postgres::Client,
    child: &mut std::process::Child,
    run_id: Uuid,
    label: &str,
) {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let blocked: bool = locker
            .query_one(
                "SELECT EXISTS(SELECT 1 FROM pg_locks l JOIN pg_stat_activity a ON a.pid=l.pid \
             WHERE l.locktype='advisory' AND NOT l.granted AND a.datname=current_database())",
                &[],
            )
            .unwrap()
            .get(0);
        if blocked {
            break;
        }
        assert!(
            Instant::now() < end,
            "writer never reached the held SQL fence: {label}"
        );
        assert!(
            child.try_wait().unwrap().is_none(),
            "writer refused before held fence: {label}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    let status: String = locker
        .query_one(
            "SELECT status FROM execution.autonomous_control WHERE run_id=$1",
            &[&run_id],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        status, "running",
        "a local intent is not a committed SQL withdrawal"
    );
}

fn wait_child_success(child: &mut std::process::Child, label: &str) {
    let end = Instant::now() + Duration::from_secs(8);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= end {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("writer not reaped: {label}");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        child.wait().unwrap().success(),
        "authoritative writer failed: {label}"
    );
}

fn stop_signal_before_sql(slot: u128) {
    use std::process::Stdio;
    let q = registered_with(slot, provider_permission);
    let rec = start_only(&q);
    let custodian = LeaseCustodian::start(&rec, broker_store());
    let root = control_root();
    let mut c = command();
    c.env("DW_M1_RUN_CONTROL_ROOT", &root)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .args(["m1-run-stop", "--run", &rec.request.run_id.to_string()]);
    let marker = root.join(format!("{}.run-stop", rec.request.run_id));
    let mut locker = native::admin();
    let key = scope_key(&rec);
    lock_scope(&mut locker, &key);
    let mut child = c.spawn().unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while !marker.exists() {
        assert!(Instant::now() < end, "missing pre-SQL signal for stop");
        assert!(
            child.try_wait().unwrap().is_none(),
            "writer exited before signal: stop"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(std::fs::metadata(&marker).unwrap().len() <= 5);
    wait_advisory_fence_blocked(&mut locker, &mut child, rec.request.run_id, "stop");
    unlock_scope(&mut locker, &key);
    wait_child_success(&mut child, "stop");
    assert!(
        marker.exists(),
        "a terminal marker must not be cleared to resume"
    );
    assert_eq!(std::fs::read(&marker).unwrap(), b"STOP\n");
    let summary = broker_store().summary(rec.request.run_id).unwrap();
    assert_eq!(summary["effect_count"], 0);
    assert_eq!(summary["inference"], json!([]));
    let _ = custodian.finish();
}

fn premise_state(root: &std::path::Path, e: Uuid, c: Uuid) -> Option<Value> {
    let path = root.join(format!("{e}.{c}.premise")).join("state.json");
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn terrain_signal_before_sql(slot: u128) {
    use std::process::Stdio;
    let q = registered_with(slot, provider_permission);
    let rec = start_only(&q);
    let custodian = LeaseCustodian::start(&rec, broker_store());
    let root = control_root();
    local_control_fixture::initialize(&root, &rec.request);
    let m = &rec.request.context.mission;
    let now: i64 = native::admin()
        .query_one(
            "SELECT floor(extract(epoch FROM clock_timestamp()))::bigint",
            &[],
        )
        .unwrap()
        .get(0);
    let doc = terrain::terrain_support::dns_request_json(m.engagement_id, m.campaign_id, now);
    let path = std::env::temp_dir().join(format!("dw-pre-sql-{}.json", rec.request.run_id));
    std::fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();
    let mut c = command();
    c.env("DW_M1_RUN_CONTROL_ROOT", &root)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .args([
            "m1-terrain-record",
            "--input",
            path.to_str().unwrap(),
            "--operation",
            &consent_id().to_string(),
        ]);
    let mut locker = native::admin();
    let key = scope_key(&rec);
    lock_scope(&mut locker, &key);
    let mut child = c.spawn().unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        if premise_state(&root, m.engagement_id.0, m.campaign_id.0)
            .is_some_and(|s| s["generation"] == json!(1) && s["pending"] == json!(true))
        {
            break;
        }
        assert!(
            Instant::now() < end,
            "missing pre-SQL premise pending state for terrain"
        );
        assert!(
            child.try_wait().unwrap().is_none(),
            "terrain exited before pending state"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(local_control_fixture::is_stopped(&root, &rec.request));
    assert!(
        !root
            .join(format!(
                "{}.{}.campaign-stop",
                m.engagement_id.0, m.campaign_id.0
            ))
            .exists()
    );
    wait_advisory_fence_blocked(&mut locker, &mut child, rec.request.run_id, "terrain");
    unlock_scope(&mut locker, &key);
    wait_child_success(&mut child, "terrain");
    let settled = premise_state(&root, m.engagement_id.0, m.campaign_id.0).unwrap();
    assert_eq!(
        (&settled["generation"], &settled["pending"]),
        (&json!(1), &json!(false))
    );
    assert!(local_control_fixture::is_stopped(&root, &rec.request));
    let summary = broker_store().summary(rec.request.run_id).unwrap();
    assert_eq!(summary["effect_count"], 0);
    assert_eq!(summary["inference"], json!([]));
    broker_store().stop(rec.request.run_id).unwrap();
    let _ = custodian.finish();
    std::fs::remove_file(path).unwrap();
}

fn deadline_parent(
    input: &std::path::Path,
    routed: &str,
    root: &std::path::Path,
    preparation_ms: Option<&str>,
) -> (std::process::Child, std::path::PathBuf) {
    use std::process::Stdio;
    let log = std::env::temp_dir().join(format!(
        "dw-deadline-parent-{}-{}.log",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let out = std::fs::File::create(&log).unwrap();
    let err = out.try_clone().unwrap();
    let mut parent = command();
    parent
        .env("DW_INFERENCE_BROKER_DATABASE_URL", routed)
        .env("DW_M1_RUN_CONTROL_ROOT", root)
        .env("DEEPSEEK_API_KEY", "dw-synthetic-provider-key")
        .args(["m1-run", "--input", input.to_str().unwrap()])
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err));
    if let Some(ms) = preparation_ms {
        parent.env("DW_M1_RUN_PREPARATION_MS", ms);
    }
    (parent.spawn().unwrap(), log)
}
pub(super) fn stalled_claim_reply_exits_provider_child_from_the_launch_clock() {
    let _guard = native::db();
    refresh();
    let q = registered_with(0xc960, provider_permission);
    let root = control_root();
    let relay = proxy::Relay::start(
        "127.0.0.1:5432".parse().unwrap(),
        b"SELECT execution.run_phase_claim",
    );
    let routed =
        terrain::terrain_support::through_dsn("DW_INFERENCE_BROKER_DATABASE_URL", relay.port());
    let input = path(&q);
    let launched = Instant::now();
    let (mut parent, log) = deadline_parent(&input, &routed, &root, Some("120000"));
    assert!(
        relay.observed(Duration::from_secs(10)),
        "claim query was never withheld: {}",
        parent_log(&log)
    );
    let observed = Instant::now();
    println!(
        "claim relay launch_to_barrier_ms={}",
        observed.duration_since(launched).as_millis()
    );
    let (child, child_launch) = phase_child(parent.id(), id(&q));
    // Observe the actual launch, with at most 500ms OS observation margin.
    let end = child_launch + Duration::from_millis(5500);
    let terminated = observe_child_exit(child, end);
    let assertion = std::panic::catch_unwind(|| {
        assert!(
            terminated,
            "child survived fixed preparation policy with stale override"
        )
    });
    if let Err(failure) = assertion {
        // Custodian cleanup occurs only after recording the failed assertion.
        parent.kill().unwrap();
        parent.wait().unwrap();
        std::panic::resume_unwind(failure);
    }
    // The launch-clock preparation bound is 5000ms, well inside the 50s phase
    // ceiling the old post-claim guard allowed a stalled claim to survive.
    let done = wait_parent_exit(&mut parent, observed + Duration::from_secs(14), "claim");
    std::fs::remove_file(&input).unwrap();
    let summary = broker_store().summary(id(&q)).unwrap();
    println!(
        "stalled-claim exit launch={}ms observed={}ms status={} out={}",
        launched.elapsed().as_millis(),
        done.duration_since(observed).as_millis(),
        summary["status"],
        parent_log(&log)
    );
    assert_eq!(summary["effect_count"], 0);
    assert_eq!(summary["decision_count"], 0);
    assert_eq!(summary["inference"], json!([]));
}

#[path = "supervision/reservation.rs"]
mod reservation;
pub(super) use reservation::stalled_reservation_reply_hard_stops_at_the_original_decision_envelope;

#[test]
fn early_witness_assertion_cleans_owned_parent_phase_relay_and_files() {
    let _guard = native::db();
    refresh();
    let q = registered_with(0xc962, provider_permission);
    let root = control_root();
    let input = path(&q);
    let relay = proxy::Relay::start(
        "127.0.0.1:5432".parse().unwrap(),
        b"SELECT execution.run_phase_claim",
    );
    let port = relay.port();
    let routed = terrain::terrain_support::through_dsn("DW_INFERENCE_BROKER_DATABASE_URL", port);
    let (child, log) = deadline_parent(&input, &routed, &root, None);
    let mut parent = OwnedRun::new(child, id(&q));
    parent.own_file(&input);
    parent.own_file(&log);
    parent.own_control_root(&root);
    let end = Instant::now() + Duration::from_secs(5);
    let phase = loop {
        if let Some(p) = parent.phase() {
            break p;
        }
        assert!(
            Instant::now() < end && parent.try_wait().unwrap().is_none(),
            "owned phase must be observed before injected assertion"
        );
        std::thread::sleep(Duration::from_millis(2));
    };
    let verdict = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _relay = relay;
        let _parent = parent;
        panic!("synthetic early witness assertion");
    }));
    assert!(verdict.is_err());
    // This is custody cleanup evidence, never a product STOP/deadline verdict.
    assert!(observe_child_exit(
        phase.0,
        Instant::now() + Duration::from_secs(2)
    ));
    assert!(std::net::TcpListener::bind(("127.0.0.1", port)).is_ok());
    assert!(!input.exists() && !log.exists() && !root.exists());
    let idle:i64=native::client("DW_INFERENCE_BROKER_DATABASE_URL").query_one("SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() AND usename=session_user AND state='idle in transaction'",&[]).unwrap().get(0);
    assert_eq!(
        idle, 0,
        "owned transaction cannot survive assertion cleanup"
    );
}

#[cfg(windows)]
#[test]
fn stale_discovery_cannot_grant_cleanup_over_a_reused_pid() {
    let python = std::env::var_os("DW_TEST_PYTHON").unwrap_or_else(|| "python".into());
    let child = std::process::Command::new(python)
        .args(["-c", "import time;time.sleep(30)"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let run = Uuid::from_u128(0xc963);
    let mut replacement = OwnedRun::new(child, run);
    let accepted =
        run_support::stale_phase_snapshot_accepted(std::process::id(), run, replacement.id());
    assert!(
        replacement.try_wait().unwrap().is_none(),
        "discovery must not terminate the replacement"
    );
    assert!(
        !accepted,
        "stale discovery cannot confer cleanup rights over a replacement PID"
    );
}
