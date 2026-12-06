//! Bounded bridge receipt, host snapshots, and failure-integrity durable publication.

use super::super::super::custody::{
    CustodyCtx, fsync_dirs, open_dir_nofollow, open_protected_file_in, stream_hash_file,
};
use super::super::super::descriptor::{
    BINARY_MEMBERS, DESCRIPTOR_FILENAME, ErrorStatus, MAX_DESCRIPTOR_BYTES, MAX_MEMBER_BYTES,
};
use super::super::binding::QualificationManifest;
use super::super::files::{
    create_exclusive_owned_stage, finalize_exclusive_owned_file, write_exclusive_owned_bytes_in,
};
use super::super::host::{CoreAccount, observe_boot_id};
use super::super::input::{
    DRes, DeployEnv, DeployError as E, MAX_INTENT_BYTES, MAX_MANIFEST_BYTES, PreparationIntent,
    validate_window_bounds,
};
use super::super::process::OperationBudget;
use super::super::reconcile::ReconcileSummary;
use super::custody::{
    BRIDGE_FAILURE_LEAF, BRIDGE_RECEIPT_LEAF, BRIDGE_UNSEALED_LEAF, OperationLayout,
};
use rustix::fd::{AsFd, OwnedFd};
use rustix::fs::{AtFlags, fstat, fsync, renameat, statat};
use rustix::io::Errno;
use rustix::process::{getegid, geteuid};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use uuid::Uuid;

