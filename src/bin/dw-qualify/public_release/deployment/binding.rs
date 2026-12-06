//! Unapplied candidate-manifest/sql-row rendering and final preparation receipt + terminal journal publication.

use super::super::custody::{fsync_dirs, open_dir_nofollow};
use super::super::descriptor::{PURPOSE, RUN_PROFILE};
use super::catalog::verify_catalog_and_logins;
use super::files::{
    PhaseJournal, publish_phase_journal, write_exclusive_owned_bytes_in, write_root_json_exclusive,
};
use super::host::HostSinks;
use super::input::{
    DRes, DeployEnv, DeployError, DeployStatus, MAX_MANIFEST_BYTES, PreparationIntent,
    validate_window_bounds,
};
use super::install::InstallOutcome;
use super::install_observe::{ActiveManifestRecord, verify_active_manifest_unchanged};
use super::process::OperationBudget;
use super::provision_custody::OwnerCustodyDoc;
use rustix::fd::OwnedFd;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct QualificationManifest {
    pub qualification_ref: String,
    pub run_profile: String,
    pub purpose: String,
    pub release_sha256: String,
    pub launcher_sha256: String,
    pub capture_sha256: String,
    pub exporter_sha256: String,
    pub image_digest: String,
    pub boot_id: String,
    pub core_uid: u32,
    pub resolver_ipv4: String,
    pub valid_from_ms: i64,
    pub valid_until_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct CandidateSqlRow {
    pub qualification_ref: String,
    pub run_profile: String,
    pub purpose: String,
    pub release_sha256: String,
    pub launcher_sha256: String,
    pub capture_sha256: String,
    pub exporter_sha256: String,
    pub image_digest: String,
    pub manifest_sha256: String,
    pub boot_id: String,
    pub resolver_ipv4: String,
    pub valid_from_ms: i64,
    pub valid_until_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct PreparationReceipt {
    pub status: String,
    pub qualification_ref: String,
    pub current_qualified: bool,
    pub native_qualification: String,
    pub pilot_ready: bool,
    pub applied_manifest: bool,
    pub applied_sql_row: bool,
    pub intent_sha256: String,
    pub candidate_manifest_sha256: String,
    pub candidate_sql_row_sha256: String,
    pub backup_manifest_sha256: String,
    pub environment_sha256: String,
    pub image_digest: String,
    pub database: String,
    pub role_prefix: String,
    pub admin_role: String,
    pub probed_roles: BTreeMap<String, String>,
    pub installed_hashes: BTreeMap<String, String>,
    pub replaced_leaves: Vec<String>,
    pub previous_active_manifest: ActiveManifestRecord,
}

pub(super) fn build_candidate_manifest(
    intent: &PreparationIntent,
    installed_hashes: &BTreeMap<String, String>,
    host: &HostSinks,
    err_status: DeployStatus,
) -> DRes<QualificationManifest> {
    let get_h = |k: &str| {
        installed_hashes
            .get(k)
            .cloned()
            .ok_or_else(|| DeployError::at(err_status, format!("missing_installed_hash:{k}")))
    };
    Ok(QualificationManifest {
        qualification_ref: intent.qualification_ref.clone(),
        run_profile: RUN_PROFILE.to_owned(),
        purpose: PURPOSE.to_owned(),
        release_sha256: get_h("duskweave")?,
        launcher_sha256: get_h("dw-boundary-launcher")?,
        capture_sha256: get_h("dw-dns-capture")?,
        exporter_sha256: get_h("dw-dns-exporter")?,
        image_digest: intent.image_digest.clone(),
        boot_id: host.boot_id.to_string(),
        core_uid: host.core.uid,
        resolver_ipv4: intent.resolver_ipv4.clone(),
        valid_from_ms: intent.valid_from_ms,
        valid_until_ms: intent.valid_until_ms,
    })
}

pub(super) fn build_candidate_sql_row(
    m: &QualificationManifest,
    manifest_sha256: &str,
) -> CandidateSqlRow {
    CandidateSqlRow {
        qualification_ref: m.qualification_ref.clone(),
        run_profile: m.run_profile.clone(),
        purpose: m.purpose.clone(),
        release_sha256: m.release_sha256.clone(),
        launcher_sha256: m.launcher_sha256.clone(),
        capture_sha256: m.capture_sha256.clone(),
        exporter_sha256: m.exporter_sha256.clone(),
        image_digest: m.image_digest.clone(),
        manifest_sha256: manifest_sha256.to_owned(),
        boot_id: m.boot_id.clone(),
        resolver_ipv4: m.resolver_ipv4.clone(),
        valid_from_ms: m.valid_from_ms,
        valid_until_ms: m.valid_until_ms,
    }
}

fn pre_commit_now_ms(env: &DeployEnv) -> DRes<i64> {
    if let Some(ms) = super::test_pre_commit_now_ms() {
        return Ok(ms);
    }
    env.now_ms()
}

pub(super) struct BindingInputs<'a> {
    pub intent: &'a PreparationIntent,
    pub intent_sha256: &'a str,
    pub install: &'a InstallOutcome,
    pub host: &'a HostSinks,
    pub prev_manifest: &'a ActiveManifestRecord,
    pub custody: &'a OwnerCustodyDoc,
    pub env_sha256: &'a str,
}

fn write_candidate_manifest(
    env: &DeployEnv,
    report_dir: &OwnedFd,
    manifest: &QualificationManifest,
) -> DRes<String> {
    let mut m_bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|_| DeployError::incomplete("candidate_manifest_serialize_failed"))?;
    m_bytes.push(b'\n');
    if m_bytes.len() > MAX_MANIFEST_BYTES || std::str::from_utf8(&m_bytes).is_err() {
        return Err(DeployError::incomplete("candidate_manifest_exceeds_limit"));
    }
    let owner = (
        rustix::process::geteuid().as_raw(),
        rustix::process::getegid().as_raw(),
    );
    write_exclusive_owned_bytes_in(
        report_dir,
        "candidate-manifest.json",
        &m_bytes,
        0o400,
        owner,
        &env.expected_uids,
    )
}

