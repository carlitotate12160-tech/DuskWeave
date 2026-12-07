//! Bridge reconcile, custody layout, production adapters, and publication failure-integrity tests.

#[path = "candidate_bridge/context.rs"]
mod context;
#[path = "candidate_bridge/fixture.rs"]
pub(super) mod fixture;
#[path = "candidate_bridge/probe.rs"]
mod probe;

use super::super::super::custody::open_dir_nofollow;
use super::super::super::descriptor::sha256_hex;
use super::super::input::{DeployError, DeployStatus, system_now_ms};
use super::super::process::OperationBudget;
use super::super::process_io::SubprocessOut;
use super::super::test_hooks;
use super::custody::{
    BRIDGE_FAILURE_LEAF, BRIDGE_RECEIPT_LEAF, BRIDGE_UNSEALED_LEAF, NEG_MANIFEST_LEAF,
    REQ_NEGATIVE_LEAF, REQ_POSITIVE_LEAF, STOP_DSN_LEAF, create_operation_layout,
    load_preparation_docs, remove_transient_context_files, write_context_files,
};
use super::evidence::{
    BridgeFailureRecord, MAX_BRIDGE_RECEIPT_BYTES, prod_quarantine, publish_bridge_receipt,
    serialize_bridge_receipt, sync_layout_dirs,
};
use super::probe::finish_host_probe;
use super::protocol::BridgeCase;
use super::verify::{expected_reconcile, validate_reconcile_json};
use super::{
    BridgeEnv, BridgeOps, ProdBridgeOps, orchestrate_bridge, run_cli, wait_quiescence_with,
};
use fixture::{BridgeFixture, FakeOps, setup_pub_fixture};
use rustix::fd::OwnedFd;
use rustix::process::{getegid, geteuid};
use serde_json::json;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::process::ExitCode;
use std::time::{Duration, Instant};

struct ClockGuard;

impl Drop for ClockGuard {
    fn drop(&mut self) {
        test_hooks::set_clocks(None, None);
    }
}

#[test]
fn reconcile_json_and_custody_layout_traversability_work_correctly() {
    let now = system_now_ms().unwrap();
    let fx = BridgeFixture::create("custody", now - 10_000, now + 60_000);
    let exp = expected_reconcile(&fx.intent, &fx.prep_rec, &fx.inp.prep_sha);
    let raw = serde_json::to_vec(&exp).unwrap();
    let ok = validate_reconcile_json(&raw, &fx.intent, &fx.prep_rec, &fx.inp.prep_sha).unwrap();
    assert_eq!(ok.status, "CONSISTENT_UNAPPLIED");
    let mut bad: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    bad["applied_manifest"] = json!(true);
    let bad_raw = serde_json::to_vec(&bad).unwrap();
    let bad_err =
        validate_reconcile_json(&bad_raw, &fx.intent, &fx.prep_rec, &fx.inp.prep_sha).unwrap_err();
    assert_eq!(bad_err.reason, "original_reconcile_state_mismatch");

    let rdir =
        open_dir_nofollow(&fx.env.report_root, &fx.env.expected_uids, &fx.env.stop_at).unwrap();
    assert!(load_preparation_docs(&rdir, &fx.inp.prep_sha, &fx.env).is_ok());
    assert_eq!(
        load_preparation_docs(&rdir, &"0".repeat(64), &fx.env)
            .unwrap_err()
            .reason,
        "preparation_sha256_mismatch"
    );

    let (br, op) = (&fx.be.report_root, &fx.inp.operation_id);
    let layout = create_operation_layout(br, op, &fx.core, &fx.env).unwrap();
    assert!(create_operation_layout(br, op, &fx.core, &fx.env).is_err());
    write_context_files(&layout, &fx.core, &fx.env, (b"{}", b"{}", b"{}")).unwrap();
    let (euid, egid) = (geteuid().as_raw(), getegid().as_raw());
    for req_leaf in [REQ_POSITIVE_LEAF, REQ_NEGATIVE_LEAF] {
        let md = fs::metadata(layout.context_dir_path.join(req_leaf)).unwrap();
        assert_eq!(
            (md.uid(), md.gid(), md.mode() & 0o7777, md.nlink()),
            (euid, fx.core.gid, 0o440, 1)
        );
    }
    let stop_md = fs::metadata(layout.context_dir_path.join(STOP_DSN_LEAF)).unwrap();
    assert_eq!(
        (stop_md.uid(), stop_md.gid(), stop_md.mode() & 0o7777),
        (fx.core.uid, fx.core.gid, 0o400)
    );
    let neg_md = fs::metadata(layout.context_dir_path.join(NEG_MANIFEST_LEAF)).unwrap();
    assert_eq!(
        (neg_md.uid(), neg_md.gid(), neg_md.mode() & 0o7777),
        (euid, egid, 0o400)
    );
    remove_transient_context_files(&layout).unwrap();
    for leaf in [
        REQ_POSITIVE_LEAF,
        REQ_NEGATIVE_LEAF,
        STOP_DSN_LEAF,
        NEG_MANIFEST_LEAF,
    ] {
        assert!(!layout.context_dir_path.join(leaf).exists());
    }
}

