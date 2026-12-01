//! PostgreSQL row-lock freshness, canonical integrity holds, and guarded block witnesses.
#![allow(dead_code)]

use crate::native;
use crate::pub_fixture::{
    PUBLIC_HOST, PUBLIC_RESOLVER, assert_db_raise, broker, db_now_ms, public_registration_json,
    register_campaign, sample_release, seed_public_qual,
};
use crate::public_head_fixture::{
    PUBLIC_TARGET_IPV4, admit_dns_for_asset, drive_d1_select_head, head_state_snapshot,
    setup_public_run, setup_two_rev_public_run, start_registered_campaign,
};
use duskweave::Fail;
use duskweave::m1_effect_session::attempt::HttpsAttemptStore;
use duskweave::m1_terrain_input::parse_terrain_dns_request;
use duskweave::mission::OperationId;
use duskweave::postgres_m1_effect::https_loop::PgHttpsAttemptStore;
use duskweave::postgres_m1_terrain::PgTerrainStore;
use duskweave::postgres_mission::PgMissionStore;
use duskweave::postgres_terrain_history::record_terrain_history;
use duskweave::trajectory::HistoryStatus;
use postgres::Client;
use serde_json::{Value, json};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use uuid::Uuid;

fn step_row_is_blocked_on(a: &mut Client, locker_pid: i32, brk_pid: i32) -> bool {
    a.query_one(
        "SELECT EXISTS(SELECT 1 FROM pg_locks l WHERE l.pid=$1 \
            AND l.relation='execution.https_loop_steps'::regclass \
            AND l.mode IN ('RowShareLock','RowExclusiveLock') AND l.granted) \
         AND $1 = ANY(pg_blocking_pids($2)) \
         AND EXISTS(SELECT 1 FROM pg_locks w WHERE w.pid=$2 \
            AND NOT w.granted AND w.locktype IN ('tuple','transactionid'))",
        &[&locker_pid, &brk_pid],
    )
    .unwrap()
    .get(0)
}

