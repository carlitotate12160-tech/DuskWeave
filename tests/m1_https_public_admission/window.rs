//! Deterministic concurrent window-expiry regression through execution.inference_window_ms.
use crate::native;
use crate::pub_fixture::{
    assert_db_raise, bind_public_d1_input, broker, db_now_ms, ensure_0039_then_0040,
    public_registration_json, public_run_request_json, register_campaign, sample_release,
    seed_public_qual,
};
use duskweave::m1_run::{RunPhase, RunRequest};
use duskweave::postgres_m1_run::PgRunStore;
use postgres::Client;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use uuid::Uuid;

struct RunStopGuard {
    runs: PgRunStore,
    run_id: Uuid,
}

impl Drop for RunStopGuard {
    fn drop(&mut self) {
        let _ = self.runs.stop(self.run_id);
    }
}

struct ChildGuard {
    cancel_client: Client,
    caller_pid: i32,
    handle: Option<JoinHandle<Result<i64, postgres::Error>>>,
}

impl ChildGuard {
    fn join(mut self) -> Result<i64, postgres::Error> {
        self.handle
            .take()
            .expect("child handle present")
            .join()
            .expect("window caller thread panicked")
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = self.cancel_client.query_opt(
                "SELECT pg_catalog.pg_cancel_backend($1)",
                &[&self.caller_pid],
            );
            let _ = handle.join();
        }
    }
}

fn wait_for_conflict_block(
    obs: &mut Client,
    admin_pid: i32,
    caller_pid: i32,
    timeout: Duration,
) -> Result<i64, String> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let row = obs
            .query_opt(
                "SELECT wait_event_type, wait_event, ($1 = ANY(pg_catalog.pg_blocking_pids(pid))), \
                        floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint \
                 FROM pg_catalog.pg_stat_activity \
                 WHERE pid = $2 AND state = 'active'",
                &[&admin_pid, &caller_pid],
            )
            .map_err(|_| "observer pg_stat_activity query failed".to_owned())?;
        if let Some(r) = row {
            let blocked_by_admin: bool = r.get(2);
            let wait_type: Option<String> = r.get(0);
            if blocked_by_admin && wait_type.as_deref() == Some("Lock") {
                return Ok(r.get(3));
            }
        }
        thread::sleep(Duration::from_millis(5));
    }
    Err("caller backend was not observed blocked by admin transaction".to_owned())
}

fn wait_past_cutoff(obs: &mut Client, cutoff_ms: i64, timeout: Duration) -> Result<i64, String> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let now_ms = db_now_ms(obs);
        if now_ms > cutoff_ms {
            return Ok(now_ms);
        }
        thread::sleep(Duration::from_millis(5));
    }
    Err("DB clock did not advance past window cutoff within bound".to_owned())
}

fn assert_window_and_zero_effects(
    a: &mut Client,
    run_id: Uuid,
    e: Uuid,
    c: Uuid,
    d1: Uuid,
    expected: (u32, i64, i64, i64, i64),
) {
    let row = a
        .query_one(
            "SELECT writer_oid, started_at_ms, active_until_ms, decision_until_ms, phase_until_ms \
             FROM execution.inference_decision_windows WHERE e=$1 AND c=$2 AND d=$3",
            &[&e, &c, &d1],
        )
        .unwrap();
    let actual: (u32, i64, i64, i64, i64) =
        (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4));
    assert_eq!(
        actual, expected,
        "window origin/bounds must not be rewritten"
    );

    for (tbl, pred, id) in [
        ("execution.inference_reservations", "campaign_id=$1", c),
        ("execution.inference_calls", "c=$1", c),
        ("execution.inference_closures", "c=$1", c),
        ("cognition.reasoning_decisions", "c=$1", c),
        ("execution.live_effect_sessions", "run_id=$1", run_id),
        ("execution.live_dns_results", "run_id=$1", run_id),
        ("execution.live_https_results", "run_id=$1", run_id),
    ] {
        let count: i64 = a
            .query_one(&format!("SELECT count(*) FROM {tbl} WHERE {pred}"), &[&id])
            .unwrap()
            .get(0);
        assert_eq!(count, 0, "expected zero rows in {tbl}");
    }
}