#[test]
fn orchestrate_bridge_happy_path_and_host_drift_or_expiry_refusal() {
    let now = system_now_ms().unwrap();
    let fx = BridgeFixture::create("orch_ok", now - 10_000, now + 60_000);
    let mut ops = FakeOps {
        reconcile_calls: 0,
        drift_manifest: None,
    };
    let r = orchestrate_bridge(fx.cx(OperationBudget::new()), &mut ops).expect("happy bridge");
    assert_eq!(ops.reconcile_calls, 2);
    assert_eq!(
        (
            r.status.as_str(),
            r.scope.as_str(),
            r.authenticated_launcher_preflight.as_str()
        ),
        (
            "CANDIDATE_BRIDGE_VERIFIED",
            "authenticated_launcher_preflight_only",
            "PASS"
        )
    );
    assert_eq!(
        [
            r.current_qualified,
            r.pilot_ready,
            r.applied_manifest,
            r.applied_sql_row,
            r.worker_launched,
            r.transient_private_namespace_manifest_view,
        ],
        [false, false, false, false, false, true]
    );
    let rcpt_raw = fs::read(fx.evidence_dir().join(BRIDGE_RECEIPT_LEAF)).unwrap();
    assert!(rcpt_raw.len() <= MAX_BRIDGE_RECEIPT_BYTES);
    let mut bad = r;
    bad.current_qualified = true;
    assert_eq!(
        serialize_bridge_receipt(&bad).unwrap_err().reason,
        "bridge_receipt_invariant_violated"
    );

    let fx2 = BridgeFixture::create("orch_drift", now - 10_000, now + 60_000);
    let drift = Some(fx2.env.active_manifest_path.clone());
    let mut ops2 = FakeOps {
        reconcile_calls: 0,
        drift_manifest: drift,
    };
    let e2 = orchestrate_bridge(fx2.cx(OperationBudget::new()), &mut ops2).unwrap_err();
    assert_eq!(
        (e2.status, e2.reason.as_str()),
        (DeployStatus::Unknown, "host_state_drift_detected")
    );

    let fx3 = BridgeFixture::create("orch_exp", now - 60_000, now - 1_000);
    let mut ops3 = FakeOps {
        reconcile_calls: 0,
        drift_manifest: None,
    };
    let e3 = orchestrate_bridge(fx3.cx(OperationBudget::new()), &mut ops3).unwrap_err();
    assert_eq!(e3.status, DeployStatus::Blocked);

    let fx4 = BridgeFixture::create("orch_bind", now - 10_000, now + 60_000);
    let desc_p = fx4.root.join("pkg/release-descriptor.json");
    fs::set_permissions(&desc_p, fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(&desc_p, b"{\"desc\":2}\n").unwrap();
    fs::set_permissions(&desc_p, fs::Permissions::from_mode(0o444)).unwrap();
    let mut ops4 = FakeOps {
        reconcile_calls: 0,
        drift_manifest: None,
    };
    let e4 = orchestrate_bridge(fx4.cx(OperationBudget::new()), &mut ops4).unwrap_err();
    assert_eq!(e4.reason, "bridge_initial_host_binding_mismatch");
}

#[test]
fn prod_bridge_ops_quiescence_and_cli_adapters_exercise_production_paths() {
    let prod_be = BridgeEnv::production();
    assert!(
        prod_be
            .source_root
            .ends_with("public-https-candidate-bridge-r1")
    );
    assert!(
        prod_be
            .lock_path
            .ends_with("public-https-candidate-bridge.lock")
    );

    let mut attempts = 0usize;
    wait_quiescence_with(OperationBudget::new(), || {
        attempts += 1;
        if attempts == 1 {
            Err(DeployError::refused("active_runtime_processes_present"))
        } else {
            Ok(())
        }
    })
    .unwrap();
    assert_eq!(attempts, 2);

    let err_other = wait_quiescence_with(OperationBudget::new(), || {
        Err(DeployError::unknown("proc_dir_read_failed"))
    })
    .unwrap_err();
    assert_eq!(err_other.reason, "proc_dir_read_failed");

    let tight = OperationBudget::with_caps(
        Duration::from_millis(60),
        Duration::from_millis(40),
        Duration::from_millis(10),
    );
    let err_to = wait_quiescence_with(tight, || {
        Err(DeployError::refused("active_runtime_processes_present"))
    })
    .unwrap_err();
    assert_eq!(err_to.reason, "host_probe_disposal_unresolved");

    let now = system_now_ms().unwrap();
    let mut fx = BridgeFixture::create("prod_ops", now - 10_000, now + 60_000);
    let snap = fx.dummy_snap();
    let neg_out = SubprocessOut {
        code: Some(1),
        stdout: b"error=live_host_unqualified\n".to_vec(),
        stderr_bytes: 0,
    };
    let ev = finish_host_probe(neg_out, &snap, 1036).unwrap();
    assert_eq!(ev.disposition, "negative_refused:live_host_unqualified");
    assert!(!ev.isolated_private_ro_verified);

    let exp = expected_reconcile(&fx.intent, &fx.prep_rec, &fx.inp.prep_sha);
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' '{}'\n",
        serde_json::to_string(&exp).unwrap()
    );
    fs::write(&fx.be.orig_op_bin, script.as_bytes()).unwrap();
    fs::set_permissions(&fx.be.orig_op_bin, fs::Permissions::from_mode(0o755)).unwrap();
    fx.intent.operator_sha256 = sha256_hex(script.as_bytes());
    let mut prod = ProdBridgeOps;
    let got_rec = prod
        .reconcile(fx.cx(OperationBudget::new()), &fx.intent, &fx.prep_rec)
        .unwrap();
    assert_eq!(
        serde_json::to_value(&got_rec).unwrap(),
        serde_json::to_value(&exp).unwrap()
    );
    assert!(
        prod.verify(fx.cx(OperationBudget::new()), &fx.intent)
            .is_err()
    );

    let layout =
        create_operation_layout(&fx.be.report_root, &fx.inp.operation_id, &fx.core, &fx.env)
            .unwrap();
    write_context_files(&layout, &fx.core, &fx.env, (b"{}", b"{}", b"{}")).unwrap();
    fx.env.proc_root = fx.root.join("missing_proc");
    let hp_err = prod
        .host_probe(fx.cx(OperationBudget::new()), (&fx.core, &layout, &snap, 2))
        .unwrap_err();
    assert_eq!(hp_err.reason, "proc_dir_read_failed");

    let run_f = super::protocol::ControlFrame::new(
        &fx.inp.operation_id,
        BridgeCase::Positive,
        super::protocol::ControlPayload::Run {
            prep_sha: fx.inp.prep_sha.clone(),
            bridge_pins: fx.inp.pins.clone(),
            parent_ns: fx.parent_ns.clone(),
        },
    );
    let exp_b = OperationBudget::with_caps(
        Duration::from_millis(1),
        Duration::from_millis(1),
        Duration::from_millis(5),
    );
    assert_eq!(
        prod.priv_probe(fx.cx(exp_b), (&snap, &run_f, &fx.cand_sha, 2))
            .unwrap_err()
            .reason,
        "operation_deadline_exceeded"
    );
    assert_eq!(run_cli(&[]), ExitCode::from(2));
    assert_eq!(run_cli(&["__context", "--extra"]), ExitCode::from(2));
}

