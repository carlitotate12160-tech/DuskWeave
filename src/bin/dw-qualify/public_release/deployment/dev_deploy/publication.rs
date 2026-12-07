//! Dev-deploy disablement, staged artifact replacement, manifest/SQL publication, and quarantine recovery.

use super::super::super::custody::{CustodyCtx, fsync_dirs, read_protected_file_bytes};
use super::super::super::descriptor::{ErrorStatus, MemberEntry, PURPOSE, RUN_PROFILE, sha256_hex};
use super::super::binding::{CandidateSqlRow, QualificationManifest, build_candidate_sql_row};
use super::super::files::{remove_owned_leaf_confirmed, write_exclusive_owned_bytes_in};
use super::super::host::{HostSinks, observe_boot_id};
use super::super::input::{
    DRes, DeployEnv, DeployError, DeployStatus, MAX_MANIFEST_BYTES, system_now_ms,
};
use super::super::install::{
    ArtifactInstallInputs, InstallOutcome, backup_stage_and_install_artifacts,
    verify_installed_artifacts,
};
use super::super::install_observe::{
    ActiveManifestObs, ActiveManifestRecord, PreviousBinaryRecord,
};
use super::super::process::OperationBudget;
use super::super::provision_custody::OwnerCustodyDoc;
use super::candidate::build_and_serialize_manifest;
use super::database::insert_and_readback_qualification;
use super::evidence::{
    DevDeployReceipt, DevFailureRecord, PUBLISHED_MANIFEST_MODE, open_manifest_dir, record_journal,
    verify_active_manifest_digest, write_failure_record, write_op_json,
};
use super::input::DevDeployRequest;
use super::native::run_core_host_qualify_sentinel;
use rustix::fd::OwnedFd;
use rustix::fs::{AtFlags, fsync, statat};
use rustix::io::Errno;
use std::collections::BTreeMap;

const LEGACY_DNS_RUN_PROFILE: &str = "autonomous-dns-genai-live-v1";

pub(super) fn absent_manifest_record() -> ActiveManifestRecord {
    ActiveManifestRecord {
        present: false,
        sha256: None,
        size: None,
        backup_leaf: None,
    }
}

fn parse_and_check_existing_manifest(raw: Vec<u8>, now_ms: i64) -> DRes<ActiveManifestObs> {
    let text =
        std::str::from_utf8(&raw).map_err(|_| DeployError::refused("active_manifest_non_utf8"))?;
    let parsed: QualificationManifest = serde_json::from_str(text)
        .map_err(|_| DeployError::refused("active_manifest_malformed"))?;
    if !((parsed.run_profile == LEGACY_DNS_RUN_PROFILE || parsed.run_profile == RUN_PROFILE)
        && parsed.purpose == PURPOSE)
    {
        return Err(DeployError::refused("active_manifest_unexpected_profile"));
    }
    if parsed.valid_until_ms >= now_ms {
        return Err(DeployError::refused("active_manifest_still_unexpired"));
    }
    Ok(ActiveManifestObs {
        record: ActiveManifestRecord {
            present: true,
            sha256: Some(sha256_hex(&raw)),
            size: Some(raw.len() as u64),
            backup_leaf: Some("previous-active-manifest.json".to_owned()),
        },
        raw_bytes: Some(raw),
    })
}

pub(super) fn observe_existing_active_manifest(
    env: &DeployEnv,
    now_ms: i64,
) -> DRes<ActiveManifestObs> {
    let (dir, leaf) = open_manifest_dir(env, DeployStatus::Refused)?;
    match statat(&dir, leaf.as_bytes(), AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => {
            return Ok(ActiveManifestObs {
                record: absent_manifest_record(),
                raw_bytes: None,
            });
        }
        Err(_) => return Err(DeployError::refused("active_manifest_stat_failed")),
        Ok(_) => {}
    }
    let ctx = CustodyCtx::new(&env.expected_uids, ErrorStatus::Refused);
    let raw =
        read_protected_file_bytes(&dir, leaf, ctx, Some(&[0o400, 0o444]), MAX_MANIFEST_BYTES)?;
    parse_and_check_existing_manifest(raw, now_ms)
}

pub(super) fn disable_active_manifest_confirmed(
    env: &DeployEnv,
    err_status: DeployStatus,
) -> DRes<()> {
    super::super::check_test_fail("manifest_disable")?;
    let (dir, leaf) = open_manifest_dir(env, err_status)?;
    remove_owned_leaf_confirmed(&dir, leaf)?;
    fsync(&dir).map_err(|_| DeployError::unknown("active_manifest_disable_fsync_failed"))?;
    match statat(&dir, leaf.as_bytes(), AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => Ok(()),
        _ => Err(DeployError::unknown("active_manifest_still_present")),
    }
}

