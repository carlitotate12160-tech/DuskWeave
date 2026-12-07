//! Native witness validation, operation-local journal/receipt, and manifest observation.

use super::super::super::custody::{
    CustodyCtx, create_exclusive_dir_in, fsync_dirs, open_dir_nofollow, open_protected_file_in,
    read_protected_file_bytes, stream_hash_file,
};
use super::super::super::descriptor::{ErrorStatus, sha256_hex};
use super::super::binding::QualificationManifest;
use super::super::files::{PhaseJournal, publish_phase_journal, write_root_json_exclusive};
use super::super::input::{DRes, DeployEnv, DeployError, DeployStatus, MAX_MANIFEST_BYTES};
pub(in super::super) use super::candidate::{
    DevDeployReceipt, DevFailureRecord, DevInspectReport, ManifestObservation,
};
use super::input::NativeVerifierRequest;
pub(in super::super) use super::input::{NativeCompletionWitness, NativeScenarioOutcome};
use rustix::fd::OwnedFd;
use rustix::fs::{AtFlags, statat};
use rustix::io::Errno;
use std::collections::{BTreeMap, BTreeSet};

mod inspection;
pub(super) use inspection::inspect_operation;

const NATIVE_WITNESS_VERSION: &str = "m1_dev_native_witness_v1";
pub(super) const MANDATORY_NATIVE_SCENARIOS: [&str; 10] = [
    "positive_connect_under_lease",
    "negative_before_grant",
    "negative_wrong_ip",
    "negative_wrong_port",
    "negative_revoke_including_established",
    "negative_expiry_including_established",
    "negative_stop_under_1000ms",
    "negative_control_loss",
    "worker_confinement_verified",
    "cleanup_disposal_confirmed",
];

pub(super) const PUBLISHED_MANIFEST_MODE: u32 = 0o444;

pub(super) fn open_manifest_dir(
    env: &DeployEnv,
    err_status: DeployStatus,
) -> DRes<(OwnedFd, &str)> {
    let raw_str = env
        .active_manifest_path
        .to_str()
        .ok_or_else(|| DeployError::at(err_status, "active_manifest_invalid_leaf"))?;
    let (parent, leaf) = super::input::split_parent_and_leaf(raw_str, "active_manifest")
        .map_err(|e| DeployError::at(err_status, e.reason))?;
    let dir = open_dir_nofollow(parent, &env.expected_uids, &env.stop_at)
        .map_err(|e| DeployError::at(err_status, e.reason))?;
    Ok((dir, leaf))
}

pub(super) fn verify_active_manifest_digest(
    env: &DeployEnv,
    expected_sha: &str,
    expected_len: u64,
    err_status: DeployStatus,
) -> DRes<()> {
    let (dir, leaf) = open_manifest_dir(env, err_status)?;
    let ctx = CustodyCtx::new(&env.expected_uids, ErrorStatus::Incomplete);
    let mut pf = open_protected_file_in(
        &dir,
        leaf,
        ctx,
        Some(&[PUBLISHED_MANIFEST_MODE]),
        expected_len,
    )
    .map_err(|e| DeployError::at(err_status, e.reason))?;
    let sha = stream_hash_file(&mut pf, leaf, ctx, false)
        .map_err(|e| DeployError::at(err_status, e.reason))?;
    if pf.len != expected_len || sha != expected_sha {
        return Err(DeployError::at(
            err_status,
            "active_manifest_postcheck_mismatch",
        ));
    }
    Ok(())
}

fn validate_witness_fields(
    w: &NativeCompletionWitness,
    expected: &NativeVerifierRequest,
) -> DRes<()> {
    let pairs = [
        (w.operation_id.as_str(), expected.operation_id.as_str()),
        (w.nonce.as_str(), expected.nonce.as_str()),
        (w.source_commit.as_str(), expected.source_commit.as_str()),
        (w.source_tree.as_str(), expected.source_tree.as_str()),
        (
            w.native_test_exe.as_str(),
            expected.native_test_exe.as_str(),
        ),
        (
            w.native_test_sha256.as_str(),
            expected.native_test_sha256.as_str(),
        ),
        (w.image_digest.as_str(), expected.image_digest.as_str()),
        (
            w.launcher_sha256.as_str(),
            expected.launcher_sha256.as_str(),
        ),
        (w.capture_sha256.as_str(), expected.capture_sha256.as_str()),
        (
            w.exporter_sha256.as_str(),
            expected.exporter_sha256.as_str(),
        ),
    ];
    let flags = [
        w.disposal_confirmed,
        w.confinement_verified,
        w.stop_within_1000ms,
    ];
    let ok = w.version == NATIVE_WITNESS_VERSION
        && w.boot_id == expected.boot_id
        && flags.into_iter().all(|b| b)
        && pairs.into_iter().all(|(a, b)| a == b);
    if !ok {
        return Err(DeployError::refused(
            "native_witness_identity_or_state_mismatch",
        ));
    }
    Ok(())
}

