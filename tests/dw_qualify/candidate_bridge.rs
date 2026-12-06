//! Bridge reconcile, custody layout, orchestration, and publication failure-integrity tests.

#[path = "candidate_bridge/context.rs"]
mod context;
#[path = "candidate_bridge/probe.rs"]
mod probe;

use super::super::super::custody::open_dir_nofollow;
use super::super::super::descriptor::{
    BINARY_MEMBERS, DESCRIPTOR_FILENAME, PURPOSE, RUN_PROFILE, SCHEMA_REVISION, sha256_hex,
};
use super::super::binding::{PreparationReceipt, QualificationManifest};
use super::super::host::CoreAccount;
use super::super::input::{DeployEnv, DeployError, DeployStatus, PreparationIntent, system_now_ms};
use super::super::process::OperationBudget;
use super::super::reconcile::ReconcileSummary;
use super::custody::{
    BRIDGE_FAILURE_LEAF, BRIDGE_RECEIPT_LEAF, BRIDGE_UNSEALED_LEAF, NEG_MANIFEST_LEAF,
    REQ_NEGATIVE_LEAF, REQ_POSITIVE_LEAF, STOP_DSN_LEAF, create_operation_layout,
    load_preparation_docs, remove_transient_context_files, write_context_files,
};
use super::evidence::{
    BridgeFailureRecord, BridgePins, BridgeReceipt, HostFileIdentity, HostSnapshot,
    MAX_BRIDGE_RECEIPT_BYTES, ProbeCaseEvidence, prod_quarantine, publish_bridge_receipt,
    serialize_bridge_receipt, sync_layout_dirs,
};
use super::protocol::BridgeCase;
use super::verify::{expected_reconcile, validate_reconcile_json};
use super::{BridgeCx, BridgeEnv, BridgeInput, BridgeOps, HostArgs, PrivArgs, orchestrate_bridge};
use rustix::fd::OwnedFd;
use rustix::process::{getegid, geteuid};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

struct BridgeFixture {
    root: PathBuf,
    env: DeployEnv,
    be: BridgeEnv,
    inp: BridgeInput,
    intent: PreparationIntent,
    prep_rec: PreparationReceipt,
    cand: QualificationManifest,
    cand_sha: String,
    core: CoreAccount,
}

impl Drop for BridgeFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn wr(root: &Path, rel: &str, bytes: &[u8], mode: u32) -> String {
    let p = root.join(rel);
    fs::write(&p, bytes).unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(mode)).unwrap();
    sha256_hex(bytes)
}

fn wrj<T: serde::Serialize>(root: &Path, rel: &str, v: &T) -> String {
    wr(root, rel, &serde_json::to_vec(v).unwrap(), 0o400)
}