pub(super) fn build_receipt(
    inp: &BindingInputs<'_>,
    probed_roles: BTreeMap<String, String>,
    cand_manifest_sha: String,
    cand_sql_sha: String,
) -> PreparationReceipt {
    PreparationReceipt {
        status: "PREPARED_UNAPPLIED".to_owned(),
        qualification_ref: inp.intent.qualification_ref.clone(),
        current_qualified: false,
        native_qualification: "UNVERIFIED".to_owned(),
        pilot_ready: false,
        applied_manifest: false,
        applied_sql_row: false,
        intent_sha256: inp.intent_sha256.to_owned(),
        candidate_manifest_sha256: cand_manifest_sha,
        candidate_sql_row_sha256: cand_sql_sha,
        backup_manifest_sha256: inp.install.backup_manifest_sha256.clone(),
        environment_sha256: inp.env_sha256.to_owned(),
        image_digest: inp.intent.image_digest.clone(),
        database: inp.intent.database.clone(),
        role_prefix: inp.intent.role_prefix.clone(),
        admin_role: inp.custody.admin_role.clone(),
        probed_roles,
        installed_hashes: inp.install.installed_hashes.clone(),
        replaced_leaves: inp.install.replaced_leaves.clone(),
        previous_active_manifest: inp.prev_manifest.clone(),
    }
}

fn sync_report_dirs(env: &DeployEnv, report_dir: &OwnedFd) -> DRes<()> {
    let p = env
        .report_root
        .parent()
        .ok_or_else(|| DeployError::unknown("report_root_missing_parent"))?;
    let parent_dir = open_dir_nofollow(p, &env.expected_uids, &env.stop_at)
        .map_err(|e| DeployError::unknown(e.reason))?;
    fsync_dirs(&[report_dir, &parent_dir]).map_err(|e| DeployError::unknown(e.reason))?;
    Ok(())
}

fn record_failure_before_terminal(
    env: &DeployEnv,
    report_dir: &OwnedFd,
    inp: &BindingInputs<'_>,
    phase: &str,
    err: DeployError,
) -> DeployError {
    let status = if err.status == DeployStatus::Unknown {
        "UNKNOWN"
    } else {
        "INCOMPLETE"
    };
    let failed = PhaseJournal {
        qualification_ref: inp.intent.qualification_ref.clone(),
        phase: phase.to_owned(),
        status: status.to_owned(),
        replaced_leaves: inp.install.replaced_leaves.clone(),
        database_custody_written: true,
        reason: Some(err.reason.clone()),
    };
    if publish_phase_journal(report_dir, &failed, &env.expected_uids).is_err() {
        return DeployError::unknown(format!(
            "terminal_journal_incomplete_disposition_unresolved:{}",
            err.reason
        ));
    }
    err
}

