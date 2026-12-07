//! Two-session proofs that guarded-state writers and the qualification insert exclude each other.
//! Every insert runs the production PostgreSQL request path on the job-owned cluster.

use super::super::binding::CandidateSqlRow;
use super::super::dev_deploy::{
    DevPgOp, DevPgRequest, DevPgResponse, execute_dev_pg_for_test, set_test_commit_hook,
};
use super::super::host::resolve_core_account;
use super::super::input::{new_random_uuid_v4, system_now_ms};
use super::deployment_fixture::TestWorkspace;
use super::dev_deploy::helpers;
use postgres::{Client, NoTls};
use std::cell::RefCell;
use std::rc::Rc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const GUARDED: [&str; 5] = [
    "autonomous_control",
    "https_loop_steps",
    "live_effect_control",
    "live_qualifications",
    "session_fences",
];
const ACTIVE_FENCE_SQL: &str = "INSERT INTO execution.session_fences(engagement_id, campaign_id, phase, operation_id, writer_oid) VALUES ('11111111-1111-4111-8111-111111111111','22222222-2222-4222-8222-222222222222','fixture_effects','66666666-6666-4666-8666-666666666666',10)";
const IDLE_FENCE_SQL: &str =
    "UPDATE execution.session_fences SET phase = 'idle', operation_id = NULL, writer_oid = NULL";

/// The writer and the second insert left waiting behind the paused commit.
type Blocked = (JoinHandle<()>, JoinHandle<DevPgResponse>);

struct CommitHookReset;

impl Drop for CommitHookReset {
    fn drop(&mut self) {
        set_test_commit_hook(None);
    }
}

fn connect(dsn: &str) -> Client {
    Client::connect(dsn, NoTls).expect("owned test cluster connection")
}

fn insert_request(base: &DevPgRequest, from_ms: i64, until_ms: i64) -> DevPgRequest {
    let hash = "a".repeat(64);
    let mut req = base.clone();
    req.op = DevPgOp::InsertAndReadback {
        row: Box::new(CandidateSqlRow {
            qualification_ref: new_random_uuid_v4().unwrap().to_string(),
            run_profile: "autonomous-https-genai-live-v1".into(),
            purpose: "LIVE".into(),
            release_sha256: hash.clone(),
            launcher_sha256: hash.clone(),
            capture_sha256: hash.clone(),
            exporter_sha256: hash.clone(),
            image_digest: format!("sha256:{hash}"),
            manifest_sha256: hash,
            boot_id: new_random_uuid_v4().unwrap().to_string(),
            resolver_ipv4: "1.1.1.1".into(),
            valid_from_ms: from_ms,
            valid_until_ms: until_ms,
        }),
        now_ms: system_now_ms().unwrap(),
    };
    req
}

fn live_insert(base: &DevPgRequest) -> DevPgRequest {
    let now = system_now_ms().unwrap();
    insert_request(base, now - 10_000, now + 120_000)
}

fn spawn_insert(req: DevPgRequest) -> JoinHandle<DevPgResponse> {
    std::thread::spawn(move || execute_dev_pg_for_test(req))
}

