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
    let deadline = after(300);
    let mut renewals = 0;
    let mut slow_final_renewal = || {
        renewals += 1;
        if renewals == 2 {
            std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        }
        Ok(())
    };
    let outcome = supervise_start(&mut slow_final_renewal, deadline, ready(marker.clone()));
    assert_eq!(outcome.err(), Some(Fail::Unresolved("run_child_deadline")));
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
    let outcome = supervise_start(&mut || Ok(()), after(60), move |scope| {
        let first = qualify_root_within(&control, scope);
        let second = qualify_root_within(&control, scope);
        let _ = report.send((first.is_err(), second.is_err(), witness::log().len()));
        Ok(PreparedPhase::observable(marker_command(&spawn_marker)))
    });
    assert_eq!(outcome.err(), Some(UNQUALIFIED));
    let log = witness::log();
    assert_eq!(log.len(), 1, "one query, started by the parent: {log:?}");
    assert!(log[0].1, "the parent reaped it before returning: {log:?}");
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
