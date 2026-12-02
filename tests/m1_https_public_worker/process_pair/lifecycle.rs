//! Deterministic lifecycle regressions for PairContainer/PairBoundary disposal, exit, and identity.
use super::{sample_public_request, sample_public_safe_result};
use crate::public_pair::boundary::PairBoundary;
use crate::public_pair::disposal::is_observed_rejection_and_removed;
use crate::public_pair::{PairContainer, SingleUsePair, invocation_identity};
use duskweave::m1_effect_control::https::{HttpsBoundary, acquire_with_clock};
use duskweave::m1_effect_session::EffectPhase;
use duskweave::m1_effect_session::attempt::{HttpsAttemptSession, HttpsAttemptStore};
use duskweave::m1_https::HttpsHeadResult;
use duskweave::m1_https::codec::encode_frame;
use duskweave::m1_https::ipc::{
    HTTPS_IPC_MAX_CONTROL, HTTPS_IPC_MAX_FRAME, HttpsIpcRequest, HttpsOutcome, HttpsPhase,
    HttpsPhaseReady, HttpsSafeResult,
};
use duskweave::{Fail, Res};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uuid::Uuid;

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn temp_dir(tag: &str) -> TempDir {
    let dir = std::env::temp_dir().join(format!("dw_lifecycle_{tag}_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    TempDir(dir)
}

fn spawn_sh(script: &str, args: &[&str]) -> Child {
    Command::new("/bin/sh")
        .args(["-c", script, "_"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

#[allow(clippy::too_many_arguments)]
fn scripted_worker(
    name: &str,
    cid: &str,
    frames: &[u8],
    dir: &TempDir,
    close_stdout_early: bool,
    exit_code: Option<i32>,
    outcomes: Vec<bool>,
    log: Arc<Mutex<Vec<String>>>,
) -> PairContainer {
    let path = dir.0.join(format!("{name}.bin"));
    std::fs::write(&path, frames).unwrap();
    let script = match (close_stdout_early, exit_code) {
        (true, Some(code)) => format!("cat \"$1\"; exec 1>&-; cat >/dev/null; exit {code}"),
        (false, Some(code)) => format!("cat \"$1\"; cat >/dev/null; exit {code}"),
        (true, None) => "cat \"$1\"; exec 1>&-; exec /bin/sleep 30".into(),
        (false, None) => "cat \"$1\"; exec /bin/sleep 30".into(),
    };
    let child = spawn_sh(&script, &[path.to_str().unwrap()]);
    let mut seq = VecDeque::from(outcomes);
    let wait_timeout = if exit_code.is_some() {
        Duration::from_secs(5)
    } else {
        Duration::from_millis(80)
    };
    PairContainer::for_lifecycle_test(name, cid, child, wait_timeout, move |container_name| {
        log.lock().unwrap().push(container_name.to_owned());
        seq.pop_front().unwrap_or(true)
    })
}

fn wire_frames(req: &HttpsIpcRequest, now_ms: i64) -> Vec<u8> {
    let ready = HttpsPhaseReady::new(req, HttpsPhase::Connect);
    let safe = sample_public_safe_result(
        req,
        HttpsOutcome::ConnectionFailed,
        now_ms + 50,
        0,
        "none",
        None,
    );
    let mut out = encode_frame(&ready, HTTPS_IPC_MAX_CONTROL).unwrap();
    out.extend(encode_frame(&safe, HTTPS_IPC_MAX_FRAME).unwrap());
    out
}

struct SpyStore {
    session: HttpsAttemptSession,
    stop_calls: usize,
    close_disposed_calls: usize,
}

impl SpyStore {
    fn new(req: HttpsIpcRequest) -> Self {
        Self {
            session: HttpsAttemptSession {
                run_id: req.run_id,
                step_index: req.step_index,
                attempt_id: req.attempt,
                result_ref: req.result_id,
                phase: EffectPhase::Reserved,
                possibly_started: false,
                granted_phase: None,
                attempt_deadline_at_ms: req.deadline_at_ms,
                result: None,
                disposal_confirmed: false,
                request: req,
            },
            stop_calls: 0,
            close_disposed_calls: 0,
        }
    }
}

impl HttpsAttemptStore for SpyStore {
    fn reserve_head(&mut self, _: Uuid, _: u32) -> Res<HttpsAttemptSession> {
        Ok(self.session.clone())
    }
    fn inspect_head(&mut self, _: Uuid) -> Res<HttpsAttemptSession> {
        Ok(self.session.clone())
    }
    fn current_deadline(&mut self, _: &HttpsAttemptSession) -> Res<i64> {
        Ok(self.session.attempt_deadline_at_ms)
    }
    fn may_start(&mut self, _: &HttpsAttemptSession) -> Res<i64> {
        self.session.phase = EffectPhase::MayStart;
        self.session.possibly_started = true;
        self.session.granted_phase = Some(HttpsPhase::Connect);
        Ok(self.session.attempt_deadline_at_ms)
    }
    fn advance_phase(&mut self, _: &HttpsAttemptSession, phase: HttpsPhase) -> Res<i64> {
        self.session.granted_phase = Some(phase);
        Ok(self.session.attempt_deadline_at_ms)
    }
    fn record_result(
        &mut self,
        _: &HttpsAttemptSession,
        _: &HttpsSafeResult,
        _: &HttpsHeadResult,
    ) -> Res<()> {
        Ok(())
    }
    fn stop(&mut self, _: &HttpsAttemptSession) -> Res<()> {
        self.stop_calls += 1;
        Ok(())
    }
    fn close_disposed(&mut self, _: &HttpsAttemptSession) -> Res<()> {
        self.close_disposed_calls += 1;
        Ok(())
    }
}

fn build_pair(
    dir: &TempDir,
    frames: &[u8],
    cap_exit: Option<i32>,
    cap_rm: Vec<bool>,
    exp_exit: Option<i32>,
    exp_rm: Vec<bool>,
    log: &Arc<Mutex<Vec<String>>>,
) -> PairBoundary {
    let cap = scripted_worker(
        "cap-orig",
        "cid-cap-orig",
        frames,
        dir,
        !frames.is_empty(),
        cap_exit,
        cap_rm,
        Arc::clone(log),
    );
    let exp = scripted_worker(
        "exp-orig",
        "cid-exp-orig",
        frames,
        dir,
        false,
        exp_exit,
        exp_rm,
        Arc::clone(log),
    );
    PairBoundary::new(SingleUsePair {
        capture: cap,
        exporter: exp,
    })
}

#[test]
fn stop_false_false_true_preserves_identities_and_becomes_idempotent() {
    let dir = temp_dir("stop_retry");
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut b = build_pair(
        &dir,
        &[],
        Some(0),
        vec![false, false, true],
        Some(0),
        vec![true],
        &log,
    );

    assert_eq!(b.stop(), Ok(false));
    assert!(!b.is_closed());
    assert_eq!(b.owned_pair_ids(), Some(("cid-cap-orig", "cid-exp-orig")));

    assert_eq!(b.stop(), Ok(false));
    assert!(!b.is_closed());
    assert_eq!(b.owned_pair_ids(), Some(("cid-cap-orig", "cid-exp-orig")));

    assert_eq!(b.stop(), Ok(true));
    assert!(b.is_closed());
    assert_eq!(b.owned_pair_ids(), None);

    // Repeated STOP after confirmed closure is idempotent without re-invoking removal.
    let calls_at_close = log.lock().unwrap().len();
    assert_eq!(b.stop(), Ok(true));
    assert_eq!(log.lock().unwrap().len(), calls_at_close);
    assert_eq!(
        *log.lock().unwrap(),
        vec!["cap-orig", "exp-orig", "cap-orig", "cap-orig"]
    );
}

#[test]
fn stop_one_side_failure_still_attempts_both_sides() {
    let dir = temp_dir("stop_both");
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut b = build_pair(
        &dir,
        &[],
        Some(0),
        vec![false, true],
        Some(0),
        vec![false, true],
        &log,
    );

    assert_eq!(b.stop(), Ok(false));
    assert_eq!(*log.lock().unwrap(), vec!["cap-orig", "exp-orig"]);
    assert_eq!(b.owned_pair_ids(), Some(("cid-cap-orig", "cid-exp-orig")));

    assert_eq!(b.stop(), Ok(true));
    assert!(b.is_closed());
    assert_eq!(
        *log.lock().unwrap(),
        vec!["cap-orig", "exp-orig", "cap-orig", "exp-orig"]
    );
}

#[test]
fn ack_cleanup_false_then_stop_false_retains_owner_and_blocks_close_disposed() {
    let dir = temp_dir("ack_false");
    let now = 1_700_000_000_000i64;
    let req = sample_public_request(now);
    let frames = wire_frames(&req, now);
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut b = build_pair(
        &dir,
        &frames,
        Some(0),
        vec![false, false, true],
        Some(0),
        vec![true],
        &log,
    );
    let mut store = SpyStore::new(req);

    let err = acquire_with_clock(&mut store, &mut b, Uuid::new_v4(), 1, &mut || Ok(now + 100))
        .expect_err("unconfirmed ACK disposal must fail acquire");
    assert_eq!(err, Fail::Unresolved("live_disposal_unconfirmed"));
    assert_eq!(store.close_disposed_calls, 0);
    assert_eq!(store.stop_calls, 1);
    assert_eq!((b.ack_calls, b.stop_calls), (1, 1));
    assert!(!b.is_closed());
    assert_eq!(b.owned_pair_ids(), Some(("cid-cap-orig", "cid-exp-orig")));

    // Subsequent confirmed removal succeeds and repeated STOP is idempotent.
    assert_eq!(b.stop(), Ok(true));
    assert!(b.is_closed());
    assert_eq!(b.owned_pair_ids(), None);
    assert_eq!(b.stop(), Ok(true));
}

#[test]
fn ack_cleanup_error_then_stop_failure_retains_owner_and_attempts_both_sides() {
    let dir = temp_dir("ack_err");
    let now = 1_700_000_000_000i64;
    let req = sample_public_request(now);
    let frames = wire_frames(&req, now);
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut b = build_pair(
        &dir,
        &frames,
        None,
        vec![false, true],
        Some(0),
        vec![true],
        &log,
    );
    let mut store = SpyStore::new(req);

    let err = acquire_with_clock(&mut store, &mut b, Uuid::new_v4(), 1, &mut || Ok(now + 100))
        .expect_err("ACK wait error must fail acquire");
    assert_eq!(err, Fail::State("https_ipc_failure"));
    assert_eq!(store.close_disposed_calls, 0);
    assert_eq!(store.stop_calls, 1);
    assert!(!b.is_closed());
    assert_eq!(b.owned_pair_ids(), Some(("cid-cap-orig", "cid-exp-orig")));
    // Exporter was still attempted during ACK even though capture wait errored.
    assert_eq!(*log.lock().unwrap(), vec!["exp-orig", "cap-orig"]);

    assert_eq!(b.stop(), Ok(true));
    assert!(b.is_closed());
    assert_eq!(b.owned_pair_ids(), None);
    assert_eq!(b.stop(), Ok(true));
}

#[test]
fn ack_nonzero_exit_with_confirmed_removal_fails_protocol_but_confirms_disposal() {
    let dir = temp_dir("ack_nz");
    let now = 1_700_000_000_000i64;
    let req = sample_public_request(now);
    let frames = wire_frames(&req, now);
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut b = build_pair(
        &dir,
        &frames,
        Some(2),
        vec![true],
        Some(0),
        vec![true],
        &log,
    );
    let mut store = SpyStore::new(req);

    let err = acquire_with_clock(&mut store, &mut b, Uuid::new_v4(), 1, &mut || Ok(now + 100))
        .expect_err("nonzero worker exit is not successful protocol completion");
    assert_eq!(err, Fail::State("https_ipc_failure"));
    assert!(b.is_closed());
    assert_eq!(b.owned_pair_ids(), None);
    assert_eq!(store.close_disposed_calls, 1);
    assert_eq!(store.stop_calls, 0);
    assert_eq!(b.stop(), Ok(true));
}

#[test]
fn rejection_requires_observed_failing_exit_independently_of_removal() {
    let dir = temp_dir("rej_matrix");
    let log = Arc::new(Mutex::new(Vec::new()));

    // 1. Exit 0 + removed=true -> happy path only, not rejection.
    let mut c_ok_rm = scripted_worker(
        "c1",
        "cid1",
        &[],
        &dir,
        false,
        Some(0),
        vec![true],
        Arc::clone(&log),
    );
    let r1 = c_ok_rm.finish_and_remove();
    assert!(r1.as_ref().unwrap().succeeded_and_removed());
    assert!(!is_observed_rejection_and_removed(&r1));

    // 2. Exit 1 + removed=true -> valid rejection and confirmed removal.
    let mut c_nz_rm = scripted_worker(
        "c2",
        "cid2",
        &[],
        &dir,
        false,
        Some(1),
        vec![true],
        Arc::clone(&log),
    );
    let r2 = c_nz_rm.finish_and_remove();
    assert!(!r2.as_ref().unwrap().succeeded_and_removed());
    assert!(is_observed_rejection_and_removed(&r2));

    // 3. Exit 0 + removed=false -> neither happy path nor rejection; cached exit reused on retry.
    let mut c_ok_unrm = scripted_worker(
        "c3",
        "cid3",
        &[],
        &dir,
        false,
        Some(0),
        vec![false, true],
        Arc::clone(&log),
    );
    let r3 = c_ok_unrm.finish_and_remove();
    assert!(!r3.as_ref().unwrap().succeeded_and_removed());
    assert!(!is_observed_rejection_and_removed(&r3));
    assert!(!c_ok_unrm.is_cleaned());
    assert!(c_ok_unrm.observed_exit().is_some_and(|s| s.success()));
    let r3_retry = c_ok_unrm.finish_and_remove();
    assert!(r3_retry.as_ref().unwrap().succeeded_and_removed());

    // 4. Exit 1 + removed=false -> fails rejection until removal succeeds on retry.
    let mut c_nz_unrm = scripted_worker(
        "c4",
        "cid4",
        &[],
        &dir,
        false,
        Some(1),
        vec![false, true],
        Arc::clone(&log),
    );
    let r4 = c_nz_unrm.finish_and_remove();
    assert!(!is_observed_rejection_and_removed(&r4));
    assert!(!c_nz_unrm.is_cleaned());
    let r4_retry = c_nz_unrm.finish_and_remove();
    assert!(is_observed_rejection_and_removed(&r4_retry));

    // 5. Wait error (timeout) -> Err, never relabeled as observed rejection.
    let mut c_wait_err = scripted_worker(
        "c5",
        "cid5",
        &[],
        &dir,
        false,
        None,
        vec![true],
        Arc::clone(&log),
    );
    let r5 = c_wait_err.finish_and_remove();
    assert!(r5.is_err());
    assert!(!is_observed_rejection_and_removed(&r5));
    assert!(c_wait_err.observed_exit().is_none());
    assert!(!c_wait_err.is_cleaned());
    assert!(c_wait_err.kill_and_remove());
}

#[test]
fn invocation_identities_at_same_timestamp_do_not_collide() {
    let ts = 1_700_000_000_000i64;
    let work = Path::new("/tmp/dw-work-root");
    let a = invocation_identity("dwpub", ts, work, "ok");
    let b = invocation_identity("dwpub", ts, work, "ok");

    assert_ne!(a.run_tag, b.run_tag);
    assert_ne!(a.run_label, b.run_label);
    assert_ne!(a.temp_dir, b.temp_dir);
    assert_ne!(a.image_tag, b.image_tag);
    assert_ne!(a.capture_name, b.capture_name);
    assert_ne!(a.exporter_name, b.exporter_name);

    assert!(
        a.run_label
            .starts_with("org.duskweave.run=dwpub-1700000000000-")
    );
    assert!(a.capture_name.starts_with("dwpubcap-dwpub-1700000000000-"));
    assert!(a.capture_name.ends_with("-ok"));
    assert!(a.exporter_name.starts_with("dwpubexp-dwpub-1700000000000-"));
    assert!(a.exporter_name.ends_with("-ok"));
    assert_ne!(a.capture_name, a.exporter_name);
}