fn run_final_pre_terminal_checks(
    env: &DeployEnv,
    inp: &BindingInputs<'_>,
    budget: OperationBudget,
) -> DRes<()> {
    verify_active_manifest_unchanged(env, inp.prev_manifest, DeployStatus::Incomplete)?;
    validate_window_bounds(
        inp.intent.valid_from_ms,
        inp.intent.valid_until_ms,
        pre_commit_now_ms(env)?,
    )
    .map_err(|_| DeployError::blocked("validity_window_expired_before_commit"))?;
    budget.check_remaining()
}

pub(super) fn publish_receipt_then_verify_then_terminal(
    env: &DeployEnv,
    report_dir: &OwnedFd,
    inp: &BindingInputs<'_>,
    receipt: &PreparationReceipt,
    budget: OperationBudget,
) -> DRes<()> {
    if let Err(err) = budget.check_remaining() {
        return Err(record_failure_before_terminal(
            env,
            report_dir,
            inp,
            "binding_deadline_expired",
            err,
        ));
    }
    if let Err(err) = write_root_json_exclusive(
        report_dir,
        "preparation-receipt.json",
        receipt,
        0o400,
        &env.expected_uids,
    )
    .and_then(|_| sync_report_dirs(env, report_dir))
    {
        return Err(record_failure_before_terminal(
            env,
            report_dir,
            inp,
            "receipt_write_failed",
            err,
        ));
    }
    if let Err(err) = run_final_pre_terminal_checks(env, inp, budget) {
        return Err(record_failure_before_terminal(
            env,
            report_dir,
            inp,
            "receipt_written_unsealed",
            err,
        ));
    }
    let terminal_journal = PhaseJournal {
        qualification_ref: inp.intent.qualification_ref.clone(),
        phase: "prepared_unapplied".to_owned(),
        status: "PREPARED_UNAPPLIED".to_owned(),
        replaced_leaves: inp.install.replaced_leaves.clone(),
        database_custody_written: true,
        reason: None,
    };
    publish_phase_journal(report_dir, &terminal_journal, &env.expected_uids)
        .map_err(|e| {
            DeployError::unknown(format!("terminal_phase_journal_unresolved:{}", e.reason))
        })
        .and_then(|()| {
            #[cfg(test)]
            if let Some(hook) = super::test_hooks::take_terminal_hook() {
                hook(budget);
            }
            super::check_test_unknown("terminal_report_sync_fault")
        })
        .and_then(|()| sync_report_dirs(env, report_dir))
        .and_then(|()| budget.check_remaining())
        .map_err(|err| {
            record_failure_before_terminal(env, report_dir, inp, "receipt_written_unsealed", err)
        })
}

pub(super) fn write_candidate_artifacts(
    env: &DeployEnv,
    report_dir: &OwnedFd,
    inp: &BindingInputs<'_>,
) -> DRes<(String, String)> {
    let manifest = build_candidate_manifest(
        inp.intent,
        &inp.install.installed_hashes,
        inp.host,
        DeployStatus::Incomplete,
    )?;
    let cand_manifest_sha = write_candidate_manifest(env, report_dir, &manifest)?;
    let sql_row = build_candidate_sql_row(&manifest, &cand_manifest_sha);
    let (cand_sql_sha, _) = write_root_json_exclusive(
        report_dir,
        "candidate-sql-row.json",
        &sql_row,
        0o400,
        &env.expected_uids,
    )?;
    Ok((cand_manifest_sha, cand_sql_sha))
}

pub(super) fn finalize_unapplied_binding(
    env: &DeployEnv,
    report_dir: &OwnedFd,
    inp: &BindingInputs<'_>,
    budget: OperationBudget,
) -> DRes<PreparationReceipt> {
    let probed_roles =
        match verify_catalog_and_logins(env, inp.custody, DeployStatus::Incomplete, budget) {
            Ok(roles) => roles,
            Err(err) => {
                return Err(record_failure_before_terminal(
                    env,
                    report_dir,
                    inp,
                    "binding_probe_failed",
                    err,
                ));
            }
        };
    let (cand_manifest_sha, cand_sql_sha) = match write_candidate_artifacts(env, report_dir, inp) {
        Ok(shas) => shas,
        Err(err) => {
            return Err(record_failure_before_terminal(
                env,
                report_dir,
                inp,
                "candidate_artifacts_failed",
                err,
            ));
        }
    };
    let receipt = build_receipt(inp, probed_roles, cand_manifest_sha, cand_sql_sha);
    publish_receipt_then_verify_then_terminal(env, report_dir, inp, &receipt, budget)?;
    Ok(receipt)
}
