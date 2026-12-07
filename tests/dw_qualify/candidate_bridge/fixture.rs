//! Shared temporary fixture builder for candidate bridge tests.

use super::super::super::super::descriptor::{
    BINARY_MEMBERS, DESCRIPTOR_FILENAME, PURPOSE, RUN_PROFILE, SCHEMA_REVISION, sha256_hex,
};
use super::super::super::binding::{PreparationReceipt, QualificationManifest};
use super::super::super::host::CoreAccount;
use super::super::super::input::DeployError;
use super::super::super::input::{DeployEnv, PreparationIntent};
use super::super::super::process::OperationBudget;
use super::super::super::reconcile::ReconcileSummary;
use super::super::custody::{
    HostFileIdentity, HostSnapshot, OperationLayout, create_operation_layout,
};
use super::super::evidence::{BridgePins, BridgeReceipt, ProbeCaseEvidence};
use super::super::protocol::BridgeCase;
use super::super::verify::expected_reconcile;
use super::super::{BridgeCx, BridgeEnv, BridgeInput, BridgeOps, HostArgs, PrivArgs};
use rustix::process::{getegid, geteuid};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub(in super::super) struct BridgeFixture {
    pub root: PathBuf,
    pub env: DeployEnv,
    pub be: BridgeEnv,
    pub inp: BridgeInput,
    pub intent: PreparationIntent,
    pub prep_rec: PreparationReceipt,
    pub cand: QualificationManifest,
    pub cand_sha: String,
    pub core: CoreAccount,
    pub parent_ns: String,
}

impl Drop for BridgeFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

pub(in super::super) fn wr(root: &Path, rel: &str, bytes: &[u8], mode: u32) -> String {
    let p = root.join(rel);
    fs::write(&p, bytes).unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(mode)).unwrap();
    sha256_hex(bytes)
}

pub(in super::super) fn wrj<T: serde::Serialize>(root: &Path, rel: &str, v: &T) -> String {
    wr(root, rel, &serde_json::to_vec(v).unwrap(), 0o400)
}

pub(in super::super) fn mkd(path: &Path, mode: u32) {
    fs::create_dir_all(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// Create a regular backing file inside `ns_dir` named `mnt:[<ino>]` and symlink `mnt` -> `mnt:[<ino>]`.
/// This matches Linux `/proc/<pid>/ns/mnt` readlink + open + fstat inode correlation on real filesystems.
pub(in super::super) fn create_ns_link(ns_dir: &Path) -> (String, PathBuf) {
    mkd(ns_dir, 0o755);
    let tmp = ns_dir.join(format!("ns_backing_{}", Uuid::new_v4()));
    fs::write(&tmp, b"").unwrap();
    let ino = fs::metadata(&tmp).unwrap().ino();
    let ns_id = format!("mnt:[{ino}]");
    let target = ns_dir.join(&ns_id);
    fs::rename(&tmp, &target).unwrap();
    let link = ns_dir.join("mnt");
    let _ = fs::remove_file(&link);
    symlink(&ns_id, &link).unwrap();
    (ns_id, target)
}

/// Bind `proc/<pid>/ns/mnt` to an existing namespace backing file so multiple PIDs share one `(dev, ino)`.
pub(in super::super) fn link_pid_to_ns(ns_dir: &Path, ns_id: &str, backing: &Path) {
    mkd(ns_dir, 0o755);
    let target = ns_dir.join(ns_id);
    if !target.exists() {
        fs::hard_link(backing, &target).unwrap();
    }
    let link = ns_dir.join("mnt");
    let _ = fs::remove_file(&link);
    symlink(ns_id, &link).unwrap();
}

impl BridgeFixture {
    pub(in super::super) fn create(tag: &str, valid_from_ms: i64, valid_until_ms: i64) -> Self {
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
        let (parent_ns, _) = create_ns_link(&root.join("proc/self/ns"));
        wr(
            &root,
            "proc/self/mountinfo",
            b"29 1 8:1 / / rw,relatime - ext4 /dev/sda1 rw\n",
            0o644,
        );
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
            parent_ns,
        }
    }

    pub(in super::super) fn evidence_dir(&self) -> PathBuf {
        let p = self.be.report_root.join("operations");
        p.join(&self.inp.operation_id).join("evidence")
    }

    pub(in super::super) fn cx(&self, b: OperationBudget) -> BridgeCx<'_> {
        BridgeCx {
            inp: &self.inp,
            env: &self.env,
            be: &self.be,
            b,
        }
    }

    pub(in super::super) fn dummy_snap(&self) -> HostSnapshot {
        HostSnapshot {
            boot_id: Uuid::new_v4(),
            parent_mnt_ns: self.parent_ns.clone(),
            active_manifest: HostFileIdentity {
                sha256: "9".repeat(64),
                meta: (1, 2, 3, 0o444, 0, 0, 1),
            },
            preparation_hashes: BTreeMap::new(),
            installed_hashes: BTreeMap::new(),
            descriptor_sha256: self.intent.descriptor_sha256.clone(),
        }
    }
}

pub(in super::super) fn mk_ev(
    d: &str,
    ns: Option<&str>,
    sha: String,
    rb: usize,
) -> ProbeCaseEvidence {
    ProbeCaseEvidence {
        disposition: d.into(),
        exit_code: 1,
        child_mnt_ns: ns.map(str::to_owned),
        viewed_manifest_sha256: sha,
        request_bytes: rb,
        isolated_private_ro_verified: ns.is_some(),
    }
}

pub(in super::super) struct FakeOps {
    pub reconcile_calls: usize,
    pub drift_manifest: Option<PathBuf>,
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

pub(in super::super) fn setup_pub_fixture(
    tag: &str,
    now: i64,
) -> (BridgeFixture, OperationLayout, BridgeReceipt) {
    let fx = BridgeFixture::create(tag, now - 10_000, now + 60_000);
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
    let r = BridgeReceipt::verified(
        (&fx.inp.operation_id, &fx.inp.prep_sha, fx.inp.pins.clone()),
        (&fx.intent, &fx.cand, fx.cand_sha.clone()),
        &fx.core,
        fx.dummy_snap(),
        (&rec, &rec),
        probes,
    );
    (fx, l, r)
}