fn assert_quarantined(fx: &BridgeFixture, err: &DeployError, expected_reason: &str) {
    assert_eq!(
        (err.status, err.reason.as_str()),
        (DeployStatus::Unknown, expected_reason)
    );
    let ev = fx.evidence_dir();
    assert!(!ev.join(BRIDGE_RECEIPT_LEAF).exists());
    assert!(ev.join(BRIDGE_UNSEALED_LEAF).is_file());
    let f: BridgeFailureRecord =
        serde_json::from_slice(&fs::read(ev.join(BRIDGE_FAILURE_LEAF)).unwrap()).unwrap();
    assert_eq!(
        (f.status.as_str(), f.canonical_quarantined),
        ("UNKNOWN", true)
    );
}

#[test]
fn publication_failure_integrity_quarantines_after_canonical_stage_and_reports_unresolved() {
    let base_now = 1_796_562_400_000_i64;
    let _cg = ClockGuard;
    test_hooks::set_clocks(Some(base_now), None);

    let (fx1, l1, r1) = setup_pub_fixture("pub_sync", base_now);
    let mut hit1 = false;
    let e1 = publish_bridge_receipt(
        &l1,
        &r1,
        &fx1.env,
        OperationBudget::new(),
        &fx1.intent,
        |_| {
            assert!(fx1.evidence_dir().join(BRIDGE_RECEIPT_LEAF).is_file());
            hit1 = true;
            Err(DeployError::unknown("dir_sync_io_error"))
        },
        prod_quarantine,
    )
    .unwrap_err();
    assert!(hit1);
    assert_quarantined(&fx1, &e1, "dir_sync_io_error:quarantined");

    let (fx2, l2, r2) = setup_pub_fixture("pub_exp", base_now);
    let mut hit2 = false;
    let e2 = publish_bridge_receipt(
        &l2,
        &r2,
        &fx2.env,
        OperationBudget::new(),
        &fx2.intent,
        |l| {
            assert!(fx2.evidence_dir().join(BRIDGE_RECEIPT_LEAF).is_file());
            hit2 = true;
            sync_layout_dirs(l)?;
            test_hooks::set_clocks(Some(fx2.intent.valid_until_ms + 1), None);
            Ok(())
        },
        prod_quarantine,
    )
    .unwrap_err();
    assert!(hit2);
    assert_quarantined(&fx2, &e2, "validity_window_expired_or_future:quarantined");
    test_hooks::set_clocks(Some(base_now), None);

    let (fx3, l3, r3) = setup_pub_fixture("pub_late", base_now);
    let tight = OperationBudget::with_caps(
        Duration::from_millis(60),
        Duration::from_millis(40),
        Duration::from_millis(10),
    );
    let mut hit3 = false;
    let e3 = publish_bridge_receipt(
        &l3,
        &r3,
        &fx3.env,
        tight,
        &fx3.intent,
        |l| {
            assert!(fx3.evidence_dir().join(BRIDGE_RECEIPT_LEAF).is_file());
            hit3 = true;
            sync_layout_dirs(l)?;
            let guard = Instant::now() + Duration::from_millis(500);
            while tight.check_remaining().is_ok() && Instant::now() < guard {
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(tight.check_remaining().is_err());
            Ok(())
        },
        prod_quarantine,
    )
    .unwrap_err();
    assert!(hit3);
    assert_quarantined(&fx3, &e3, "operation_deadline_exceeded:quarantined");

    let (fx4, l4, r4) = setup_pub_fixture("pub_unres", base_now);
    let q_err = |_: &OwnedFd, _: &str, _: &str| Err(DeployError::unknown("q_fail"));
    let e4 = publish_bridge_receipt(
        &l4,
        &r4,
        &fx4.env,
        OperationBudget::new(),
        &fx4.intent,
        |_| Err(DeployError::unknown("dir_sync_io_error")),
        q_err,
    )
    .unwrap_err();
    assert_eq!(
        (e4.status, e4.reason.as_str()),
        (
            DeployStatus::Unknown,
            "dir_sync_io_error:disposition_unresolved"
        )
    );
    assert!(fx4.evidence_dir().join(BRIDGE_RECEIPT_LEAF).is_file());
    assert!(!fx4.evidence_dir().join(BRIDGE_FAILURE_LEAF).exists());
}