pub(super) const MAX_BRIDGE_RECEIPT_BYTES: usize = 16_384;
pub(super) const BRIDGE_RECEIPT_SCHEMA_VERSION: u64 = 1;
pub(super) const BRIDGE_STATUS_VERIFIED: &str = "CANDIDATE_BRIDGE_VERIFIED";
pub(super) const BRIDGE_SCOPE: &str = "authenticated_launcher_preflight_only";
const PREP_FILES: [&str; 5] = [
    "preparation-intent.json",
    "preparation-receipt.json",
    "phase-journal.json",
    "candidate-manifest.json",
    "candidate-sql-row.json",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HostFileIdentity {
    pub sha256: String,
    pub meta: (u64, u64, u64, u32, u32, u32, u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HostSnapshot {
    pub boot_id: Uuid,
    pub parent_mnt_ns: String,
    pub active_manifest: HostFileIdentity,
    pub preparation_hashes: BTreeMap<String, String>,
    pub installed_hashes: BTreeMap<String, String>,
    pub descriptor_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct OriginalPins {
    pub preparation_sha256: String,
    pub descriptor_sha256: String,
    pub candidate_manifest_sha256: String,
    pub build_source_commit: String,
    pub build_source_tree: String,
    pub driver_commit: String,
    pub driver_tree: String,
    pub release_sha256: String,
    pub launcher_sha256: String,
    pub operator_commit: String,
    pub operator_tree: String,
    pub operator_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct BridgePins {
    pub commit: String,
    pub tree: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct ProbeCaseEvidence {
    pub disposition: String,
    pub exit_code: i32,
    pub child_mnt_ns: Option<String>,
    pub viewed_manifest_sha256: String,
    pub request_bytes: usize,
    pub isolated_private_ro_verified: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct DisposalEvidence {
    pub all_contexts_closed: bool,
    pub transient_context_files_removed: bool,
    pub residual_namespace_processes: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct BridgeFailureRecord {
    pub schema_version: u64,
    pub status: String,
    pub operation_id: String,
    pub qualification_ref: String,
    pub preparation_sha256: String,
    pub reason: String,
    pub unsealed_artifact: Option<String>,
    pub canonical_quarantined: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct BridgeReceipt {
    pub schema_version: u64,
    pub status: String,
    pub scope: String,
    pub operation_id: String,
    pub qualification_ref: String,
    pub authenticated_launcher_preflight: String,
    pub current_qualified: bool,
    pub native_qualification: String,
    pub pilot_ready: bool,
    pub applied_manifest: bool,
    pub applied_sql_row: bool,
    pub transient_private_namespace_manifest_view: bool,
    pub worker_launched: bool,
    pub original_pins: OriginalPins,
    pub bridge_pins: BridgePins,
    pub boot_id: String,
    pub core_uid: u32,
    pub core_gid: u32,
    pub valid_from_ms: i64,
    pub valid_until_ms: i64,
    pub parent_mnt_ns: String,
    pub host_active_manifest_sha256: String,
    pub host_state_unchanged: bool,
    pub pre_reconcile_status: String,
    pub post_reconcile_status: String,
    pub post_reconcile_preparation_sha256: String,
    pub post_reconcile_candidate_manifest_sha256: String,
    pub original_host_view_probe: ProbeCaseEvidence,
    pub positive_candidate_view_probe: ProbeCaseEvidence,
    pub negative_manifest_copy_probe: ProbeCaseEvidence,
    pub disposal: DisposalEvidence,
}

impl BridgeReceipt {
    pub(super) fn verified(
        req: (&str, &str, BridgePins),
        prep: (&PreparationIntent, &QualificationManifest, String),
        core: &CoreAccount,
        s: HostSnapshot,
        recs: (&ReconcileSummary, &ReconcileSummary),
        probes: (ProbeCaseEvidence, ProbeCaseEvidence, ProbeCaseEvidence),
    ) -> Self {
        let (i, c, csha) = prep;
        Self {
            schema_version: BRIDGE_RECEIPT_SCHEMA_VERSION,
            status: BRIDGE_STATUS_VERIFIED.into(),
            scope: BRIDGE_SCOPE.into(),
            operation_id: req.0.into(),
            qualification_ref: i.qualification_ref.clone(),
            authenticated_launcher_preflight: "PASS".into(),
            current_qualified: false,
            native_qualification: "UNVERIFIED".into(),
            pilot_ready: false,
            applied_manifest: false,
            applied_sql_row: false,
            transient_private_namespace_manifest_view: true,
            worker_launched: false,
            original_pins: OriginalPins {
                preparation_sha256: req.1.into(),
                descriptor_sha256: i.descriptor_sha256.clone(),
                candidate_manifest_sha256: csha,
                build_source_commit: i.build_source_commit.clone(),
                build_source_tree: i.build_source_tree.clone(),
                driver_commit: i.driver_commit.clone(),
                driver_tree: i.driver_tree.clone(),
                release_sha256: c.release_sha256.clone(),
                launcher_sha256: c.launcher_sha256.clone(),
                operator_commit: i.operator_commit.clone(),
                operator_tree: i.operator_tree.clone(),
                operator_sha256: i.operator_sha256.clone(),
            },
            bridge_pins: req.2,
            boot_id: s.boot_id.to_string(),
            core_uid: core.uid,
            core_gid: core.gid,
            valid_from_ms: i.valid_from_ms,
            valid_until_ms: i.valid_until_ms,
            parent_mnt_ns: s.parent_mnt_ns,
            host_active_manifest_sha256: s.active_manifest.sha256,
            host_state_unchanged: true,
            pre_reconcile_status: recs.0.status.clone(),
            post_reconcile_status: recs.1.status.clone(),
            post_reconcile_preparation_sha256: recs.1.preparation_sha256.clone(),
            post_reconcile_candidate_manifest_sha256: recs.1.candidate_manifest_sha256.clone(),
            original_host_view_probe: probes.0,
            positive_candidate_view_probe: probes.1,
            negative_manifest_copy_probe: probes.2,
            disposal: DisposalEvidence {
                all_contexts_closed: true,
                transient_context_files_removed: true,
                residual_namespace_processes: 0,
            },
        }
    }
}

pub(super) fn observe_active_manifest_identity(env: &DeployEnv) -> DRes<HostFileIdentity> {
    let path = &env.active_manifest_path;
    let (Some(parent), Some(leaf)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
    else {
        return Err(E::refused("active_manifest_path_invalid"));
    };
    let dir = open_dir_nofollow(parent, &env.expected_uids, &env.stop_at)?;
    let ctx = CustodyCtx::new(&env.expected_uids, ErrorStatus::Refused);
    let lim = MAX_MANIFEST_BYTES as u64;
    let mut pf = open_protected_file_in(&dir, leaf, ctx, Some(&[0o400, 0o444]), lim)?;
    let st = fstat(&pf.file).map_err(|_| E::refused("active_manifest_stat_failed"))?;
    let sha256 = stream_hash_file(&mut pf, leaf, ctx, false)?;
    let (m, n) = (st.st_mode & 0o7777, u64::from(st.st_nlink));
    Ok(HostFileIdentity {
        sha256,
        meta: (st.st_dev, st.st_ino, pf.len, m, st.st_uid, st.st_gid, n),
    })
}

fn hash_many(
    d: &OwnedFd,
    ns: &[&str],
    u: &[u32],
    m: &'static [u32],
    max: u64,
) -> DRes<BTreeMap<String, String>> {
    let ctx = CustodyCtx::new(u, ErrorStatus::Refused);
    let mut out = BTreeMap::new();
    for n in ns {
        let mut pf = open_protected_file_in(d, n, ctx, Some(m), max)?;
        out.insert((*n).to_owned(), stream_hash_file(&mut pf, n, ctx, false)?);
    }
    Ok(out)
}

pub(super) fn capture_host_snapshot(
    env: &DeployEnv,
    rdir: &OwnedFd,
    i: &PreparationIntent,
    pns: &str,
) -> DRes<HostSnapshot> {
    let (u, s) = (&env.expected_uids, &env.stop_at);
    let bdir = open_dir_nofollow(&env.install_bin_dir, u, s)?;
    let pdir = open_dir_nofollow(Path::new(&i.package_dir), u, s)?;
    let dlim = MAX_DESCRIPTOR_BYTES as u64;
    let mut dm = hash_many(&pdir, &[DESCRIPTOR_FILENAME], u, &[0o400, 0o444], dlim)?;
    let descriptor_sha256 = dm
        .remove(DESCRIPTOR_FILENAME)
        .ok_or_else(|| E::refused("descriptor_missing"))?;
    let bmodes: &[u32] = &[0o555, 0o500, 0o755, 0o700];
    Ok(HostSnapshot {
        boot_id: observe_boot_id(env)?,
        parent_mnt_ns: pns.to_owned(),
        active_manifest: observe_active_manifest_identity(env)?,
        preparation_hashes: hash_many(rdir, &PREP_FILES, u, &[0o400], MAX_INTENT_BYTES as u64)?,
        installed_hashes: hash_many(&bdir, &BINARY_MEMBERS, u, bmodes, MAX_MEMBER_BYTES)?,
        descriptor_sha256,
    })
}

pub(super) fn serialize_bridge_receipt(r: &BridgeReceipt) -> DRes<Vec<u8>> {
    let ok = [
        r.schema_version == BRIDGE_RECEIPT_SCHEMA_VERSION,
        r.status == BRIDGE_STATUS_VERIFIED,
        r.scope == BRIDGE_SCOPE,
        r.authenticated_launcher_preflight == "PASS",
        !r.current_qualified,
        r.native_qualification == "UNVERIFIED",
        !r.pilot_ready,
        !r.applied_manifest,
        !r.applied_sql_row,
        r.transient_private_namespace_manifest_view,
        !r.worker_launched,
        r.host_state_unchanged,
        r.pre_reconcile_status == "CONSISTENT_UNAPPLIED",
        r.post_reconcile_status == "CONSISTENT_UNAPPLIED",
        r.disposal.all_contexts_closed,
        r.disposal.residual_namespace_processes == 0,
    ]
    .into_iter()
    .all(|v| v);
    if !ok {
        return Err(E::incomplete("bridge_receipt_invariant_violated"));
    }
    let mut raw = serde_json::to_vec_pretty(r)
        .map_err(|_| E::incomplete("bridge_receipt_serialize_failed"))?;
    raw.push(b'\n');
    if raw.len() > MAX_BRIDGE_RECEIPT_BYTES || std::str::from_utf8(&raw).is_err() {
        return Err(E::incomplete("bridge_receipt_exceeds_limit"));
    }
    Ok(raw)
}

pub(super) fn sync_layout_dirs(l: &OperationLayout) -> DRes<()> {
    fsync_dirs(&[&l.evidence_dir, &l.op_dir, &l.operations_dir])
        .map_err(|e| E::unknown(format!("bridge_receipt_dir_sync_unresolved:{}", e.reason)))
}

fn leaf_id(dir: &OwnedFd, leaf: &str) -> Result<(u64, u64), Errno> {
    let st = statat(dir, leaf.as_bytes(), AtFlags::SYMLINK_NOFOLLOW)?;
    Ok((st.st_dev, st.st_ino))
}

pub(super) fn prod_quarantine(dir: &OwnedFd, from: &str, to: &str) -> DRes<()> {
    renameat(dir, from.as_bytes(), dir, to.as_bytes())
        .and_then(|()| fsync(dir))
        .map_err(|_| E::unknown("bridge_receipt_quarantine_failed"))
}

fn try_quarantine_and_record(
    d: &OwnedFd,
    r: &BridgeReceipt,
    id: (u64, u64),
    u: &[u32],
    cause: &str,
    qfn: impl FnOnce(&OwnedFd, &str, &str) -> DRes<()>,
) -> DRes<()> {
    let pre_ok = leaf_id(d, BRIDGE_RECEIPT_LEAF) == Ok(id)
        && matches!(leaf_id(d, BRIDGE_UNSEALED_LEAF), Err(Errno::NOENT));
    if !pre_ok {
        return Err(E::unknown("bridge_quarantine_precondition_failed"));
    }
    qfn(d, BRIDGE_RECEIPT_LEAF, BRIDGE_UNSEALED_LEAF)?;
    let post_ok = matches!(leaf_id(d, BRIDGE_RECEIPT_LEAF), Err(Errno::NOENT))
        && leaf_id(d, BRIDGE_UNSEALED_LEAF) == Ok(id);
    if !post_ok {
        return Err(E::unknown("bridge_quarantine_verify_failed"));
    }
    let rec = BridgeFailureRecord {
        schema_version: BRIDGE_RECEIPT_SCHEMA_VERSION,
        status: "UNKNOWN".into(),
        operation_id: r.operation_id.clone(),
        qualification_ref: r.qualification_ref.clone(),
        preparation_sha256: r.original_pins.preparation_sha256.clone(),
        reason: cause.into(),
        unsealed_artifact: Some(BRIDGE_UNSEALED_LEAF.into()),
        canonical_quarantined: true,
    };
    let mut raw = serde_json::to_vec_pretty(&rec)
        .map_err(|_| E::unknown("bridge_failure_serialize_failed"))?;
    raw.push(b'\n');
    if raw.len() > MAX_BRIDGE_RECEIPT_BYTES {
        return Err(E::unknown("bridge_failure_exceeds_limit"));
    }
    let own = (geteuid().as_raw(), getegid().as_raw());
    write_exclusive_owned_bytes_in(d, BRIDGE_FAILURE_LEAF, &raw, 0o400, own, u)?;
    fsync(d).map_err(|_| E::unknown("bridge_failure_fsync_failed"))
}

pub(super) fn publish_bridge_receipt(
    l: &OperationLayout,
    r: &BridgeReceipt,
    env: &DeployEnv,
    b: OperationBudget,
    i: &PreparationIntent,
    sync_fn: impl FnOnce(&OperationLayout) -> DRes<()>,
    qfn: impl FnOnce(&OwnedFd, &str, &str) -> DRes<()>,
) -> DRes<String> {
    b.check_remaining()?;
    validate_window_bounds(i.valid_from_ms, i.valid_until_ms, env.now_ms()?)?;
    let raw = serialize_bridge_receipt(r)?;
    let f = create_exclusive_owned_stage(&l.evidence_dir, BRIDGE_RECEIPT_LEAF)?;
    let st = fstat(f.as_fd()).map_err(|_| E::unknown("bridge_receipt_stage_stat_failed"))?;
    let (id, own, u) = (
        (st.st_dev, st.st_ino),
        (geteuid().as_raw(), getegid().as_raw()),
        &env.expected_uids,
    );
    let post = (|| -> DRes<String> {
        let d = &l.evidence_dir;
        let sha = finalize_exclusive_owned_file(d, BRIDGE_RECEIPT_LEAF, f, &raw, 0o400, own, u)?;
        sync_fn(l)?;
        validate_window_bounds(i.valid_from_ms, i.valid_until_ms, env.now_ms()?)?;
        b.check_remaining()?;
        Ok(sha)
    })();
    match post {
        Ok(sha) => Ok(sha),
        Err(e) => match try_quarantine_and_record(&l.evidence_dir, r, id, u, &e.reason, qfn) {
            Ok(()) => Err(E::unknown(format!("{}:quarantined", e.reason))),
            Err(_) => Err(E::unknown(format!("{}:disposition_unresolved", e.reason))),
        },
    }
}
