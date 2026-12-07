//! Read-only `--inspect` binding, failure precedence, and SQL-observation certainty.

use super::super::dev_deploy::{
    DevPgRequest, DevPgResponse, run_dev_inspect_with_now, set_test_hooks,
};
use super::super::input::{DRes, DeployError};
use super::dev_deploy_completion::{DevAttempt, DevFixture, HookReset};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const PARTIAL: &str = "PARTIAL_OR_MISMATCHED_STATE";

fn replace_protected(path: &Path, bytes: &[u8]) {
    if path.exists() {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o400)).unwrap();
}

fn disposition(fx: &DevFixture, a: &DevAttempt) -> String {
    run_dev_inspect_with_now(&a.op_id, &fx.env, a.now)
        .unwrap()
        .effective_disposition
}

/// Applies one change to one evidence file, observes the view, and restores the original.
fn with_mutation(fx: &DevFixture, a: &DevAttempt, path: &PathBuf, key: &str, val: Value) -> String {
    let original = fs::read(path).unwrap();
    let mut doc: Value = serde_json::from_slice(&original).unwrap();
    assert_ne!(doc[key], val, "mutation of {key} must change the evidence");
    doc[key] = val;
    replace_protected(path, &serde_json::to_vec_pretty(&doc).unwrap());
    let seen = disposition(fx, a);
    replace_protected(path, &original);
    seen
}

fn install_pg_hook(hook: fn(&DevPgRequest) -> DRes<DevPgResponse>) {
    set_test_hooks(None, None, Some(Box::new(hook)));
}

fn unobserved_sql(_: &DevPgRequest) -> DRes<DevPgResponse> {
    Err(DeployError::unknown("dev_pg_timeout"))
}

fn observed_missing_row(req: &DevPgRequest) -> DRes<DevPgResponse> {
    Ok(serde_json::from_value(json!({
        "ok": true,
        "operation_id": req.operation_id,
        "database": req.expected_database,
        "result": { "Inspect": { "row": null, "counts": {
            "active_autonomous_control": 0, "active_session_fences": 0,
            "active_or_protected_steps": 0, "unconfirmed_effect_control": 0,
            "current_grants": 0,
        }}},
        "error_status": null,
        "error_reason": null,
    }))
    .unwrap())
}

#[test]
fn dev_deploy_pg_inspect_requires_one_coherent_terminal_tuple() {
    let _reset = HookReset;
    let fx = DevFixture::new("dd_insp");
    let a = fx.attempt();
    fx.deploy(&a).expect("clean success control");
    assert_eq!(disposition(&fx, &a), "READY_CANDIDATE");

    let dir = fx.ws.report_root.join(&a.op_id);
    let receipt = dir.join("deploy-receipt.json");
    let other = "99999999-9999-4999-8999-999999999999";
    for (key, val) in [
        ("operation_id", json!(other)),
        ("qualification_ref", json!(other)),
        ("manifest_sha256", json!("0".repeat(64))),
        ("image_digest", json!(format!("sha256:{}", "0".repeat(64)))),
        ("installed_hashes", json!({})),
        ("status", json!("INCOMPLETE")),
        ("ready_for_authorized_run", json!(false)),
        ("public_effect_verified", json!(true)),
        ("pilot_ready", json!(true)),
    ] {
        assert_eq!(with_mutation(&fx, &a, &receipt, key, val), PARTIAL, "{key}");
    }
    let journal = dir.join("phase-journal.json");
    for (key, val) in [
        ("qualification_ref", json!(other)),
        ("phase", json!("native_verified")),
        ("status", json!("INCOMPLETE")),
        ("reason", json!("late_failure")),
    ] {
        assert_eq!(with_mutation(&fx, &a, &journal, key, val), PARTIAL, "{key}");
    }
    let request = dir.join("operation-request.json");
    assert_eq!(
        with_mutation(&fx, &a, &request, "operation_id", json!(other)),
        PARTIAL
    );

    let saved = fs::read(&journal).unwrap();
    fs::remove_file(&journal).unwrap();
    assert_eq!(disposition(&fx, &a), PARTIAL);
    replace_protected(&journal, &saved);

    install_pg_hook(unobserved_sql);
    let view = run_dev_inspect_with_now(&a.op_id, &fx.env, a.now).unwrap();
    assert_eq!(
        view.effective_disposition,
        "UNKNOWN_SQL_UNOBSERVED_ACTIVE_MANIFEST_PRESENT"
    );
    assert!(view.sql_row.is_none() && view.sql_state.is_none());

    install_pg_hook(observed_missing_row);
    let view = run_dev_inspect_with_now(&a.op_id, &fx.env, a.now).unwrap();
    assert_eq!(view.effective_disposition, PARTIAL);
    assert!(view.sql_row.is_none() && view.sql_state.is_some());
    set_test_hooks(None, None, None);

    // Every other artifact still matches; the recorded failure alone withholds readiness.
    assert_eq!(disposition(&fx, &a), "READY_CANDIDATE");
    replace_protected(
        &dir.join("failure-record.json"),
        &serde_json::to_vec_pretty(&json!({
            "status": "UNKNOWN", "operation_id": a.op_id, "reason": "late_failure",
            "manifest_quarantined": true, "invalidation_confirmed": false,
            "possible_committed_sql": true, "runtime_refusal_guaranteed": false,
            "detail": "synthetic",
        }))
        .unwrap(),
    );
    let view = run_dev_inspect_with_now(&a.op_id, &fx.env, a.now).unwrap();
    assert_eq!(
        view.effective_disposition,
        "UNKNOWN_UNRESOLVED_ACTIVE_MANIFEST_PRESENT"
    );
    assert!(view.receipt.is_some() && view.sql_row.is_some());
}