fn publish_active_manifest_file(env: &DeployEnv, raw: &[u8], expected_sha: &str) -> DRes<()> {
    let (dir, leaf) = open_manifest_dir(env, DeployStatus::Incomplete)?;
    if !matches!(
        statat(&dir, leaf.as_bytes(), AtFlags::SYMLINK_NOFOLLOW),
        Err(Errno::NOENT)
    ) {
        return Err(DeployError::incomplete("active_manifest_not_disabled"));
    }
    let owner = (
        rustix::process::geteuid().as_raw(),
        rustix::process::getegid().as_raw(),
    );
    let written = write_exclusive_owned_bytes_in(
        &dir,
        leaf,
        raw,
        PUBLISHED_MANIFEST_MODE,
        owner,
        &env.expected_uids,
    )?;
    if written != expected_sha {
        return Err(DeployError::unknown("active_manifest_digest_mismatch"));
    }
    fsync(&dir).map_err(|_| DeployError::incomplete("active_manifest_publish_fsync_failed"))
}

pub(super) fn quarantine_failure(
    env: &DeployEnv,
    op_dir: &OwnedFd,
    op_id: &str,
    primary: DeployError,
    possible_committed_sql: bool,
    tag: &str,
) -> DeployError {
    let invalidation_confirmed =
        disable_active_manifest_confirmed(env, DeployStatus::Unknown).is_ok();
    let (status, reason, runtime_refusal_guaranteed, detail) = if invalidation_confirmed {
        let st = if primary.status == DeployStatus::Unknown || possible_committed_sql {
            DeployStatus::Unknown
        } else {
            primary.status
        };
        (
            st,
            format!("{tag}_manifest_disabled:{}", primary.reason),
            true,
            "Active manifest removal and fsync confirmed; runtime m1-run admission is refused."
                .to_owned(),
        )
    } else {
        (
            DeployStatus::Unknown,
            format!("{tag}_manifest_invalidation_unresolved:{}", primary.reason),
            false,
            "Manifest invalidation could not be confirmed; if the SQL row committed and matching manifest remains readable, runtime may remain usable.".to_owned(),
        )
    };
    let rec = DevFailureRecord {
        status: status.as_str().to_owned(),
        operation_id: op_id.to_owned(),
        reason: reason.clone(),
        manifest_quarantined: true,
        invalidation_confirmed,
        possible_committed_sql,
        runtime_refusal_guaranteed,
        detail,
    };
    let _ = write_failure_record(op_dir, &rec, &env.expected_uids);
    DeployError::at(status, reason)
}

pub(super) struct StageInstallArgs<'a> {
    pub op_dir: &'a OwnedFd,
    pub art_dir: &'a OwnedFd,
    pub qref_placeholder: &'a str,
    pub members: &'a [MemberEntry; 4],
    pub old_bins: &'a [PreviousBinaryRecord],
    pub old_manifest: &'a ActiveManifestObs,
}

pub(super) struct PublishBindingArgs<'a> {
    pub report_fd: &'a OwnedFd,
    pub op_dir: &'a OwnedFd,
    pub req: &'a DevDeployRequest,
    pub members: &'a [MemberEntry; 4],
    pub installed: &'a BTreeMap<String, String>,
    pub host: &'a HostSinks,
    pub custody: &'a OwnerCustodyDoc,
}

pub(super) fn install_stage_disable_old(
    env: &DeployEnv,
    args: &StageInstallArgs<'_>,
    budget: OperationBudget,
) -> DRes<InstallOutcome> {
    let absent = absent_manifest_record();
    let inp = ArtifactInstallInputs {
        qref: args.qref_placeholder,
        artifacts: args.members,
        old_bins: args.old_bins,
        backup_manifest: args.old_manifest,
        expected_manifest_during_install: &absent,
    };
    let disabled_old = std::cell::Cell::new(false);
    let res =
        backup_stage_and_install_artifacts(env, args.op_dir, args.art_dir, &inp, budget, || {
            if args.old_manifest.record.present {
                disable_active_manifest_confirmed(env, DeployStatus::Refused)?;
                disabled_old.set(true);
            }
            Ok(())
        });
    res.map_err(|err| {
        if disabled_old.get() {
            quarantine_failure(
                env,
                args.op_dir,
                args.qref_placeholder,
                err,
                false,
                "post_disable_install",
            )
        } else {
            err
        }
    })
}

fn publish_manifest_and_sentinel(
    env: &DeployEnv,
    args: &PublishBindingArgs<'_>,
    manifest: &QualificationManifest,
    m_bytes: &[u8],
    m_sha: &str,
    budget: OperationBudget,
) -> DRes<String> {
    let op_id = &args.req.operation_id;
    if let Err(e) = publish_active_manifest_file(env, m_bytes, m_sha) {
        return Err(quarantine_failure(
            env,
            args.op_dir,
            op_id,
            e,
            false,
            "manifest_publish",
        ));
    }
    run_core_host_qualify_sentinel(env, &args.host.core, manifest, budget)
        .map_err(|e| quarantine_failure(env, args.op_dir, op_id, e, false, "host_qualify_sentinel"))
}

