//! Read-only `--inspect` observation and terminal-evidence classification. Holds no write authority.

use super::super::super::super::custody::open_dir_nofollow;
use super::super::super::super::descriptor::BINARY_MEMBERS;
use super::super::super::binding::{
    CandidateSqlRow, QualificationManifest, build_candidate_sql_row,
};
use super::super::super::files::{PhaseJournal, read_strict_json_in};
use super::super::super::host::{observe_host_sinks, resolve_core_account};
use super::super::super::input::{
    DRes, DeployEnv, DeployError, DeployStatus, MAX_INTENT_BYTES, MAX_MANIFEST_BYTES,
};
use super::super::super::install::verify_installed_artifacts;
use super::super::super::process::OperationBudget;
use super::super::super::provision_custody::verify_config_custody_readonly;
use super::super::database::inspect_sql_state;
use super::super::input::{DevDeployRequest, SqlStateCounts};
use super::{
    DevDeployReceipt, DevFailureRecord, DevInspectReport, ManifestObservation, NATIVE_FAILURE_LEAF,
    NativeVerifierFailure, inspect_active_manifest_readonly,
};
use rustix::fd::OwnedFd;
use rustix::fs::{AtFlags, statat};
use rustix::io::Errno;
use serde::Deserialize;
use std::collections::BTreeMap;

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

/// `Unobserved` is a failed custody or query observation; it is never an absent row.
enum SqlObservation {
    Unobserved,
    Observed {
        row: Option<Box<CandidateSqlRow>>,
        counts: SqlStateCounts,
    },
}

impl SqlObservation {
    fn row(&self) -> Option<&CandidateSqlRow> {
        match self {
            Self::Observed { row, .. } => row.as_deref(),
            Self::Unobserved => None,
        }
    }

    fn checked(&self) -> bool {
        matches!(self, Self::Observed { .. })
    }
}

fn inspect_pg_if_custody(
    env: &DeployEnv,
    op_id: &str,
    cand_qref: Option<&str>,
    now_ms: i64,
    budget: OperationBudget,
) -> SqlObservation {
    let sinks = observe_host_sinks(env, budget).map(|h| h.core);
    let Ok(core) = sinks.or_else(|_| resolve_core_account(env)) else {
        return SqlObservation::Unobserved;
    };
    let Ok((custody, _)) = verify_config_custody_readonly(env, &core, None, DeployStatus::Unknown)
    else {
        return SqlObservation::Unobserved;
    };
    match inspect_sql_state(env, op_id, &custody, cand_qref, now_ms, budget) {
        Ok((row, counts)) => SqlObservation::Observed {
            row: row.map(Box::new),
            counts,
        },
        Err(_) => SqlObservation::Unobserved,
    }
}

struct LoadedOpArtifacts {
    request: Option<DevDeployRequest>,
    phase_journal: Option<PhaseJournal>,
    candidate_manifest: Option<QualificationManifest>,
    failure_record: Option<DevFailureRecord>,
    native_verifier_failure: Option<NativeVerifierFailure>,
    receipt: Option<DevDeployReceipt>,
}

fn load_op_artifacts(op_fd: &OwnedFd, uids: &[u32]) -> DRes<LoadedOpArtifacts> {
    Ok(LoadedOpArtifacts {
        request: read_opt(op_fd, "operation-request.json", MAX_INTENT_BYTES, uids)?,
        phase_journal: read_opt(op_fd, "phase-journal.json", MAX_MANIFEST_BYTES, uids)?,
        candidate_manifest: read_opt(op_fd, "candidate-manifest.json", MAX_MANIFEST_BYTES, uids)?,
        failure_record: read_opt(op_fd, "failure-record.json", MAX_MANIFEST_BYTES, uids)?,
        native_verifier_failure: read_opt(op_fd, NATIVE_FAILURE_LEAF, MAX_MANIFEST_BYTES, uids)?,
        receipt: read_opt(op_fd, "deploy-receipt.json", MAX_MANIFEST_BYTES, uids)?,
    })
}

/// Producers put the operation ID, not the manifest UUID, in the journal reference.
fn journal_is_terminal_success(op_id: &str, journal: &PhaseJournal) -> bool {
    journal.qualification_ref == op_id
        && journal.phase == "completed"
        && journal.status == "SUCCEEDED"
        && journal.reason.is_none()
}

fn receipt_claims_ready(receipt: &DevDeployReceipt) -> bool {
    receipt.status == "READY_DEV_HOST"
        && receipt.ready_for_authorized_run
        && !receipt.public_effect_verified
        && !receipt.pilot_ready
}

