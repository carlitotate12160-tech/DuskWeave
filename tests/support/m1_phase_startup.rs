//! Owner-local coordinator cases: heartbeat, cancellation and the real spawn gate.
use super::*;
use crate::m1_control_lifecycle_tests::private_root;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;

/// A real process that leaves one observable file when it is spawned.
fn marker_command(marker: &Path) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .env_clear()
        .env("DW_STARTUP_MARKER", marker)
        .args(["--exact", "m1_run_cli::startup::tests::marker_worker"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for key in ["SystemRoot", "LLVM_PROFILE_FILE"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command
}

#[test]
fn marker_worker() {
    if let Some(marker) = std::env::var_os("DW_STARTUP_MARKER") {
        std::fs::write(marker, b"spawned").unwrap();
    }
}

fn marker_path(root: &Path) -> PathBuf {
    root.join("phase-spawned")
}

fn after(ms: u64) -> Instant {
    Instant::now() + Duration::from_millis(ms)
}

/// Preparation that parks until released, then delivers the observable command.
fn parked(
    marker: PathBuf,
) -> (
    Sender<()>,
    Receiver<()>,
    impl FnOnce(&PreparationScope) -> Res<PreparedPhase> + Send + 'static,
) {
    let (release, gate) = channel::<()>();
    let (finished, done) = channel();
    let prepare = move |_: &PreparationScope| {
        gate.recv().unwrap();
        let prepared = PreparedPhase::observable(marker_command(&marker));
        let _ = finished.send(());
        Ok(prepared)
    };
    (release, done, prepare)
}

#[test]
fn lease_renews_while_preparation_waits_then_the_prepared_phase_spawns() {
    let root = private_root("startup-heartbeat");
    let marker = marker_path(&root.0);
    let (release, _done, prepare) = parked(marker.clone());
    let mut renewals = 0;
    let mut renew = || {
        renewals += 1;
        // Entry plus two cadence renewals are observed before release.
        if renewals == 3 {
            assert!(!marker.exists());
            release.send(()).unwrap();
        }
        Ok(())
    };
    let child = supervise_start(&mut renew, after(20_000), prepare).unwrap();
    let end = after(10_000);
    while child.finished().unwrap().is_none() {
        assert!(Instant::now() < end);
        std::thread::sleep(POLL);
    }
    assert!(
        renewals >= 4,
        "entry, cadence and pre-spawn renewals: {renewals}"
    );
    assert!(marker.exists());
}

#[test]
fn failed_renewal_abandons_preparation_and_late_output_never_spawns() {
    let root = private_root("startup-renewal");
    let marker = marker_path(&root.0);
    let (release, done, prepare) = parked(marker.clone());
    let mut renewals = 0;
    let mut renew = || {
        renewals += 1;
        (renewals < 2)
            .then_some(())
            .ok_or(Fail::State("run_stopped"))
    };
    let outcome = supervise_start(&mut renew, after(20_000), prepare);
    assert_eq!(outcome.err(), Some(Fail::State("run_stopped")));
    release.send(()).unwrap();
    done.recv_timeout(Duration::from_secs(5)).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        !marker.exists(),
        "disconnected output is dropped, not launched"
    );
}

#[test]
fn expiry_before_during_or_after_preparation_spawns_nothing() {
    let root = private_root("startup-expiry");
    let marker = marker_path(&root.0);
    let ready = |marker: PathBuf| {
        move |_: &PreparationScope| Ok(PreparedPhase::observable(marker_command(&marker)))
    };

    // Already expired: no renewal, preparation or spawn.
    let mut calls = 0;
    let expired = Instant::now() - Duration::from_millis(1);
    let outcome = supervise_start(
        &mut || {
            calls += 1;
            Ok(())
        },
        expired,
        ready(marker.clone()),
    );
    assert_eq!(outcome.err(), Some(Fail::Unresolved("run_child_deadline")));
    assert_eq!(calls, 0);

    // Expires while preparation is still blocked.
    let (release, done, prepare) = parked(marker.clone());
    let outcome = supervise_start(&mut || Ok(()), after(150), prepare);
    assert_eq!(outcome.err(), Some(UNQUALIFIED));
    release.send(()).unwrap();
    done.recv_timeout(Duration::from_secs(5)).unwrap();

    // Expires after delivery: the real spawn port refuses.
    let deadline = after(50);
    let mut slow_final_renewal = || {
        std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        Ok(())
    };
    let prepared = PreparedPhase::observable(marker_command(&marker));
    let outcome = renew_and_spawn(&mut slow_final_renewal, prepared, deadline);
    assert_eq!(outcome.err(), Some(Fail::Unresolved("run_child_deadline")));
    std::thread::sleep(Duration::from_millis(100));
    assert!(!marker.exists());
}

#[test]
fn renewal_reply_older_than_its_lease_never_spawns() {
    let root = private_root("startup-stale-lease");
    let marker = marker_path(&root.0);
    let mut delayed_reply = || {
        std::thread::sleep(LEASE_LIFETIME);
        Ok(())
    };
    let prepared = PreparedPhase::observable(marker_command(&marker));
    let outcome = renew_and_spawn(&mut delayed_reply, prepared, after(20_000));
    assert_eq!(outcome.err(), Some(Fail::State("run_stopped")));
    std::thread::sleep(Duration::from_millis(100));
    assert!(!marker.exists());
}

#[test]
fn preparation_error_and_worker_failure_are_reported_without_spawn() {
    let outcome = supervise_start(&mut || Ok(()), after(5_000), |_: &PreparationScope| {
        Err(Fail::State("run_control_stopped"))
    });
    assert_eq!(outcome.err(), Some(Fail::State("run_control_stopped")));
    let outcome = supervise_start(&mut || Ok(()), after(5_000), |_: &PreparationScope| {
        panic!("synthetic preparation failure")
    });
    assert_eq!(
        outcome.err(),
        Some(Fail::Store("run_preparation_unavailable"))
    );
}

#[test]
fn internal_copy_keeps_identity_and_is_not_capped_again() {
    use crate::m1_run_control::premise::request_sha256;
    let (e, c, r, _) = crate::m1_control_lifecycle_tests::scope(41);
    let request = crate::m1_control_lifecycle_tests::sample_request(e, c, r);
    let mut ingress = serde_json::to_vec(&request).unwrap();
    ingress.resize(16384, b' ');
    let admitted = RunRequest::parse(&ingress).unwrap();
    let copy = serde_json::to_vec(&admitted).unwrap();
    assert_eq!(
        request_sha256(&admitted_copy(&copy).unwrap()),
        request_sha256(&admitted)
    );
    ingress.push(b' ');
    assert_eq!(
        RunRequest::parse(&ingress).err(),
        Some(Fail::Input("size_limit"))
    );
    assert!(admitted_copy(&ingress).is_ok());
    assert!(admitted_copy(b"{}").is_err());
}

/// Whether the operating system still lists this query process as running.
#[cfg(windows)]
fn query_running(pid: u32) -> bool {
    let system = std::env::var_os("SystemRoot").unwrap();
    let list = Command::new(Path::new(&system).join("System32/tasklist.exe"))
        .args(["/NH", "/FI", &format!("PID eq {pid}")])
        .output()
        .unwrap();
    assert!(list.status.success());
    String::from_utf8_lossy(&list.stdout).contains("powershell.exe")
}

/// Real fixed ACL query: the parent starts it, cancels it and reaps it.
#[cfg(windows)]
#[test]
fn cancellation_reaps_the_parent_owned_custody_query_and_blocks_a_late_one() {
    use crate::m1_run_control::custody_probe::witness;
    use crate::m1_run_control::qualify_root_within;
    let root = private_root("startup-probe");
    let marker = marker_path(&root.0);
    let (control, spawn_marker) = (root.0.clone(), marker.clone());
    let (report, late) = channel();
    assert!(witness::log().is_empty());
    // The real query stays running until cancellation stops it.
    witness::linger(true);
    let mut running_at_cancel = None;
    let mut cancel_once_started = || {
        let Some(&(pid, _)) = witness::log().first() else {
            return Ok(());
        };
        running_at_cancel = Some(query_running(pid));
        Err(Fail::State("run_stopped"))
    };
    let outcome = supervise_start(&mut cancel_once_started, after(20_000), move |scope| {
        let first = qualify_root_within(&control, scope);
        let second = qualify_root_within(&control, scope);
        let _ = report.send((first.is_err(), second.is_err(), witness::log().len()));
        Ok(PreparedPhase::observable(marker_command(&spawn_marker)))
    });
    witness::linger(false);
    assert_eq!(outcome.err(), Some(Fail::State("run_stopped")));
    let log = witness::log();
    assert_eq!(log.len(), 1, "one query, started by the parent: {log:?}");
    assert_eq!(running_at_cancel, Some(true), "cancelled a running query");
    assert!(log[0].1, "the parent reaped it before returning: {log:?}");
    assert!(!query_running(log[0].0), "the query was stopped");
    let (first_refused, second_refused, worker_started) =
        late.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(first_refused && second_refused);
    assert_eq!(worker_started, 0, "the worker never starts a query itself");
    assert_eq!(witness::log().len(), 1);
    assert!(!marker.exists());
}

#[cfg(windows)]
#[test]
fn normal_preparation_runs_every_custody_query_on_the_parent() {
    use crate::m1_run_control::custody_probe::witness;
    use crate::m1_run_control::qualify_root_within;
    let root = private_root("startup-probe-ok");
    let marker = marker_path(&root.0);
    let (control, spawn_marker) = (root.0.clone(), marker.clone());
    let before = witness::log().len();
    let child = supervise_start(&mut || Ok(()), after(20_000), move |scope| {
        qualify_root_within(&control, scope)?;
        Ok(PreparedPhase::observable(marker_command(&spawn_marker)))
    });
    drop(child.unwrap());
    let log = witness::log();
    assert_eq!(log.len(), before + 1);
    assert!(log.iter().all(|entry| entry.1));
}

#[test]
fn no_heartbeat_starts_once_the_preparation_cutoff_has_passed() {
    let root = private_root("startup-cutoff");
    let (release, done, prepare) = parked(marker_path(&root.0));
    // The first cadence renewal falls due just after this cutoff.
    let deadline = Instant::now() + RENEW_CADENCE;
    let mut late = 0;
    let mut renew = || {
        late += u32::from(Instant::now() >= deadline);
        Ok(())
    };
    let outcome = supervise_start(&mut renew, deadline, prepare);
    assert_eq!(outcome.err(), Some(UNQUALIFIED));
    assert_eq!(late, 0, "no SQL work starts after the cutoff");
    release.send(()).unwrap();
    done.recv_timeout(Duration::from_secs(5)).unwrap();
}

/// No query exists outside Windows, yet closing the owner must still cancel the
/// scope. `check` has one refusal for cancellation and expiry, so the deadline
/// is shown to be still open when it refuses.
#[cfg(not(windows))]
#[test]
fn closing_the_owner_cancels_the_shared_scope_before_its_deadline() {
    let deadline = after(20_000);
    let (scope, owner) = PreparationScope::parent_owned(deadline);
    assert_eq!(scope.check(), Ok(()), "open before close");
    assert_eq!(owner.close(), Ok(()));
    assert_eq!(scope.check(), Err(UNQUALIFIED), "cancelled by close");
    assert!(Instant::now() < deadline, "refused before the deadline");
}

/// One bounded disposal wait, even though the probe is dropped afterwards.
#[cfg(windows)]
#[test]
fn unresolved_query_disposal_waits_only_once() {
    use crate::m1_run_control::custody_probe::witness;
    use crate::m1_run_control::qualify_root_within;
    let root = private_root("startup-probe-stuck");
    let control = root.0.clone();
    let (scope, mut probes) = PreparationScope::parent_owned(after(20_000));
    let worker = std::thread::spawn(move || qualify_root_within(&control, &scope).is_err());
    witness::withhold_exit(true);
    let end = after(5_000);
    while witness::log().is_empty() {
        assert!(Instant::now() < end);
        probes.service().unwrap();
        std::thread::sleep(POLL);
    }
    let closing = Instant::now();
    let closed = probes.close();
    let waited = closing.elapsed();
    witness::withhold_exit(false);
    assert_eq!(
        closed,
        Err(Fail::Unresolved("run_control_probe_unresolved"))
    );
    assert!(waited < Duration::from_millis(3000), "waited {waited:?}");
    assert!(worker.join().unwrap());
}