/// Waits for an observed ungranted lock on `table`, so ordering never depends on timing.
fn await_lock_wait(monitor: &mut Client, table: &str) {
    let end = Instant::now() + Duration::from_secs(4);
    loop {
        let waiting: i64 = monitor
            .query_one(
                "SELECT count(*) FROM pg_locks l JOIN pg_class c ON c.oid = l.relation WHERE NOT l.granted AND c.relname = $1 AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database())",
                &[&table],
            )
            .unwrap()
            .get(0);
        if waiting > 0 {
            return;
        }
        assert!(Instant::now() < end, "no lock wait observed on {table}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn exclusive_holds(monitor: &mut Client) -> Vec<String> {
    monitor
        .query(
            "SELECT c.relname::text FROM pg_locks l JOIN pg_class c ON c.oid = l.relation WHERE l.granted AND l.mode = 'ShareRowExclusiveLock' AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database()) ORDER BY 1",
            &[],
        )
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

fn qualification_count(monitor: &mut Client) -> i64 {
    monitor
        .query_one("SELECT count(*) FROM execution.live_qualifications", &[])
        .unwrap()
        .get(0)
}

fn assert_rejected(resp: &DevPgResponse, reason: &str) {
    assert!(!resp.ok, "insert must be refused");
    assert_eq!(resp.error_reason.as_deref(), Some(reason));
}

fn writer_first(dsn: &str, base: &DevPgRequest, monitor: &mut Client) {
    let mut writer = connect(dsn);
    writer.batch_execute("BEGIN").unwrap();
    writer.batch_execute(ACTIVE_FENCE_SQL).unwrap();
    let insert = spawn_insert(live_insert(base));
    await_lock_wait(monitor, "session_fences");
    writer.batch_execute("COMMIT").unwrap();
    assert_rejected(&insert.join().unwrap(), "active_session_fence_present");
    writer.batch_execute(IDLE_FENCE_SQL).unwrap();
    assert_eq!(qualification_count(monitor), 0);
}

fn bounded_lock_failure(dsn: &str, base: &DevPgRequest, monitor: &mut Client) {
    let mut writer = connect(dsn);
    writer
        .batch_execute("BEGIN; LOCK TABLE execution.live_effect_control IN ROW EXCLUSIVE MODE")
        .unwrap();
    let started = Instant::now();
    let resp = execute_dev_pg_for_test(live_insert(base));
    assert_rejected(&resp, "sql_guarded_state_lock_failed");
    assert!(started.elapsed() < Duration::from_secs(15));
    writer.batch_execute("ROLLBACK").unwrap();
    assert_eq!(qualification_count(monitor), 0);
}

fn expiry_during_lock_wait(dsn: &str, base: &DevPgRequest, monitor: &mut Client) {
    let mut writer = connect(dsn);
    writer
        .batch_execute("BEGIN; LOCK TABLE execution.session_fences IN ROW EXCLUSIVE MODE")
        .unwrap();
    let now = system_now_ms().unwrap();
    let until = now + 1_500;
    let insert = spawn_insert(insert_request(base, now - 10_000, until));
    await_lock_wait(monitor, "session_fences");
    while system_now_ms().unwrap() <= until {
        std::thread::sleep(Duration::from_millis(20));
    }
    writer.batch_execute("ROLLBACK").unwrap();
    assert_rejected(
        &insert.join().unwrap(),
        "validity_window_exhausted_before_insert",
    );
    assert_eq!(qualification_count(monitor), 0);
}

/// While the insert is uncommitted, an ordinary writer and a second deploy both have to wait.
fn insert_first(dsn: &str, base: &DevPgRequest, monitor: &mut Client) {
    let _reset = CommitHookReset;
    let blocked: Rc<RefCell<Option<Blocked>>> = Rc::default();
    let slot = blocked.clone();
    let (dsn_owned, second) = (dsn.to_owned(), live_insert(base));
    set_test_commit_hook(Some(Box::new(move || {
        let mut observer = connect(&dsn_owned);
        assert_eq!(exclusive_holds(&mut observer), GUARDED);
        let writer_dsn = dsn_owned.clone();
        let writer = std::thread::spawn(move || {
            connect(&writer_dsn)
                .batch_execute(ACTIVE_FENCE_SQL.replace("11111111", "33333333").as_str())
                .expect("writer proceeds after commit");
        });
        await_lock_wait(&mut observer, "session_fences");
        let competing = spawn_insert(second);
        await_lock_wait(&mut observer, "autonomous_control");
        assert!(!writer.is_finished() && !competing.is_finished());
        *slot.borrow_mut() = Some((writer, competing));
    })));
    let first = execute_dev_pg_for_test(live_insert(base));
    assert!(first.ok, "{:?}", first.error_reason);
    let (writer, competing) = blocked.borrow_mut().take().expect("commit hook ran");
    writer.join().unwrap();
    let competing = competing.join().unwrap();
    assert!(!competing.ok, "a second concurrent grant must be refused");
    assert!(
        matches!(
            competing.error_reason.as_deref(),
            Some("current_qualification_grant_present" | "active_session_fence_present")
        ),
        "{:?}",
        competing.error_reason
    );
    assert_eq!(qualification_count(monitor), 1);
}

#[test]
fn dev_deploy_pg_qualification_insert_excludes_guarded_writers_through_commit() {
    let ws = TestWorkspace::create("dd_lock", false, true);
    let env = ws.deploy_env(false);
    let op_id = new_random_uuid_v4().unwrap().to_string();
    let core = resolve_core_account(&env).unwrap();
    let custody = helpers::provision_test_pg(&env, &op_id, &core);
    let dsn = custody.admin_dsn.clone();
    let base = DevPgRequest {
        operation_id: op_id,
        expected_database: env.database.clone(),
        expected_role_prefix: env.role_prefix.clone(),
        custody,
        op: DevPgOp::ProbeCompatible { now_ms: 0 },
    };
    let mut monitor = connect(&dsn);
    writer_first(&dsn, &base, &mut monitor);
    bounded_lock_failure(&dsn, &base, &mut monitor);
    expiry_during_lock_wait(&dsn, &base, &mut monitor);
    insert_first(&dsn, &base, &mut monitor);
}