fn receipt_hashes_bound(
    receipt: &DevDeployReceipt,
    request: &DevDeployRequest,
    cand: &QualificationManifest,
) -> bool {
    let requested: BTreeMap<String, String> = request
        .binaries
        .to_member_entries()
        .into_iter()
        .map(|m| (m.path, m.sha256))
        .collect();
    let candidate = [
        &cand.release_sha256,
        &cand.launcher_sha256,
        &cand.capture_sha256,
        &cand.exporter_sha256,
    ];
    receipt.installed_hashes == requested
        && BINARY_MEMBERS
            .iter()
            .zip(candidate)
            .all(|(name, sha)| requested.get(*name) == Some(sha))
        && receipt.image_digest == request.image_digest
        && receipt.image_digest == cand.image_digest
}

fn terminal_tuple_coherent(
    op_id: &str,
    art: &LoadedOpArtifacts,
    cand: &QualificationManifest,
    active: &ManifestObservation,
) -> bool {
    let (Some(request), Some(receipt), Some(journal)) = (
        art.request.as_ref(),
        art.receipt.as_ref(),
        art.phase_journal.as_ref(),
    ) else {
        return false;
    };
    request.operation_id == op_id
        && receipt.operation_id == op_id
        && receipt.qualification_ref == cand.qualification_ref
        && active.sha256.as_deref() == Some(receipt.manifest_sha256.as_str())
        && receipt_claims_ready(receipt)
        && receipt_hashes_bound(receipt, request, cand)
        && journal_is_terminal_success(op_id, journal)
}

fn classify_present_manifest(
    op_id: &str,
    art: &LoadedOpArtifacts,
    cand: &QualificationManifest,
    active: &ManifestObservation,
    sql: &SqlObservation,
    bins_ok: Option<bool>,
) -> &'static str {
    // Recorded failure outranks any earlier success artifact.
    if art.failure_record.is_some() {
        return "UNKNOWN_UNRESOLVED_ACTIVE_MANIFEST_PRESENT";
    }
    if !sql.checked() {
        return "UNKNOWN_SQL_UNOBSERVED_ACTIVE_MANIFEST_PRESENT";
    }
    let sql_match = active
        .sha256
        .as_deref()
        .is_some_and(|sha| sql.row() == Some(&build_candidate_sql_row(cand, sha)));
    let observed = active.parsed.as_ref() == Some(cand) && sql_match && bins_ok == Some(true);
    if observed && terminal_tuple_coherent(op_id, art, cand, active) {
        "READY_CANDIDATE"
    } else {
        "PARTIAL_OR_MISMATCHED_STATE"
    }
}

fn classify_absent_manifest(
    has_sql: bool,
    failure: Option<&DevFailureRecord>,
    sql_checked: bool,
) -> &'static str {
    if has_sql {
        "MANIFEST_DISABLED_SQL_COMMITTED_REFUSED"
    } else if let Some(f) = failure {
        if f.possible_committed_sql && !sql_checked {
            "FAILED_MANIFEST_DISABLED_SQL_UNKNOWN"
        } else {
            "FAILED_MANIFEST_DISABLED"
        }
    } else {
        "NO_ACTIVE_MANIFEST"
    }
}

fn classify_inspect_disposition(
    op_id: &str,
    art: &LoadedOpArtifacts,
    active: &ManifestObservation,
    sql: &SqlObservation,
    bins_ok: Option<bool>,
) -> &'static str {
    if !active.present {
        return classify_absent_manifest(
            sql.row().is_some(),
            art.failure_record.as_ref(),
            sql.checked(),
        );
    }
    match art.candidate_manifest.as_ref() {
        Some(c) => classify_present_manifest(op_id, art, c, active, sql, bins_ok),
        None if active.parsed.is_some() => "OTHER_ACTIVE_MANIFEST_PRESENT",
        None => "ACTIVE_MANIFEST_UNPARSEABLE",
    }
}

pub(in super::super) fn inspect_operation(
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
    let sql = inspect_pg_if_custody(env, op_id, cand_qref, now_ms, budget);
    let effective_disposition =
        classify_inspect_disposition(op_id, &art, &active_manifest, &sql, installed_hashes_match)
            .to_owned();
    let (sql_row, sql_state) = match sql {
        SqlObservation::Observed { row, counts } => (row.map(|r| *r), Some(counts)),
        SqlObservation::Unobserved => (None, None),
    };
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
        native_verifier_failure: art.native_verifier_failure,
        receipt: art.receipt,
    })
}