#[ignore]
#[test]
fn native_public_window_conflict_rechecks_expiry_after_wait() {
    let _guard = native::qualified_existing_db();
    let mut a = native::admin();
    ensure_0039_then_0040(&mut a);
    let mut obs = broker();
    let cancel_client = broker();
    let mut caller_brk = broker();
    caller_brk
        .batch_execute("SET statement_timeout = '10s'")
        .unwrap();

    let admin_pid: i32 = a.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
    let caller_pid: i32 = caller_brk
        .query_one("SELECT pg_backend_pid()", &[])
        .unwrap()
        .get(0);
    let broker_oid: u32 = caller_brk
        .query_one(
            "SELECT oid FROM pg_catalog.pg_roles WHERE rolname = session_user",
            &[],
        )
        .unwrap()
        .get(0);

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
    register_campaign(&reg).unwrap();
    let req_v = public_run_request_json(&reg, run_id, qref, &rel, now_ms + 600_000);
    let req = RunRequest::parse(&serde_json::to_vec(&req_v).unwrap()).unwrap();

    let mut runs = PgRunStore::new(broker());
    assert!(runs.start(&req, &rel).unwrap());
    let _run_guard = RunStopGuard {
        runs: PgRunStore::new(broker()),
        run_id,
    };
    runs.start_phase(run_id, RunPhase::DecisionOne).unwrap();
    runs.claim_phase(run_id, RunPhase::DecisionOne, &rel)
        .unwrap();
    let d1 = runs.https_step(run_id, 1).unwrap().decision_id;
    let _ = bind_public_d1_input(&mut runs, &req, d1);

    let t0 = db_now_ms(&mut obs);
    let orig_started = t0 - 100;
    let orig_decision_end = t0 + 15_000;
    let orig_phase_end = t0 + 20_000;
    let mut tx = a.transaction().unwrap();
    tx.execute(
        "INSERT INTO execution.inference_decision_windows \
         (e, c, d, writer_oid, started_at_ms, active_until_ms, decision_until_ms, phase_until_ms) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        &[
            &e,
            &c,
            &d1,
            &broker_oid,
            &orig_started,
            &(t0 + 10_000),
            &orig_decision_end,
            &orig_phase_end,
        ],
    )
    .unwrap();

    let handle = thread::spawn(move || {
        caller_brk
            .query_one(
                "SELECT execution.inference_window_ms($1, $2, $3)",
                &[&e, &c, &d1],
            )
            .map(|r| r.get::<_, i64>(0))
    });
    let child_guard = ChildGuard {
        cancel_client,
        caller_pid,
        handle: Some(handle),
    };

    let blocked_at_ms =
        wait_for_conflict_block(&mut obs, admin_pid, caller_pid, Duration::from_millis(1200))
            .expect("observe window conflict block");
    let cutoff_ms = blocked_at_ms + 50;
    tx.execute(
        "UPDATE execution.inference_decision_windows SET active_until_ms = $1 \
         WHERE e = $2 AND c = $3 AND d = $4",
        &[&cutoff_ms, &e, &c, &d1],
    )
    .unwrap();
    let committed_after_ms =
        wait_past_cutoff(&mut obs, cutoff_ms, Duration::from_millis(500)).expect("pass cutoff");
    tx.commit().unwrap();

    let res = child_guard.join();
    let err = match res {
        Ok(stale_ms) => panic!(
            "stale clock accepted after conflict wait: returned {stale_ms}ms \
             (blocked_at={blocked_at_ms}, cutoff={cutoff_ms}, committed_after={committed_after_ms})"
        ),
        Err(err) => err,
    };
    assert_db_raise(err, "inference_deadline", "window_conflict_recheck");
    assert_window_and_zero_effects(
        &mut a,
        run_id,
        e,
        c,
        d1,
        (
            broker_oid,
            orig_started,
            cutoff_ms,
            orig_decision_end,
            orig_phase_end,
        ),
    );
}
