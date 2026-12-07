//! Native witness validation, operation-local journal/receipt, and read-only `--inspect` view.

use super::super::super::custody::{
    CustodyCtx, create_exclusive_dir_in, fsync_dirs, open_dir_nofollow, read_protected_file_bytes,
};
use super::super::super::descriptor::{ErrorStatus, sha256_hex};
use super::super::binding::{CandidateSqlRow, QualificationManifest};
use super::super::files::{
    PhaseJournal, publish_phase_journal, read_strict_json_in, write_root_json_exclusive,
};
use super::super::host::{CoreAccount, observe_host_sinks, resolve_core_account};
use super::super::input::{
    DRes, DeployEnv, DeployError, DeployStatus, MAX_INTENT_BYTES, MAX_MANIFEST_BYTES,
};
use super::super::install::verify_installed_artifacts;
use super::super::process::OperationBudget;
use super::super::provision_custody::verify_config_custody_readonly;
use super::database::inspect_sql_state;
use super::input::{DevDeployRequest, NativeVerifierRequest, SqlStateCounts};
pub(in super::super) use super::input::{NativeCompletionWitness, NativeScenarioOutcome};
use rustix::fd::OwnedFd;
use rustix::fs::{AtFlags, statat};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct ManifestObservation {
    pub present: bool,
    pub sha256: Option<String>,
    pub parsed: Option<QualificationManifest>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct DevDeployReceipt {
    pub status: String,
    pub operation_id: String,
    pub qualification_ref: String,
    pub ready_for_authorized_run: bool,
    pub public_effect_verified: bool,
    pub pilot_ready: bool,
    pub manifest_sha256: String,
    pub image_digest: String,
    pub database: String,
    pub admin_role: String,
    pub installed_hashes: BTreeMap<String, String>,
    pub native_witness_sha256: String,
    pub core_sentinel_disposition: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct DevFailureRecord {
    pub status: String,
    pub operation_id: String,
    pub reason: String,
    pub manifest_quarantined: bool,
    pub invalidation_confirmed: bool,
    pub possible_committed_sql: bool,
    pub runtime_refusal_guaranteed: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct DevInspectReport {
    pub status: String,
    pub operation_id: String,
    pub effective_disposition: String,
    pub request: Option<DevDeployRequest>,
    pub phase_journal: Option<PhaseJournal>,
    pub candidate_manifest: Option<QualificationManifest>,
    pub active_manifest: ManifestObservation,
    pub sql_row: Option<CandidateSqlRow>,
    pub sql_state: Option<SqlStateCounts>,
    pub installed_hashes_match: Option<bool>,
    pub failure_record: Option<DevFailureRecord>,
    pub receipt: Option<DevDeployReceipt>,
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
    let raw_str = env
        .active_manifest_path
        .to_str()
        .ok_or_else(|| DeployError::unknown("active_manifest_invalid_leaf"))?;
    let (parent, leaf) = super::input::split_parent_and_leaf(raw_str, "active_manifest")
        .map_err(|e| DeployError::unknown(e.reason))?;
    let dir = open_dir_nofollow(parent, &env.expected_uids, &env.stop_at)?;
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

pub(super) fn inspect_active_manifest_readonly(env: &DeployEnv) -> DRes<ManifestObservation> {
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
    let parent = env
        .report_root
        .parent()
        .ok_or_else(|| DeployError::refused("report_root_missing_parent"))?;
    let leaf = env
        .report_root
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| DeployError::refused("report_root_invalid_leaf"))?;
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

pub(super) fn write_op_json<T: Serialize>(
    op_fd: &OwnedFd,
    leaf: &str,
    val: &T,
    uids: &[u32],
) -> DRes<String> {
    let (sha, _) = write_root_json_exclusive(op_fd, leaf, val, 0o400, uids)?;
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
    Ok(())
}

fn read_opt<T: for<'de> Deserialize<'de>>(
    op_fd: &OwnedFd,
    leaf: &str,
    max: usize,
    uids: &[u32],
) -> DRes<Option<T>> {
    match statat(op_fd, leaf.as_bytes(), AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => return Ok(None),
        Err(_) => return Err(DeployError::unknown(format!("inspect_stat_failed:{leaf}"))),
        Ok(_) => {}
    }
    let (val, _, _) = read_strict_json_in(op_fd, leaf, uids, &[0o400], max, DeployStatus::Unknown)?;
    Ok(Some(val))
}

fn inspect_pg_if_custody(
    env: &DeployEnv,
    op_id: &str,
    core: &CoreAccount,
    cand_qref: Option<&str>,
    now_ms: i64,
    budget: OperationBudget,
) -> (Option<CandidateSqlRow>, Option<SqlStateCounts>) {
    let Ok((custody, _)) = verify_config_custody_readonly(env, core, None, DeployStatus::Unknown)
    else {
        return (None, None);
    };
    inspect_sql_state(env, op_id, &custody, cand_qref, now_ms, budget)
        .map(|(row, cnt)| (row, Some(cnt)))
        .unwrap_or((None, None))
}

fn classify_present_manifest(
    cand: &QualificationManifest,
    active: &ManifestObservation,
    sql_row: Option<&CandidateSqlRow>,
    bins_ok: Option<bool>,
    failure: Option<&DevFailureRecord>,
    receipt: Option<&DevDeployReceipt>,
) -> String {
    let match_ok = active.parsed.as_ref() == Some(cand)
        && sql_row.is_some_and(|r| r.qualification_ref == cand.qualification_ref);
    if receipt.is_some() && match_ok && bins_ok == Some(true) {
        "READY_CANDIDATE".to_owned()
    } else if failure.is_some() {
        "UNKNOWN_UNRESOLVED_ACTIVE_MANIFEST_PRESENT".to_owned()
    } else {
        "PARTIAL_OR_MISMATCHED_STATE".to_owned()
    }
}

fn classify_absent_manifest(has_sql: bool, has_failure: bool) -> String {
    if has_sql {
        "MANIFEST_DISABLED_SQL_COMMITTED_REFUSED".to_owned()
    } else if has_failure {
        "FAILED_MANIFEST_DISABLED".to_owned()
    } else {
        "NO_ACTIVE_MANIFEST".to_owned()
    }
}

fn classify_inspect_disposition(
    cand: Option<&QualificationManifest>,
    active: &ManifestObservation,
    sql_row: Option<&CandidateSqlRow>,
    bins_ok: Option<bool>,
    failure: Option<&DevFailureRecord>,
    receipt: Option<&DevDeployReceipt>,
) -> String {
    if !active.present {
        return classify_absent_manifest(sql_row.is_some(), failure.is_some());
    }
    match cand {
        Some(c) => classify_present_manifest(c, active, sql_row, bins_ok, failure, receipt),
        None if active.parsed.is_some() => "OTHER_ACTIVE_MANIFEST_PRESENT".to_owned(),
        None => "ACTIVE_MANIFEST_UNPARSEABLE".to_owned(),
    }
}

struct LoadedOpArtifacts {
    request: Option<DevDeployRequest>,
    phase_journal: Option<PhaseJournal>,
    candidate_manifest: Option<QualificationManifest>,
    failure_record: Option<DevFailureRecord>,
    receipt: Option<DevDeployReceipt>,
}

fn load_op_artifacts(op_fd: &OwnedFd, uids: &[u32]) -> DRes<LoadedOpArtifacts> {
    Ok(LoadedOpArtifacts {
        request: read_opt(op_fd, "operation-request.json", MAX_INTENT_BYTES, uids)?,
        phase_journal: read_opt(op_fd, "phase-journal.json", MAX_MANIFEST_BYTES, uids)?,
        candidate_manifest: read_opt(op_fd, "candidate-manifest.json", MAX_MANIFEST_BYTES, uids)?,
        failure_record: read_opt(op_fd, "failure-record.json", MAX_MANIFEST_BYTES, uids)?,
        receipt: read_opt(op_fd, "deploy-receipt.json", MAX_MANIFEST_BYTES, uids)?,
    })
}

pub(super) fn inspect_operation(
    env: &DeployEnv,
    op_id: &str,
    now_ms: i64,
    budget: OperationBudget,
) -> DRes<DevInspectReport> {
    let op_fd = open_dir_nofollow(
        &env.report_root.join(op_id),
        &env.expected_uids,
        &env.stop_at,
    )
    .map_err(|_| DeployError::refused("inspect_operation_dir_missing"))?;
    let art = load_op_artifacts(&op_fd, &env.expected_uids)?;
    let active_manifest = inspect_active_manifest_readonly(env)?;
    let installed_hashes_match = art.request.as_ref().map(|r| {
        verify_installed_artifacts(env, &r.binaries.to_member_entries(), DeployStatus::Unknown)
            .is_ok()
    });
    let cand_qref = art
        .candidate_manifest
        .as_ref()
        .map(|m| m.qualification_ref.as_str());
    let (sql_row, sql_state) = match observe_host_sinks(env, budget)
        .map(|h| h.core)
        .or_else(|_| resolve_core_account(env))
    {
        Ok(core) => inspect_pg_if_custody(env, op_id, &core, cand_qref, now_ms, budget),
        Err(_) => (None, None),
    };
    let effective_disposition = classify_inspect_disposition(
        art.candidate_manifest.as_ref(),
        &active_manifest,
        sql_row.as_ref(),
        installed_hashes_match,
        art.failure_record.as_ref(),
        art.receipt.as_ref(),
    );
    Ok(DevInspectReport {
        status: "INSPECTED".to_owned(),
        operation_id: op_id.to_owned(),
        effective_disposition,
        request: art.request,
        phase_journal: art.phase_journal,
        candidate_manifest: art.candidate_manifest,
        active_manifest,
        sql_row,
        sql_state,
        installed_hashes_match,
        failure_record: art.failure_record,
        receipt: art.receipt,
    })
}
