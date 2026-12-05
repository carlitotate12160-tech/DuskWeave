//! Read-only backup and candidate file verification helpers for `reconcile-deployment`.

use super::super::custody::{
    CustodyCtx, open_protected_file_in, open_sub_dir_in, stream_hash_file,
};
use super::super::descriptor::{ErrorStatus, sha256_hex};
use super::binding::{
    CandidateSqlRow, PreparationReceipt, QualificationManifest, build_candidate_manifest,
    build_candidate_sql_row,
};
use super::files::read_strict_json_in;
use super::host::HostSinks;
use super::input::{
    DRes, DeployEnv, DeployError, DeployStatus, MAX_INTENT_BYTES, MAX_MANIFEST_BYTES,
    PreparationIntent,
};
use super::install_observe::{
    BackupManifest, PreviousBinaryRecord, verify_active_manifest_unchanged,
};
use rustix::fd::OwnedFd;
use std::collections::BTreeMap;

fn check_backup_header(
    bak: &BackupManifest,
    bak_sha: &str,
    receipt: &PreparationReceipt,
) -> DRes<()> {
    if (bak_sha, &bak.qualification_ref, &bak.active_manifest)
        != (
            receipt.backup_manifest_sha256.as_str(),
            &receipt.qualification_ref,
            &receipt.previous_active_manifest,
        )
    {
        return Err(DeployError::refused("backup_manifest_tampered"));
    }
    Ok(())
}

fn verify_backup_blob(
    bak_dir: &OwnedFd,
    leaf: &str,
    exp_sha: &str,
    exp_len: u64,
    ctx: CustodyCtx,
    len_err: String,
    dig_err: String,
) -> DRes<()> {
    let mut pf = open_protected_file_in(bak_dir, leaf, ctx, Some(&[0o400]), exp_len)?;
    if pf.len != exp_len {
        return Err(DeployError::refused(len_err));
    }
    let sha = stream_hash_file(&mut pf, leaf, ctx, false)?;
    if sha != exp_sha {
        return Err(DeployError::refused(dig_err));
    }
    Ok(())
}

fn verify_backup_entry(
    bak_dir: &OwnedFd,
    present: bool,
    leaf: Option<&str>,
    exp_sha: Option<&str>,
    exp_len: Option<u64>,
    ctx: CustodyCtx,
    manifest_entry: bool,
) -> DRes<()> {
    if !present {
        return Ok(());
    }
    let (leaf, exp_sha, exp_len) = match (leaf, exp_sha, exp_len) {
        (Some(l), Some(s), Some(n)) => (l, s, n),
        _ => return Err(DeployError::refused("backup_entry_metadata_incomplete")),
    };
    let (len_err, dig_err) = if manifest_entry {
        (
            "backup_manifest_file_len_mismatch".to_owned(),
            "backup_manifest_file_digest_mismatch".to_owned(),
        )
    } else {
        (
            format!("backup_len_mismatch:{leaf}"),
            format!("backup_digest_mismatch:{leaf}"),
        )
    };
    verify_backup_blob(bak_dir, leaf, exp_sha, exp_len, ctx, len_err, dig_err)
}

fn verify_backup_binaries(
    bak_dir: &OwnedFd,
    binaries: &[PreviousBinaryRecord],
    ctx: CustodyCtx,
) -> DRes<()> {
    for rec in binaries {
        verify_backup_entry(
            bak_dir,
            rec.present,
            rec.backup_leaf.as_deref(),
            rec.sha256.as_deref(),
            rec.size,
            ctx,
            false,
        )?;
    }
    Ok(())
}

