//! Exact 0042 overlay: its three function definitions, ACL contract and history-table counters.
use crate::decision_context_fixture::snapshot;
use crate::native;
use crate::pub_fixture::{ALL_ROLES, can_exec, catalog_row, expected_fn_sha256};
use crate::public_head_fixture::ensure_0041;
use postgres::Client;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

pub(crate) const SQL_0042: &str =
    include_str!("../../migrations/0042_public_https_decision_context.sql");
const SNAPSHOT_FN: &str = "execution.public_https_effect_snapshot";
const SUCCESSOR_FN: &str = "execution.assert_successor_pack";
const PACK_FN: &str = "execution.assert_autonomous_pack";
/// The only procedures 0042 may add or change, keyed as `proc_digests` names them.
const CHANGED_0042: [&str; 3] = [
    "execution.assert_autonomous_pack(uuid, uuid, uuid, jsonb, jsonb)",
    "execution.assert_successor_pack(jsonb, jsonb, jsonb)",
    "execution.public_https_effect_snapshot(uuid, uuid, uuid, uuid)",
];

pub(crate) fn is_at_0042(a: &mut Client) -> bool {
    let sql = "SELECT to_regprocedure('execution.public_https_effect_snapshot(uuid,uuid,uuid,uuid)') IS NOT NULL";
    let present: bool = a.query_one(sql, &[]).unwrap().get(0);
    let exact = |a: &mut Client, f| {
        catalog_row(a, f).get::<_, String>(6) == expected_fn_sha256(SQL_0042, f)
    };
    present
        && [SNAPSHOT_FN, SUCCESSOR_FN, PACK_FN]
            .iter()
            .all(|f| exact(a, f))
}

/// Apply the exact 0042 overlay over a 0041 database; idempotent for the shared fixture.
pub(crate) fn ensure_0042(a: &mut Client) {
    ensure_0041(a);
    if !is_at_0042(a) {
        a.batch_execute(SQL_0042).expect("apply exact 0042 overlay");
        assert!(is_at_0042(a));
    }
}

/// Catalog and ACL contract of the Broker-only accounting port and the two pack assertions.
pub(crate) fn assert_port_acl(a: &mut Client) {
    let row = catalog_row(a, SNAPSHOT_FN);
    let (cfg, oid): (Vec<String>, u32) = (row.get(2), row.get(5));
    assert!(row.get::<_, bool>(0), "security definer");
    assert_eq!(row.get::<_, String>(1), "s", "STABLE");
    assert!(cfg.iter().any(|c| c == "search_path=pg_catalog, pg_temp"));
    assert!(
        !row.get::<_, bool>(3) && !row.get::<_, bool>(7),
        "PUBLIC/pg_roles"
    );
    let owner: u32 = catalog_row(a, "execution.run_record").get(4);
    assert_eq!(row.get::<_, u32>(4), owner);
    for role in ALL_ROLES {
        assert_eq!(can_exec(a, role, oid), *role == "dw_m1_broker", "{role}");
    }
    let siblings = [
        "DW_TEST_DATABASE_URL",
        "DW_COGNITION_DATABASE_URL",
        "DW_TERRAIN_DATABASE_URL",
        "DW_TRAJECTORY_DATABASE_URL",
        "DW_STOP_WRITER_DATABASE_URL",
    ];
    for var in siblings {
        let id = Uuid::from_u128(7);
        let err = snapshot(&mut native::client(var), [id; 3], id).expect_err(var);
        assert_eq!(
            err.code(),
            Some(&postgres::error::SqlState::INSUFFICIENT_PRIVILEGE)
        );
    }
    // The two assertions keep their prior contract: successor private IMMUTABLE invoker,
    // autonomous private VOLATILE definer; neither is executable by any role.
    for (name, secdef, volatility) in [(SUCCESSOR_FN, false, "i"), (PACK_FN, true, "v")] {
        let row = catalog_row(a, name);
        let oid: u32 = row.get(5);
        assert_eq!(
            (row.get::<_, bool>(0), row.get::<_, String>(1)),
            (secdef, volatility.into())
        );
        assert!(
            !row.get::<_, bool>(3) && !row.get::<_, bool>(7),
            "{name} PUBLIC/pg_roles"
        );
        assert!(
            ALL_ROLES.iter().all(|r| !can_exec(a, r, oid)),
            "{name} executable"
        );
    }
}

/// Row counts of the history-bearing tables an upgrade must leave untouched.
pub(crate) fn table_counts(a: &mut Client) -> [i64; 5] {
    let row = a
        .query_one(
            "SELECT (SELECT count(*) FROM execution.autonomous_runs), \
                    (SELECT count(*) FROM execution.https_loop_steps), \
                    (SELECT count(*) FROM execution.live_effect_sessions), \
                    (SELECT count(*) FROM cognition.reasoning_decisions), \
                    (SELECT count(*) FROM trajectory.reasoning_history)",
            &[],
        )
        .unwrap();
    std::array::from_fn(|i| row.get(i))
}

/// Body digest of every procedure in the project schemas, keyed by signature.
pub(crate) fn proc_digests(a: &mut Client) -> BTreeMap<String, String> {
    let sql = "SELECT n.nspname || '.' || p.proname || '(' || pg_catalog.oidvectortypes(p.proargtypes) || ')', \
               encode(sha256(convert_to(replace(p.prosrc, E'\\r\\n', E'\\n'), 'UTF8')), 'hex') \
               FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
               WHERE n.nspname IN ('mission','trajectory','execution','cognition','terrain')";
    let rows = a.query(sql, &[]).unwrap();
    rows.into_iter().map(|r| (r.get(0), r.get(1))).collect()
}

/// Exactly the three 0042 procedures differ between two digest maps; none was removed.
pub(crate) fn assert_exact_changed_set(
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
) {
    let changed: BTreeSet<&str> = after
        .iter()
        .filter(|(k, v)| before.get(*k) != Some(*v))
        .map(|(k, _)| k.as_str())
        .collect();
    assert_eq!(changed, BTreeSet::from(CHANGED_0042), "changed procedures");
    assert!(
        before.keys().all(|k| after.contains_key(k)),
        "no procedure removed"
    );
}