fn wait_for_step_lock_barrier(a: &mut Client, locker_pid: i32, brk_pid: i32) {
    let wait_until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < wait_until {
        if step_row_is_blocked_on(a, locker_pid, brk_pid) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("reserver {brk_pid} never reached https_loop_steps lock held by {locker_pid}");
}

fn wait_past_claim_expiry_with_lease(a: &mut Client, run_id: Uuid, cap_until_ms: i64) {
    let stop_wait = Instant::now() + Duration::from_secs(25);
    while db_now_ms(a) <= cap_until_ms + 150 {
        assert!(
            Instant::now() < stop_wait,
            "timed out waiting for claim expiry"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    let row = a
        .query_one(
            "SELECT ac.lease_until_ms, floor(extract(epoch FROM clock_timestamp())*1000)::bigint \
             FROM execution.autonomous_control ac WHERE ac.run_id=$1",
            &[&run_id],
        )
        .unwrap();
    assert!(
        row.get::<_, i64>(0) > row.get::<_, i64>(1),
        "run lease must remain current across claim expiry wait"
    );
}

fn reserve_across_step_row_lock(
    a: &mut Client,
    run_id: Uuid,
    hold_until_ms: Option<i64>,
) -> Result<Value, postgres::Error> {
    let mut locker = native::admin();
    let mut tx = locker.transaction().unwrap();
    let locker_pid: i32 = tx.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
    tx.query_one(
        "SELECT 1 FROM execution.https_loop_steps WHERE run_id=$1 AND step_index=1 FOR UPDATE",
        &[&run_id],
    )
    .unwrap();
    let (pid_tx, pid_rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        let mut brk = broker();
        let pid: i32 = brk
            .query_one("SELECT pg_backend_pid()", &[])
            .unwrap()
            .get(0);
        pid_tx.send(pid).unwrap();
        brk.query_one(
            "SELECT execution.live_https_loop_head_reserve($1,1)",
            &[&run_id],
        )
        .map(|row| row.get::<_, Value>(0))
    });
    let brk_pid = pid_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    wait_for_step_lock_barrier(a, locker_pid, brk_pid);
    if let Some(until_ms) = hold_until_ms {
        wait_past_claim_expiry_with_lease(a, run_id, until_ms);
    } else {
        std::thread::sleep(Duration::from_millis(150));
    }
    tx.rollback().unwrap();
    handle.join().unwrap()
}

pub(crate) fn assert_two_conn_row_lock_witness(a: &mut Client) {
    // 1. Expired claim witness: reserver blocks on step row lock before cap_until, passes it, then refuses.
    let (mut camp, mut runs) = setup_public_run(a, 16);
    let _ = drive_d1_select_head(a, &camp, &mut runs);
    let cap_until_s: i64 = a
        .query_one(
            "SELECT least(cc.valid_until, cc.perceived_at + least(ev.lowest_ttl_seconds, 60)) \
             FROM terrain.current_claims cc JOIN terrain.evaluations ev \
             USING (engagement_id, campaign_id, operation_id) \
             WHERE cc.engagement_id=$1 AND cc.campaign_id=$2",
            &[&camp.e, &camp.c],
        )
        .unwrap()
        .get(0);
    assert!(
        db_now_ms(a) < cap_until_s * 1000,
        "claim must still be unexpired before entering row-lock barrier"
    );
    let fence_before: i64 = a
        .query_one(
            "SELECT generation FROM execution.session_fences WHERE engagement_id=$1 AND campaign_id=$2",
            &[&camp.e, &camp.c],
        )
        .unwrap()
        .get(0);
    let err = reserve_across_step_row_lock(a, camp.run_id, Some(cap_until_s * 1000))
        .expect_err("post-wait expired claim must be refused");
    assert_db_raise(
        err,
        "live_premise_ineligible",
        "expired after row-lock wait",
    );
    let counts: (i64, i64, i64) = {
        let r = a
            .query_one(
                "SELECT (SELECT count(*) FROM execution.live_effect_sessions WHERE run_id=$1), \
                        (SELECT count(*) FROM execution.live_effect_events WHERE run_id=$1), \
                        (SELECT generation FROM execution.session_fences WHERE engagement_id=$2 AND campaign_id=$3)",
                &[&camp.run_id, &camp.e, &camp.c],
            )
            .unwrap();
        (r.get(0), r.get(1), r.get(2))
    };
    assert_eq!(counts, (0, 0, fence_before));
    camp.finish_lease();
    let _ = runs.stop(camp.run_id);

    // 2. Non-expired control: brief row-lock wait completes and reserves normally.
    let (mut ok_camp, mut ok_runs) = setup_public_run(a, 120);
    let _ = drive_d1_select_head(a, &ok_camp, &mut ok_runs);
    let reserved = reserve_across_step_row_lock(a, ok_camp.run_id, None)
        .expect("non-expired row-lock control must succeed");
    assert!(!reserved["attempt_id"].as_str().unwrap_or("").is_empty());
    let sess_count: i64 = a
        .query_one(
            "SELECT count(*) FROM execution.live_effect_sessions WHERE run_id=$1",
            &[&ok_camp.run_id],
        )
        .unwrap()
        .get(0);
    assert_eq!(sess_count, 1);
    ok_camp.finish_lease();
    let _ = ok_runs.stop(ok_camp.run_id);
}

fn replay_dns_conflict(
    mut dns_json: Value,
    op: OperationId,
    ipv4: &str,
    perceived_at: i64,
) -> Fail {
    dns_json["answers"] = json!([{"ipv4": ipv4, "ttl_seconds": 120}]);
    dns_json["perceived_at"] = json!(perceived_at);
    let parsed = parse_terrain_dns_request(&serde_json::to_vec(&dns_json).unwrap()).unwrap();
    let mut ms = PgMissionStore::new(native::client("DW_TEST_DATABASE_URL"));
    let mut ts = PgTerrainStore::new(native::client("DW_TERRAIN_DATABASE_URL"));
    ts.record_dns(&mut ms, &parsed, op).map(|_| ()).unwrap_err()
}

fn assert_canonical_hold_for_key(
    a: &mut Client,
    e: Uuid,
    c: Uuid,
    subject: &str,
    require_eq_frontier: bool,
    forbid_direct_conflict: bool,
    forbid_cur_anomaly: bool,
) {
    let row = a
        .query_one(
            "SELECT cc.claim_revision, \
                    EXISTS(SELECT 1 FROM terrain.claim_integrity_holds h WHERE \
                        (h.engagement_id, h.campaign_id, h.subject_name, h.claim_kind, h.vantage_ref, h.resolver_ipv4) \
                      = (cc.engagement_id, cc.campaign_id, cc.subject_name, cc.claim_kind, cc.vantage_ref, cc.resolver_ipv4) \
                        AND h.temporal_frontier >= (cc.payload->>'temporal_frontier')::bigint \
                        AND (NOT $4 OR h.temporal_frontier = (cc.payload->>'temporal_frontier')::bigint)), \
                    EXISTS(SELECT 1 FROM terrain.integrity_conflicts ic WHERE ic.engagement_id=cc.engagement_id \
                        AND ic.campaign_id=cc.campaign_id AND ic.claim_id=cc.claim_id AND ic.blocks_use), \
                    EXISTS(SELECT 1 FROM trajectory.terrain_history th WHERE th.engagement_id=cc.engagement_id \
                        AND th.campaign_id=cc.campaign_id AND th.operation_id=cc.operation_id AND th.status='anomaly') \
             FROM terrain.current_claims cc \
             WHERE cc.engagement_id=$1 AND cc.campaign_id=$2 AND cc.subject_name=$3",
            &[&e, &c, &subject, &require_eq_frontier],
        )
        .unwrap();
    assert!(
        row.get::<_, bool>(1),
        "expected canonical hold on routing key for {subject}"
    );
    assert!(
        !forbid_direct_conflict || !row.get::<_, bool>(2),
        "current claim must have no direct integrity conflict"
    );
    assert!(
        !forbid_cur_anomaly || !row.get::<_, bool>(3),
        "current claim must have no direct anomaly"
    );
    assert!(row.get::<_, i32>(0) > 0);
}

pub(crate) fn assert_canonical_integrity_holds(a: &mut Client) {
    // 1. Before reservation, after D1: earlier-revision conflict creates durable canonical hold -> blocks reserve.
    let (mut camp1, mut runs1, (op1, dns1), _) = setup_two_rev_public_run(a);
    let fence_before: i64 = a
        .query_one("SELECT generation FROM execution.session_fences WHERE engagement_id=$1 AND campaign_id=$2", &[&camp1.e, &camp1.c])
        .unwrap()
        .get(0);
    assert_eq!(
        replay_dns_conflict(dns1, op1, "93.184.216.35", (db_now_ms(a) / 1000) - 2),
        Fail::Conflict("input_mismatch"),
        "pre-reserve conflicting replay must surface input_mismatch"
    );
    assert_canonical_hold_for_key(a, camp1.e, camp1.c, PUBLIC_HOST, false, true, true);
    let err1 = broker()
        .query_one(
            "SELECT execution.live_https_loop_head_reserve($1,1)",
            &[&camp1.run_id],
        )
        .expect_err("canonical hold must block reserve");
    assert_db_raise(
        err1,
        "live_premise_ineligible",
        "canonical hold blocks reserve",
    );
    let after1 = a
        .query_one(
            "SELECT (SELECT count(*) FROM execution.live_effect_sessions WHERE run_id=$1), \
                    (SELECT count(*) FROM execution.live_effect_events WHERE run_id=$1), \
                    (SELECT generation FROM execution.session_fences WHERE engagement_id=$2 AND campaign_id=$3)",
            &[&camp1.run_id, &camp1.e, &camp1.c],
        )
        .unwrap();
    assert_eq!(
        (
            after1.get::<_, i64>(0),
            after1.get::<_, i64>(1),
            after1.get::<_, i64>(2)
        ),
        (0, 0, fence_before)
    );
    camp1.finish_lease();
    let _ = runs1.stop(camp1.run_id);

    // 2 & 3. After reservation on public HEAD (all clients pre-opened to stay inside 5000 ms HEAD deadline).
    let (mut camp2, mut runs2, (op2_1, mut dns2_1), (op2_2, dns2_2)) = setup_two_rev_public_run(a);
    let (mut ms, mut ts, mut tj) = (
        PgMissionStore::new(native::client("DW_TEST_DATABASE_URL")),
        PgTerrainStore::new(native::client("DW_TERRAIN_DATABASE_URL")),
        native::client("DW_TRAJECTORY_DATABASE_URL"),
    );
    let (mut brk, mut store) = (broker(), PgHttpsAttemptStore::new(broker()));
    let session = store
        .reserve_head(camp2.run_id, 1)
        .expect("reserve before hold");
    let g = session.request.session_generation as i64;

    // 2. Active HEAD fence rejects earlier-op conflict INSERT (terrain_accept_refused); HEAD remains current.
    assert!(
        brk.query_one(
            "SELECT execution.live_attempt_current($1,$2)",
            &[&session.attempt_id, &g]
        )
        .is_ok()
    );
    let snap = |adm: &mut Client| {
        head_state_snapshot(
            adm,
            camp2.e,
            camp2.c,
            camp2.run_id,
            session.attempt_id,
            PUBLIC_HOST,
        )
    };
    let snap_before = snap(a);
    dns2_1["answers"] = json!([{"ipv4": "93.184.216.35", "ttl_seconds": 120}]);
    dns2_1["perceived_at"] = json!((db_now_ms(a) / 1000) - 1);
    let parsed_c1 = parse_terrain_dns_request(&serde_json::to_vec(&dns2_1).unwrap()).unwrap();
    let fenced_err = ts
        .record_dns(&mut ms, &parsed_c1, op2_1)
        .map(|_| ())
        .unwrap_err();
    assert_eq!(
        fenced_err,
        Fail::State("terrain_accept_refused"),
        "active HEAD fence must refuse conflict INSERT"
    );
    assert_eq!(snap(a), snap_before);
    assert!(
        brk.query_one(
            "SELECT execution.live_attempt_current($1,$2)",
            &[&session.attempt_id, &g]
        )
        .is_ok()
    );

    // 3. Compositional evidence: current-rev anomaly via record_terrain_history creates durable hold -> blocks current/may_start.
    let parsed_cur = parse_terrain_dns_request(&serde_json::to_vec(&dns2_2).unwrap()).unwrap();
    let mut bad_ev = ts
        .inspect_dns(&mut ms, &parsed_cur, op2_2)
        .unwrap()
        .unwrap()
        .0;
    bad_ev.request_hash = "f".repeat(64);
    assert_eq!(
        record_terrain_history(&mut tj, &bad_ev).unwrap(),
        HistoryStatus::Anomaly
    );
    let cur_anom: bool = a
        .query_one(
            "SELECT EXISTS(SELECT 1 FROM trajectory.terrain_history WHERE engagement_id=$1 AND campaign_id=$2 AND operation_id=$3 AND status='anomaly')",
            &[&camp2.e, &camp2.c, &op2_2.0],
        )
        .unwrap()
        .get(0);
    assert!(cur_anom, "current-operation anomaly must be durable");
    assert_canonical_hold_for_key(a, camp2.e, camp2.c, PUBLIC_HOST, true, true, false);
    assert_db_raise(
        brk.query_one(
            "SELECT execution.live_attempt_current($1,$2)",
            &[&session.attempt_id, &g],
        )
        .unwrap_err(),
        "live_premise_ineligible",
        "anomaly hold blocks current-use",
    );
    assert_db_raise(
        brk.query_one(
            "SELECT execution.live_attempt_may_start($1,$2)",
            &[&session.attempt_id, &g],
        )
        .unwrap_err(),
        "live_premise_ineligible",
        "anomaly hold blocks may_start",
    );
    assert_eq!(
        store.may_start(&session).unwrap_err(),
        Fail::State("live_effect_release_refused")
    );
    assert_eq!(snap(a), snap_before);
    assert!(snap_before.ic_cnt == 0);
    assert!(
        !snap_before.possibly_started
            && snap_before.granted_phase.is_none()
            && snap_before.phases == ["reserved"]
    );
    camp2.finish_lease();
    let _ = runs2.stop(camp2.run_id);

    // Unrelated-key hold does not block the positive path.
    assert_unrelated_key_hold_allows_positive(a);
}

fn assert_unrelated_key_hold_allows_positive(a: &mut Client) {
    let (e, c, run_id, qref) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let rel = sample_release();
    seed_public_qual(a, qref, &rel);
    let now_ms = db_now_ms(a);
    let now_s = now_ms / 1000;
    let mut reg = public_registration_json(e, c, qref, &rel, now_s);
    let asset1 = Uuid::new_v4();
    reg["included_assets"]
        .as_array_mut()
        .unwrap()
        .push(json!(asset1));
    reg["m1_permission"]["contact_rules"]
        .as_array_mut()
        .unwrap()
        .push(
            json!({"asset_ref": asset1, "rule": {"exact": "other.example.invalid"}, "priority": 2}),
        );
    register_campaign(&reg).unwrap();
    let _ = admit_dns_for_asset(
        &reg,
        0,
        PUBLIC_HOST,
        "operator_reviewed_dns",
        PUBLIC_TARGET_IPV4,
        120,
        now_s - 5,
        0,
        true,
    );
    let (op_other, dns_other) = admit_dns_for_asset(
        &reg,
        1,
        "other.example.invalid",
        "operator_reviewed_dns",
        "93.184.216.36",
        120,
        now_s - 4,
        0,
        true,
    );
    assert_eq!(
        replay_dns_conflict(dns_other, op_other, "93.184.216.37", now_s - 1),
        Fail::Conflict("input_mismatch")
    );
    assert_canonical_hold_for_key(a, e, c, "other.example.invalid", false, false, true);

    let (mut camp, mut runs, _, _) = start_registered_campaign(
        e,
        c,
        run_id,
        qref,
        rel,
        now_ms,
        reg,
        true,
        op_other,
        json!(null),
    );
    let _ = drive_d1_select_head(a, &camp, &mut runs);
    let mut store = PgHttpsAttemptStore::new(broker());
    let session = store
        .reserve_head(camp.run_id, 1)
        .expect("unrelated hold must not block reserve");
    assert!(
        store.may_start(&session).is_ok(),
        "unrelated hold must not block may_start"
    );
    let _ = PUBLIC_RESOLVER;
    camp.finish_lease();
    let _ = runs.stop(camp.run_id);
}

pub(crate) fn run_all(a: &mut Client) {
    assert_two_conn_row_lock_witness(a);
    assert_canonical_integrity_holds(a);
    crate::public_head_protocol::assert_guarded_block_sql(a);
}