fn validate_witness_scenarios(scenarios: &BTreeMap<String, NativeScenarioOutcome>) -> DRes<()> {
    let expected_keys: BTreeSet<&str> = MANDATORY_NATIVE_SCENARIOS.into_iter().collect();
    let actual_keys: BTreeSet<&str> = scenarios.keys().map(String::as_str).collect();
    if actual_keys != expected_keys {
        return Err(DeployError::refused("native_witness_scenarios_incomplete"));
    }
    if scenarios.values().any(|s| !s.passed) {
        return Err(DeployError::refused("native_witness_scenario_failed"));
    }
    Ok(())
}

pub(super) fn validate_witness_bytes(raw: &[u8], expected: &NativeVerifierRequest) -> DRes<String> {
    let text =
        std::str::from_utf8(raw).map_err(|_| DeployError::refused("native_witness_non_utf8"))?;
    let w: NativeCompletionWitness =
        serde_json::from_str(text).map_err(|_| DeployError::refused("native_witness_malformed"))?;
    validate_witness_fields(&w, expected)?;
    validate_witness_scenarios(&w.scenarios)?;
    Ok(sha256_hex(raw))
}

fn read_active_manifest_bytes(env: &DeployEnv) -> DRes<Option<Vec<u8>>> {
    let (dir, leaf) = open_manifest_dir(env, DeployStatus::Unknown)?;
    match statat(&dir, leaf.as_bytes(), AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => return Ok(None),
        Err(_) => return Err(DeployError::unknown("active_manifest_stat_failed")),
        Ok(_) => {}
    }
    let ctx = CustodyCtx::new(&env.expected_uids, ErrorStatus::Refused);
    read_protected_file_bytes(&dir, leaf, ctx, Some(&[0o400, 0o444]), MAX_MANIFEST_BYTES)
        .map(Some)
        .map_err(|e| DeployError::unknown(e.reason))
}

fn inspect_active_manifest_readonly(env: &DeployEnv) -> DRes<ManifestObservation> {
    let Some(raw) = read_active_manifest_bytes(env)? else {
        return Ok(ManifestObservation {
            present: false,
            sha256: None,
            parsed: None,
        });
    };
    let parsed = std::str::from_utf8(&raw)
        .ok()
        .and_then(|s| serde_json::from_str::<QualificationManifest>(s).ok());
    Ok(ManifestObservation {
        present: true,
        sha256: Some(sha256_hex(&raw)),
        parsed,
    })
}

fn ensure_dev_report_root(env: &DeployEnv, ctx: CustodyCtx<'_>) -> DRes<OwnedFd> {
    if let Ok(fd) = open_dir_nofollow(&env.report_root, &env.expected_uids, &env.stop_at) {
        return Ok(fd);
    }
    let raw = env
        .report_root
        .to_str()
        .ok_or_else(|| DeployError::refused("report_root_invalid_leaf"))?;
    let (parent, leaf) = super::input::split_parent_and_leaf(raw, "report_root")?;
    let parent_fd = open_dir_nofollow(parent, &env.expected_uids, &env.stop_at)?;
    let root_fd = create_exclusive_dir_in(&parent_fd, leaf, 0o700, ctx)?;
    fsync_dirs(&[&root_fd, &parent_fd])?;
    Ok(root_fd)
}

pub(super) fn create_operation_dir(env: &DeployEnv, op_id: &str) -> DRes<(OwnedFd, OwnedFd)> {
    let ctx = CustodyCtx::new(&env.expected_uids, ErrorStatus::Refused);
    let report_fd = ensure_dev_report_root(env, ctx)?;
    let op_fd = create_exclusive_dir_in(&report_fd, op_id, 0o700, ctx)?;
    fsync_dirs(&[&op_fd, &report_fd])?;
    Ok((report_fd, op_fd))
}

pub(super) fn write_op_json<T: serde::Serialize>(
    op_fd: &OwnedFd,
    leaf: &str,
    val: &T,
    uids: &[u32],
) -> DRes<String> {
    let (sha, _) = write_root_json_exclusive(op_fd, leaf, val, 0o400, uids)?;
    fsync_dirs(&[op_fd])?;
    Ok(sha)
}

pub(super) fn record_journal(op_fd: &OwnedFd, journal: &PhaseJournal, uids: &[u32]) -> DRes<()> {
    publish_phase_journal(op_fd, journal, uids)
}

pub(super) fn write_failure_record(
    op_fd: &OwnedFd,
    rec: &DevFailureRecord,
    uids: &[u32],
) -> DRes<()> {
    let _ = write_root_json_exclusive(op_fd, "failure-record.json", rec, 0o400, uids)?;
    fsync_dirs(&[op_fd])?;
    Ok(())
}