fn mkd(path: &Path, mode: u32) {
    fs::create_dir_all(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

impl BridgeFixture {
    fn create(tag: &str, valid_from_ms: i64, valid_until_ms: i64) -> Self {
        let (uid, gid) = (geteuid().as_raw(), getegid().as_raw());
        let root = std::env::temp_dir().join(format!("dw_cb_{tag}_{}", Uuid::new_v4()));
        mkd(&root, 0o755);
        for sub in "report bridge pkg bin etc run proc/self/ns proc/sys/kernel/random".split(' ') {
            mkd(&root.join(sub), 0o755);
        }
        let boot_id = Uuid::new_v4().to_string();
        wr(
            &root,
            "proc/sys/kernel/random/boot_id",
            format!("{boot_id}\n").as_bytes(),
            0o644,
        );
        symlink("mnt:[4026531841]", root.join("proc/self/ns/mnt")).unwrap();
        let (cuid, cgid) = (
            if uid == 0 { 996 } else { uid },
            if gid == 0 { 996 } else { gid },
        );
        let pw = format!("duskweave-core:x:{cuid}:{cgid}::/x:/bin/false\n");
        wr(&root, "etc/core.uid", format!("{cuid}\n").as_bytes(), 0o400);
        wr(&root, "etc/passwd", pw.as_bytes(), 0o644);
        wr(
            &root,
            "etc/group",
            format!("duskweave-core:x:{cgid}:\n").as_bytes(),
            0o644,
        );
        wr(&root, "etc/deployment.json", b"{\"legacy\":true}\n", 0o444);
        let dsha = wr(
            &root,
            &format!("pkg/{DESCRIPTOR_FILENAME}"),
            b"{\"desc\":1}\n",
            0o444,
        );
        let mut inst = BTreeMap::new();
        for n in BINARY_MEMBERS {
            let h = wr(&root, &format!("bin/{n}"), n.as_bytes(), 0o555);
            inst.insert(n.to_owned(), h);
        }
        let (qref, img) = (
            Uuid::new_v4().to_string(),
            format!("sha256:{}", "e".repeat(64)),
        );
        let cand: QualificationManifest = serde_json::from_value(json!({
            "qualification_ref": qref, "run_profile": RUN_PROFILE, "purpose": PURPOSE,
            "release_sha256": inst["duskweave"], "launcher_sha256": inst["dw-boundary-launcher"],
            "capture_sha256": inst["dw-dns-capture"], "exporter_sha256": inst["dw-dns-exporter"],
            "image_digest": img, "boot_id": boot_id, "core_uid": cuid, "resolver_ipv4": "1.1.1.1",
            "valid_from_ms": valid_from_ms, "valid_until_ms": valid_until_ms,
        }))
        .unwrap();
        let csha = wrj(&root, "report/candidate-manifest.json", &cand);
        let ssha = wr(&root, "report/candidate-sql-row.json", b"{}\n", 0o400);
        wr(&root, "report/phase-journal.json", b"{}\n", 0o400);
        let s = |p: &str| root.join(p).to_string_lossy().into_owned();
        let (h40a, h40b, h64a, h64b, h64c) = (
            "1".repeat(40),
            "2".repeat(40),
            "3".repeat(64),
            "4".repeat(64),
            "5".repeat(64),
        );
        let intent: PreparationIntent = serde_json::from_value(json!({
            "schema_version": 1, "qualification_ref": qref, "purpose": PURPOSE,
            "run_profile": RUN_PROFILE, "schema_revision": SCHEMA_REVISION,
            "package_dir": s("pkg"), "descriptor_sha256": dsha,
            "build_source_commit": h40a, "build_source_tree": h40b,
            "driver_commit": h40a, "driver_tree": h40b,
            "image_ref": "duskweave:test", "image_digest": img,
            "operator_commit": h40a, "operator_tree": h40b, "operator_sha256": h64a,
            "resolver_ipv4": "1.1.1.1", "valid_from_ms": valid_from_ms, "valid_until_ms": valid_until_ms,
            "database": "dw_test_db", "role_prefix": "dw_pdc_r1", "pg_container": "pg",
            "credential_plan_path": "/u", "backup_dir": "/u", "config_root": "/u",
            "install_bin_dir": s("bin"), "active_manifest_path": s("etc/deployment.json"),
        }))
        .unwrap();
        let isha = wrj(&root, "report/preparation-intent.json", &intent);
        let prep_rec: PreparationReceipt = serde_json::from_value(json!({
            "status": "PREPARED_UNAPPLIED", "qualification_ref": qref,
            "current_qualified": false, "native_qualification": "UNVERIFIED",
            "pilot_ready": false, "applied_manifest": false, "applied_sql_row": false,
            "intent_sha256": isha, "candidate_manifest_sha256": csha,
            "candidate_sql_row_sha256": ssha, "backup_manifest_sha256": h64b,
            "environment_sha256": h64c, "image_digest": img,
            "database": "dw_test_db", "role_prefix": "dw_pdc_r1", "admin_role": "dw_pdc_r1_admin",
            "probed_roles": {}, "installed_hashes": inst, "replaced_leaves": [],
            "previous_active_manifest": {"present": true, "sha256": null, "size": null, "backup_leaf": null},
        }))
        .unwrap();
        wrj(&root, "report/preparation-receipt.json", &prep_rec);
        let mut env = DeployEnv::production();
        env.stop_at = root.clone();
        env.expected_uids = vec![uid];
        env.operator_exe_uids = vec![uid];
        env.report_root = root.join("report");
        env.install_bin_dir = root.join("bin");
        env.active_manifest_path = root.join("etc/deployment.json");
        env.core_uid_path = root.join("etc/core.uid");
        env.passwd_path = root.join("etc/passwd");
        env.group_path = root.join("etc/group");
        env.proc_root = root.join("proc");
        env.require_root_euid = false;
        let be = BridgeEnv {
            source_root: root.clone(),
            report_root: root.join("bridge"),
            lock_path: root.join("run/bridge.lock"),
            orig_op_bin: root.join("bin/dw-qualify"),
        };
        let pins = BridgePins {
            commit: "a".repeat(40),
            tree: "b".repeat(40),
            sha256: "c".repeat(64),
        };
        let inp = BridgeInput {
            prep_sha: isha,
            pins,
            operation_id: Uuid::new_v4().to_string(),
        };
        let core = CoreAccount {
            uid: cuid,
            gid: cgid,
        };
        Self {
            root,
            env,
            be,
            inp,
            intent,
            prep_rec,
            cand,
            cand_sha: csha,
            core,
        }
    }

    fn evidence_dir(&self) -> PathBuf {
        let p = self.be.report_root.join("operations");
        p.join(&self.inp.operation_id).join("evidence")
    }

    fn cx(&self, b: OperationBudget) -> BridgeCx<'_> {
        BridgeCx {
            inp: &self.inp,
            env: &self.env,
            be: &self.be,
            b,
        }
    }
}

fn mk_ev(d: &str, ns: Option<&str>, sha: String, rb: usize) -> ProbeCaseEvidence {
    ProbeCaseEvidence {
        disposition: d.into(),
        exit_code: 1,
        child_mnt_ns: ns.map(str::to_owned),
        viewed_manifest_sha256: sha,
        request_bytes: rb,
        isolated_private_ro_verified: ns.is_some(),
    }
}

struct FakeOps {
    reconcile_calls: usize,
    drift_manifest: Option<PathBuf>,
}

impl BridgeOps for FakeOps {
    fn verify(&mut self, _: BridgeCx<'_>, _: &PreparationIntent) -> Result<(), DeployError> {
        Ok(())
    }
    fn reconcile(
        &mut self,
        cx: BridgeCx<'_>,
        i: &PreparationIntent,
        r: &PreparationReceipt,
    ) -> Result<ReconcileSummary, DeployError> {
        self.reconcile_calls += 1;
        Ok(expected_reconcile(i, r, &cx.inp.prep_sha))
    }
    fn host_probe(
        &mut self,
        _: BridgeCx<'_>,
        (_, _, s, rb): HostArgs<'_>,
    ) -> Result<ProbeCaseEvidence, DeployError> {
        Ok(mk_ev(
            "negative_refused:live_host_unqualified",
            None,
            s.active_manifest.sha256.clone(),
            rb,
        ))
    }
    fn priv_probe(
        &mut self,
        _: BridgeCx<'_>,
        (_, run, sha, rb): PrivArgs<'_>,
    ) -> Result<ProbeCaseEvidence, DeployError> {
        if let Some(ref path) = self.drift_manifest {
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
            fs::write(path, b"{\"drifted\":true}\n").unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o444)).unwrap();
        }
        let disp = match run.case {
            BridgeCase::Positive => "positive_missing_database_url_file",
            BridgeCase::Negative => "negative_refused:live_host_unavailable",
        };
        Ok(mk_ev(disp, Some("mnt:[4026532632]"), sha.into(), rb))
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
    const LEAVES: [&str; 4] = [
        REQ_POSITIVE_LEAF,
        REQ_NEGATIVE_LEAF,
        STOP_DSN_LEAF,
        NEG_MANIFEST_LEAF,
    ];
    for leaf in LEAVES {
        assert!(layout.context_dir_path.join(leaf).is_file());
    }
    remove_transient_context_files(&layout).unwrap();
    for leaf in LEAVES {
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
}

fn sync_then_sleep(l: &super::custody::OperationLayout) -> Result<(), DeployError> {
    sync_layout_dirs(l)?;
    std::thread::sleep(Duration::from_millis(100));
    Ok(())
}

fn run_pub_fault(
    tag: &str,
    until_off_ms: i64,
    budget: OperationBudget,
    sync_fn: impl FnOnce(&super::custody::OperationLayout) -> Result<(), DeployError>,
    qfn: impl FnOnce(&OwnedFd, &str, &str) -> Result<(), DeployError>,
) -> (BridgeFixture, DeployError) {
    let now = system_now_ms().unwrap();
    let fx = BridgeFixture::create(tag, now - 10_000, now + until_off_ms);
    let l = create_operation_layout(&fx.be.report_root, &fx.inp.operation_id, &fx.core, &fx.env)
        .unwrap();
    let rec = expected_reconcile(&fx.intent, &fx.prep_rec, &fx.inp.prep_sha);
    let c = &fx.cand_sha;
    let probes = (
        mk_ev(
            "negative_refused:live_host_unqualified",
            None,
            c.clone(),
            1036,
        ),
        mk_ev(
            "positive_missing_database_url_file",
            Some("mnt:[4026532632]"),
            c.clone(),
            1036,
        ),
        mk_ev(
            "negative_refused:live_host_unavailable",
            Some("mnt:[4026532633]"),
            c.clone(),
            1036,
        ),
    );
    let snap = HostSnapshot {
        boot_id: Uuid::new_v4(),
        parent_mnt_ns: "mnt:[4026531841]".into(),
        active_manifest: HostFileIdentity {
            sha256: "9".repeat(64),
            meta: (1, 2, 3, 0o444, 0, 0, 1),
        },
        preparation_hashes: BTreeMap::new(),
        installed_hashes: BTreeMap::new(),
        descriptor_sha256: fx.intent.descriptor_sha256.clone(),
    };
    let r = BridgeReceipt::verified(
        (&fx.inp.operation_id, &fx.inp.prep_sha, fx.inp.pins.clone()),
        (&fx.intent, &fx.cand, fx.cand_sha.clone()),
        &fx.core,
        snap,
        (&rec, &rec),
        probes,
    );
    let err =
        publish_bridge_receipt(&l, &r, &fx.env, budget, &fx.intent, sync_fn, qfn).unwrap_err();
    (fx, err)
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
fn publication_failure_integrity_quarantines_and_reports_unresolved_honestly() {
    let ok_b = OperationBudget::new();
    let sync_err =
        |_: &super::custody::OperationLayout| Err(DeployError::unknown("dir_sync_io_error"));
    let (fx1, e1) = run_pub_fault("pub_sync", 60_000, ok_b, sync_err, prod_quarantine);
    assert_quarantined(&fx1, &e1, "dir_sync_io_error:quarantined");

    let (fx2, e2) = run_pub_fault("pub_exp", 70, ok_b, sync_then_sleep, prod_quarantine);
    assert_quarantined(&fx2, &e2, "validity_window_expired_or_future:quarantined");

    let (d70, d40, d10) = (
        Duration::from_millis(70),
        Duration::from_millis(40),
        Duration::from_millis(10),
    );
    let tight = OperationBudget::with_caps(d70, d40, d10);
    let (fx3, e3) = run_pub_fault("pub_late", 60_000, tight, sync_then_sleep, prod_quarantine);
    assert_quarantined(&fx3, &e3, "operation_deadline_exceeded:quarantined");

    let q_err = |_: &OwnedFd, _: &str, _: &str| Err(DeployError::unknown("q_fail"));
    let (fx4, e4) = run_pub_fault("pub_unres", 60_000, ok_b, sync_err, q_err);
    let exp4 = (
        DeployStatus::Unknown,
        "dir_sync_io_error:disposition_unresolved",
    );
    assert_eq!((e4.status, e4.reason.as_str()), exp4);
    assert!(fx4.evidence_dir().join(BRIDGE_RECEIPT_LEAF).is_file());
    assert!(!fx4.evidence_dir().join(BRIDGE_FAILURE_LEAF).exists());
}