fn load_verified_backup_manifest(
    report_dir: &OwnedFd,
    receipt: &PreparationReceipt,
    env: &DeployEnv,
    ctx: CustodyCtx,
) -> DRes<(OwnedFd, BackupManifest)> {
    let bak_dir = open_sub_dir_in(report_dir, b"install-backup", ctx)?;
    let (bak, _, bak_sha): (BackupManifest, _, _) = read_strict_json_in(
        &bak_dir,
        "backup-manifest.json",
        &env.expected_uids,
        &[0o400],
        MAX_INTENT_BYTES,
        DeployStatus::Refused,
    )?;
    check_backup_header(&bak, &bak_sha, receipt)?;
    Ok((bak_dir, bak))
}

pub(super) fn verify_backup_preserved(
    report_dir: &OwnedFd,
    receipt: &PreparationReceipt,
    env: &DeployEnv,
) -> DRes<()> {
    let ctx = CustodyCtx::new(&env.expected_uids, ErrorStatus::Refused);
    let (bak_dir, bak) = load_verified_backup_manifest(report_dir, receipt, env, ctx)?;
    verify_backup_binaries(&bak_dir, &bak.binaries, ctx)?;
    verify_backup_entry(
        &bak_dir,
        bak.active_manifest.present,
        bak.active_manifest.backup_leaf.as_deref(),
        bak.active_manifest.sha256.as_deref(),
        bak.active_manifest.size,
        ctx,
        true,
    )?;
    verify_active_manifest_unchanged(env, &bak.active_manifest, DeployStatus::Refused)
}

fn verify_candidate_manifest(
    report_dir: &OwnedFd,
    intent: &PreparationIntent,
    receipt: &PreparationReceipt,
    installed_hashes: &BTreeMap<String, String>,
    host: &HostSinks,
    env: &DeployEnv,
) -> DRes<(QualificationManifest, String)> {
    let (cand_m, m_raw, m_sha): (QualificationManifest, _, _) = read_strict_json_in(
        report_dir,
        "candidate-manifest.json",
        &env.expected_uids,
        &[0o400],
        MAX_MANIFEST_BYTES,
        DeployStatus::Refused,
    )?;
    let digest_ok = (
        m_raw.len() <= MAX_MANIFEST_BYTES,
        m_sha.as_str(),
        m_sha.as_str(),
    ) == (
        true,
        receipt.candidate_manifest_sha256.as_str(),
        sha256_hex(&m_raw).as_str(),
    );
    if !digest_ok {
        return Err(DeployError::refused("candidate_manifest_digest_mismatch"));
    }
    let expected_m =
        build_candidate_manifest(intent, installed_hashes, host, DeployStatus::Refused)?;
    if cand_m != expected_m {
        return Err(DeployError::refused("candidate_manifest_content_mismatch"));
    }
    Ok((cand_m, m_sha))
}

fn verify_candidate_sql_row(
    report_dir: &OwnedFd,
    receipt: &PreparationReceipt,
    cand_m: &QualificationManifest,
    m_sha: &str,
    env: &DeployEnv,
) -> DRes<()> {
    let (cand_row, _, row_sha): (CandidateSqlRow, _, _) = read_strict_json_in(
        report_dir,
        "candidate-sql-row.json",
        &env.expected_uids,
        &[0o400],
        MAX_MANIFEST_BYTES,
        DeployStatus::Refused,
    )?;
    if (&row_sha, &cand_row)
        != (
            &receipt.candidate_sql_row_sha256,
            &build_candidate_sql_row(cand_m, m_sha),
        )
    {
        return Err(DeployError::refused("candidate_sql_row_mismatch"));
    }
    Ok(())
}

pub(super) fn verify_candidate_files(
    report_dir: &OwnedFd,
    intent: &PreparationIntent,
    receipt: &PreparationReceipt,
    installed_hashes: &BTreeMap<String, String>,
    host: &HostSinks,
    env: &DeployEnv,
) -> DRes<()> {
    let (cand_m, m_sha) =
        verify_candidate_manifest(report_dir, intent, receipt, installed_hashes, host, env)?;
    verify_candidate_sql_row(report_dir, receipt, &cand_m, &m_sha, env)
}
