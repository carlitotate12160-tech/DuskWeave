//! Read-only `--inspect` binding, failure precedence, and SQL-observation certainty.

use super::super::dev_deploy::{
    DevDeployRequest, DevPgRequest, DevPgResponse, retain_native_failure, run_dev_inspect_with_now,
    run_native_verifier_subprocess, set_test_hooks, verify_native_boundary_for_test,
};
use super::super::input::{DRes, DeployError, MAX_MANIFEST_BYTES};
use super::super::process::OperationBudget;
use super::TestWorkspace;
use super::dev_deploy::helpers;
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

#[test]
fn dev_deploy_failed_native_verifier_keeps_its_markers_for_inspect() {
    let ws = TestWorkspace::create("dd_nat_keep", false, false);
    let env = ws.deploy_env(false);
    let script = ws.root.join("nat_fail.sh");
    // libtest prints the test name on the same line as the first marker.
    let body = r#"#!/bin/sh
if [ "$1" = "--list" ]; then printf 'dev_host_native::dev_host_native_boundary_verifier: test\n'; exit 0; fi
printf 'test dev_host_native::x ... DW_DEV_NATIVE_PASSED:negative_wrong_ip\n'
printf 'unrelated output\nDW_DEV_NATIVE_UNRESOLVED:bad\001byte\n'
printf 'noise' >&2
exit 4
"#;
    fs::write(&script, body).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o500)).unwrap();
    let op_id = "33333333-3333-4333-8333-333333333333";
    let hash = "a".repeat(64);
    let spec = json!({ "size": 1, "sha256": hash });
    let req: DevDeployRequest = serde_json::from_value(json!({
        "version": "m1_dev_host_deploy_v1", "operation_id": op_id,
        "source_root": "/srv/src", "source_commit": "b".repeat(40), "source_tree": "c".repeat(40),
        "operator_sha256": hash, "artifact_dir": "/srv/artifacts",
        "binaries": {
            "duskweave": spec, "dw-boundary-launcher": spec,
            "dw-dns-capture": spec, "dw-dns-exporter": spec,
        },
        "image_digest": format!("sha256:{hash}"), "native_test_exe": script.to_string_lossy(),
        "native_test_sha256": hash, "resolver_ipv4": "1.1.1.1",
        "valid_from_ms": 1, "valid_until_ms": 2,
    }))
    .unwrap();
    let installed = ["dw-boundary-launcher", "dw-dns-capture", "dw-dns-exporter"]
        .map(|name| (name.to_owned(), hash.clone()))
        .into();

    let err = verify_native_boundary_for_test(&env, &req, &installed).unwrap_err();
    assert_eq!(err.reason, "native_verifier_cleanup_unresolved");

    let view = run_dev_inspect_with_now(op_id, &env, 1).unwrap();
    assert_eq!(view.effective_disposition, "NO_ACTIVE_MANIFEST");
    assert!(view.failure_record.is_none());
    let kept = view
        .native_verifier_failure
        .expect("verifier report retained");
    assert_eq!(
        (
            kept.operation_id.as_str(),
            kept.status.as_str(),
            kept.reason.as_str()
        ),
        (op_id, "UNKNOWN", "native_verifier_cleanup_unresolved")
    );
    assert_eq!((kept.exit_code, kept.stderr_bytes), (Some(4), 5));
    assert_eq!(
        kept.markers,
        [
            "DW_DEV_NATIVE_PASSED:negative_wrong_ip",
            "DW_DEV_NATIVE_UNRESOLVED:bad?byte",
        ]
    );
}

#[test]
fn dev_deploy_native_failure_markers_stay_readable_by_inspect() {
    let ws = TestWorkspace::create("dd_nat_bound", false, false);
    let script = ws.root.join("nat_flood.sh");
    // Quotes double under JSON escaping, the largest serialized case.
    let body = r#"#!/bin/sh
if [ "$1" = "--list" ]; then echo 'dev_host_native::dev_host_native_boundary_verifier: test'; exit 0; fi
long=$(printf '%0300d' 0 | tr 0 '"')
for _ in $(seq 40); do echo "DW_DEV_NATIVE_PASSED:$long"; done
exit 1
"#;
    fs::write(&script, body).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o500)).unwrap();
    let mut req = helpers::sample_native_req(&ws.root);
    req.native_test_exe = script.to_string_lossy().into_owned();
    let kept = std::cell::RefCell::new(None);
    let keep = |failure| *kept.borrow_mut() = Some(failure);
    run_native_verifier_subprocess(&req, OperationBudget::new(), &keep).unwrap_err();
    let record = kept.into_inner().expect("failure reported");
    assert_eq!(record.markers.len(), 32);
    assert!(record.markers.iter().all(|marker| marker.len() == 200));
    assert!(serde_json::to_vec_pretty(&record).unwrap().len() < MAX_MANIFEST_BYTES);

    // A write that fails after creating the file must leave nothing for inspect to load.
    let env = ws.deploy_env(false);
    let op_dir = ws.root.join("nat_op");
    fs::create_dir(&op_dir).unwrap();
    let op_fd = fs::File::open(&op_dir).unwrap().into();
    let refused_uids = [u32::MAX - 1];
    retain_native_failure(&op_fd, &record, &refused_uids).unwrap_err();
    assert_eq!(fs::read_dir(&op_dir).unwrap().count(), 0);
    retain_native_failure(&op_fd, &record, &env.expected_uids).unwrap();
    let names: Vec<_> = fs::read_dir(&op_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, ["native-verifier-failure.json"]);
}