fn write_and_insert_sql_row(
    env: &DeployEnv,
    args: &PublishBindingArgs<'_>,
    manifest: &QualificationManifest,
    m_sha: &str,
    budget: OperationBudget,
) -> DRes<CandidateSqlRow> {
    let op_id = &args.req.operation_id;
    let sql_row = build_candidate_sql_row(manifest, m_sha);
    write_op_json(
        args.op_dir,
        "candidate-sql-row.json",
        &sql_row,
        &env.expected_uids,
    )
    .map_err(|e| quarantine_failure(env, args.op_dir, op_id, e, false, "candidate_sql_row"))?;
    let now_ms = system_now_ms()
        .map_err(|e| quarantine_failure(env, args.op_dir, op_id, e, false, "sql_clock"))?;
    insert_and_readback_qualification(env, op_id, args.custody, &sql_row, now_ms, budget)
        .map_err(|e| quarantine_failure(env, args.op_dir, op_id, e, true, "sql_qualification"))?;
    Ok(sql_row)
}

pub(super) fn finalize_published_operation(
    env: &DeployEnv,
    op_fd: &OwnedFd,
    receipt: &DevDeployReceipt,
    journal: &mut super::super::files::PhaseJournal,
) -> DRes<()> {
    write_op_json(op_fd, "deploy-receipt.json", receipt, &env.expected_uids).map_err(|e| {
        quarantine_failure(
            env,
            op_fd,
            &receipt.operation_id,
            e,
            true,
            "post_publish_receipt",
        )
    })?;
    journal.phase = "completed".to_owned();
    journal.status = "SUCCEEDED".to_owned();
    journal.database_custody_written = true;
    record_journal(op_fd, journal, &env.expected_uids).map_err(|e| {
        quarantine_failure(
            env,
            op_fd,
            &receipt.operation_id,
            e,
            true,
            "post_publish_journal",
        )
    })
}

pub(super) fn publish_and_verify_binding(
    env: &DeployEnv,
    args: &PublishBindingArgs<'_>,
    budget: OperationBudget,
) -> DRes<(QualificationManifest, String, CandidateSqlRow, String)> {
    let (manifest, m_bytes, m_sha) =
        build_and_serialize_manifest(args.req, args.installed, args.host)?;
    write_op_json(
        args.op_dir,
        "candidate-manifest.json",
        &manifest,
        &env.expected_uids,
    )?;
    let sentinel = publish_manifest_and_sentinel(env, args, &manifest, &m_bytes, &m_sha, budget)?;
    let sql_row = write_and_insert_sql_row(env, args, &manifest, &m_sha, budget)?;
    verify_final_state(env, args, &m_sha, m_bytes.len() as u64, budget).map_err(|e| {
        quarantine_failure(
            env,
            args.op_dir,
            &args.req.operation_id,
            e,
            true,
            "final_recheck",
        )
    })?;
    Ok((manifest, m_sha, sql_row, sentinel))
}

fn check_host_and_window_fresh(
    env: &DeployEnv,
    host: &HostSinks,
    valid_until_ms: i64,
    budget: OperationBudget,
) -> DRes<()> {
    if observe_boot_id(env)? != host.boot_id {
        return Err(DeployError::incomplete("host_boot_id_changed"));
    }
    if system_now_ms()? >= valid_until_ms {
        return Err(DeployError::incomplete(
            "validity_window_exhausted_before_completion",
        ));
    }
    budget.check_remaining()
}

fn verify_final_state(
    env: &DeployEnv,
    args: &PublishBindingArgs<'_>,
    manifest_sha: &str,
    manifest_len: u64,
    budget: OperationBudget,
) -> DRes<()> {
    super::super::check_test_fail("final_sync_or_deadline")?;
    verify_active_manifest_digest(env, manifest_sha, manifest_len, DeployStatus::Incomplete)?;
    verify_installed_artifacts(env, args.members, DeployStatus::Incomplete)?;
    check_host_and_window_fresh(env, args.host, args.req.valid_until_ms, budget)?;
    fsync_dirs(&[args.op_dir, args.report_fd])?;
    Ok(())
}

#[cfg(test)]
pub(in super::super) fn create_manifest_for_test(
    env: &DeployEnv,
    op_dir: &OwnedFd,
    req: &DevDeployRequest,
    installed: &BTreeMap<String, String>,
    host: &HostSinks,
) -> DRes<(QualificationManifest, Vec<u8>, String)> {
    let (m, bytes, sha) = build_and_serialize_manifest(req, installed, host)?;
    write_op_json(op_dir, "candidate-manifest.json", &m, &env.expected_uids)?;
    publish_active_manifest_file(env, &bytes, &sha)?;
    Ok((m, bytes, sha))
}
