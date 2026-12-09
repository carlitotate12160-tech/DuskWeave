//! Isolated 0041 -> 0042 upgrade lanes: each runs alone on its own disposable database.
use crate::decision_context_catalog::{
    SQL_0042, assert_exact_changed_set, assert_port_acl, is_at_0042, proc_digests, table_counts,
};
use crate::decision_context_fixture::{assert_old_calls_bind, other_campaign_calls, stored_calls};
use crate::https_support;
use crate::native;
use crate::public_head_fixture::ensure_0041;
use postgres::Client;
use serde_json::Value;
use uuid::Uuid;

#[ignore]
#[test]
fn fresh_0041_to_0042_preserves_empty_state() {
    let _guard = native::qualified_existing_db();
    let mut a = native::admin();
    ensure_0041(&mut a);
    assert!(!is_at_0042(&mut a), "fresh upgrade must start before 0042");
    assert_eq!(table_counts(&mut a), [0; 5]);
    let before = proc_digests(&mut a);
    a.batch_execute(SQL_0042).expect("apply exact 0042");
    assert!(is_at_0042(&mut a));
    assert_eq!(table_counts(&mut a), [0; 5]);
    assert_port_acl(&mut a);
    let after = proc_digests(&mut a);
    assert_exact_changed_set(&before, &after);
    println!("FRESH_0041_TO_0042_WITNESS changed=3");
}

#[ignore]
#[test]
fn populated_0041_to_0042_preserves_history() {
    let _guard = native::qualified_existing_db();
    let mut a = native::admin();
    ensure_0041(&mut a);
    assert!(!is_at_0042(&mut a), "needs a pre-0042 DB");
    let (_srv, reqs) = https_support::start_server(https_support::principal_witness_proposal);
    let q = https_support::registered_with(0xf402, |_| {});
    let uuid = |v: &Value| Uuid::parse_str(v.as_str().unwrap()).unwrap();
    let m = &q["context"]["mission"];
    let (run_id, e, c) = (
        uuid(&q["run_id"]),
        uuid(&m["engagement_id"]),
        uuid(&m["campaign_id"]),
    );
    let (ok, receipt) = https_support::run_cli(&q);
    assert!(ok && receipt["status"] == "completed", "{receipt}");
    assert_eq!(reqs.lock().unwrap().len(), 4);
    let (counts, calls) = (table_counts(&mut a), stored_calls(&mut a, e, c, None));
    assert_eq!(calls.len(), 4);
    let charged = |a: &mut Client| -> Value {
        let sql = "SELECT execution.inference_capacity_snapshot($1,$2)->'charged'";
        a.query_one(sql, &[&e, &c]).unwrap().get(0)
    };
    let charged_before = charged(&mut a);
    assert_eq!(assert_old_calls_bind(&mut a, e, c), 4);
    // Calls another binary stored before this one (for example a pre-0042 public run).
    let others = other_campaign_calls(&mut a, c);

    a.batch_execute(SQL_0042).expect("apply 0042");
    assert!(is_at_0042(&mut a));
    assert_port_acl(&mut a);
    assert_eq!(table_counts(&mut a), counts);
    assert_eq!(
        stored_calls(&mut a, e, c, None),
        calls,
        "calls byte-identical"
    );
    assert_eq!(assert_old_calls_bind(&mut a, e, c), 4);
    assert_eq!(
        other_campaign_calls(&mut a, c),
        others,
        "others byte-identical"
    );
    assert_eq!(charged(&mut a), charged_before);
    let id = run_id.to_string();
    let (ok1, r1) = https_support::cli(&["m1-run-recover", "--run", &id]);
    let (ok2, r2) = https_support::cli(&["m1-run-recover", "--run", &id]);
    let (ok3, r3) = https_support::cli(&["m1-run-inspect", "--run", &id]);
    assert!(ok1 && ok2 && ok3);
    assert_eq!((&r1, &r2, &r3), (&receipt, &receipt, &receipt));
    assert_eq!(reqs.lock().unwrap().len(), 4, "no replay on recovery");
    println!(
        "POPULATED_0041_TO_0042_WITNESS run_id={id} counts={counts:?} foreign_campaigns={}",
        others.len()
    );
}
