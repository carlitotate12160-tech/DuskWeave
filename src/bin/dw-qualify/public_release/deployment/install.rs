//! Atomic binary backup, staging, installation, and phase journal updates.

use super::super::custody::{CustodyCtx, create_exclusive_dir_in, fsync_dirs};
use super::super::descriptor::{BINARY_MEMBERS, ErrorStatus, PublicReleaseDescriptor};
use super::files::{
    PhaseJournal, publish_phase_journal, remove_if_exists, replace_staged_leaf_and_verify,
    write_exclusive_owned_bytes_in, write_root_json_exclusive,
};
use super::host_pg::check_quiescence;
use super::input::{DRes, DeployEnv, DeployError, DeployStatus};
use super::install_observe::{
    ActiveManifestObs, ActiveManifestRecord, BackupManifest, PreviousBinaryRecord, open_bin_dir,
    verify_active_manifest_unchanged,
};
pub(super) use super::install_verify::verify_installed_binaries;
use super::install_verify::{CopySpec, ensure_no_stale_stage, stream_copy_verified};
use super::process::OperationBudget;
use rustix::fd::OwnedFd;
use rustix::fs::fsync;
use serde::Serialize;
use std::collections::BTreeMap;

const INSTALLED_MODE: u32 = 0o555;

#[derive(Debug, Clone, Serialize)]
pub(super) struct InstallOutcome {
    pub installed_hashes: BTreeMap<String, String>,
    pub replaced_leaves: Vec<String>,
    pub backup_manifest_sha256: String,
}

pub(super) struct InstallInputs<'a> {
    pub qref: &'a str,
    pub desc: &'a PublicReleaseDescriptor,
    pub old_bins: &'a [PreviousBinaryRecord],
    pub old_manifest: &'a ActiveManifestObs,
}

fn backup_one_binary(
    bin_dir: &OwnedFd,
    bak_dir: &OwnedFd,
    rec: &PreviousBinaryRecord,
    uids: &[u32],
) -> DRes<()> {
    if !rec.present {
        return Ok(());
    }
    let (Some(sha), Some(len), Some(leaf)) =
        (rec.sha256.as_deref(), rec.size, rec.backup_leaf.as_deref())
    else {
        return Err(DeployError::incomplete("backup_binary_metadata_incomplete"));
    };
    stream_copy_verified(
        bin_dir,
        bak_dir,
        CopySpec {
            src_leaf: &rec.name,
            dst_leaf: leaf,
            expected_sha: sha,
            expected_len: len,
            mode: 0o400,
            verify_elf: false,
            err_status: ErrorStatus::Incomplete,
        },
        uids,
    )
}

fn backup_old_binaries(
    bin_dir: &OwnedFd,
    bak_dir: &OwnedFd,
    old_bins: &[PreviousBinaryRecord],
    uids: &[u32],
) -> DRes<()> {
    for rec in old_bins {
        backup_one_binary(bin_dir, bak_dir, rec, uids)?;
    }
    Ok(())
}

fn backup_active_manifest_blob(
    bak_dir: &OwnedFd,
    old_manifest: &ActiveManifestObs,
    uids: &[u32],
) -> DRes<()> {
    if !old_manifest.record.present {
        return Ok(());
    }
    let (Some(raw), Some(leaf)) = (
        old_manifest.raw_bytes.as_deref(),
        old_manifest.record.backup_leaf.as_deref(),
    ) else {
        return Err(DeployError::incomplete(
            "backup_manifest_metadata_incomplete",
        ));
    };
    let owner = (
        rustix::process::geteuid().as_raw(),
        rustix::process::getegid().as_raw(),
    );
    write_exclusive_owned_bytes_in(bak_dir, leaf, raw, 0o400, owner, uids)?;
    Ok(())
}

fn create_backup_dir(
    report_dir: &OwnedFd,
    bin_dir: &OwnedFd,
    qref: &str,
    old_bins: &[PreviousBinaryRecord],
    old_manifest: &ActiveManifestObs,
    uids: &[u32],
) -> DRes<(OwnedFd, String)> {
    let ctx = CustodyCtx::new(uids, ErrorStatus::Refused);
    let bak_dir = create_exclusive_dir_in(report_dir, "install-backup", 0o700, ctx)?;
    backup_old_binaries(bin_dir, &bak_dir, old_bins, uids)?;
    backup_active_manifest_blob(&bak_dir, old_manifest, uids)?;
    let manifest = BackupManifest {
        qualification_ref: qref.to_owned(),
        binaries: old_bins.to_vec(),
        active_manifest: old_manifest.record.clone(),
    };
    let (sha, _) =
        write_root_json_exclusive(&bak_dir, "backup-manifest.json", &manifest, 0o400, uids)?;
    fsync_dirs(&[&bak_dir, report_dir])?;
    Ok((bak_dir, sha))
}

fn cleanup_stage_leaves(bin_dir: &OwnedFd, staged: &[(String, String, String, u64)]) {
    for (_, sl, _, _) in staged {
        remove_if_exists(bin_dir, sl);
    }
}

fn stage_one_binary(
    pkg_dir: &OwnedFd,
    bin_dir: &OwnedFd,
    desc: &PublicReleaseDescriptor,
    name: &str,
    pid: u32,
    staged: &[(String, String, String, u64)],
    uids: &[u32],
) -> DRes<(String, String, String, u64)> {
    let m = desc
        .members
        .iter()
        .find(|m| m.path == name)
        .ok_or_else(|| DeployError::refused(format!("descriptor_missing_binary:{name}")))?;
    let stage_leaf = format!(".dw_stage_{name}.{pid}");
    let spec = CopySpec {
        src_leaf: name,
        dst_leaf: &stage_leaf,
        expected_sha: &m.sha256,
        expected_len: m.size,
        mode: INSTALLED_MODE,
        verify_elf: true,
        err_status: ErrorStatus::Incomplete,
    };
    if let Err(err) = stream_copy_verified(pkg_dir, bin_dir, spec, uids) {
        cleanup_stage_leaves(bin_dir, staged);
        remove_if_exists(bin_dir, &stage_leaf);
        return Err(err);
    }
    Ok((name.to_owned(), stage_leaf, m.sha256.clone(), m.size))
}

fn stage_four_binaries(
    pkg_dir: &OwnedFd,
    bin_dir: &OwnedFd,
    desc: &PublicReleaseDescriptor,
    uids: &[u32],
) -> DRes<Vec<(String, String, String, u64)>> {
    ensure_no_stale_stage(bin_dir, DeployStatus::Refused)?;
    let mut staged: Vec<(String, String, String, u64)> = Vec::with_capacity(BINARY_MEMBERS.len());
    let pid = std::process::id();
    for name in BINARY_MEMBERS {
        staged.push(stage_one_binary(
            pkg_dir, bin_dir, desc, name, pid, &staged, uids,
        )?);
    }
    fsync(bin_dir).map_err(|_| DeployError::incomplete("stage_dir_fsync_failed"))?;
    Ok(staged)
}

fn check_pre_replace_state(
    env: &DeployEnv,
    old_manifest: &ActiveManifestRecord,
    budget: OperationBudget,
) -> DRes<()> {
    check_quiescence(env, false, budget)?;
    verify_active_manifest_unchanged(env, old_manifest, DeployStatus::Refused)?;
    super::check_test_fail("before_first_replace")
}

fn run_pre_replace_guards(
    env: &DeployEnv,
    bin_dir: &OwnedFd,
    staged: &[(String, String, String, u64)],
    old_manifest: &ActiveManifestRecord,
    budget: OperationBudget,
) -> DRes<()> {
    if let Err(e) = check_pre_replace_state(env, old_manifest, budget) {
        cleanup_stage_leaves(bin_dir, staged);
        return Err(e);
    }
    Ok(())
}

fn abort_install_with_journal(
    report_dir: &OwnedFd,
    bin_dir: &OwnedFd,
    staged: &[(String, String, String, u64)],
    journal: &mut PhaseJournal,
    err: DeployError,
    uids: &[u32],
) -> DRes<()> {
    cleanup_stage_leaves(bin_dir, staged);
    journal.reason = Some(err.reason.clone());
    let _ = publish_phase_journal(report_dir, journal, uids);
    Err(err)
}

fn replace_one_staged_binary(
    report_dir: &OwnedFd,
    bin_dir: &OwnedFd,
    staged: &[(String, String, String, u64)],
    idx: usize,
    journal: &mut PhaseJournal,
    replaced: &mut Vec<String>,
    uids: &[u32],
) -> DRes<()> {
    let (leaf, stage_leaf, sha, size) = &staged[idx];
    if let Err(err) =
        replace_staged_leaf_and_verify(bin_dir, stage_leaf, leaf, sha, *size, INSTALLED_MODE, uids)
    {
        return abort_install_with_journal(report_dir, bin_dir, staged, journal, err, uids);
    }
    replaced.push(leaf.clone());
    journal.replaced_leaves = replaced.clone();
    publish_phase_journal(report_dir, journal, uids)?;
    if idx == 0
        && let Err(err) = super::check_test_fail("after_first_replace")
    {
        return abort_install_with_journal(report_dir, bin_dir, staged, journal, err, uids);
    }
    Ok(())
}

fn commit_staged_binaries(
    env: &DeployEnv,
    report_dir: &OwnedFd,
    bin_dir: &OwnedFd,
    staged: &[(String, String, String, u64)],
    qref: &str,
) -> DRes<Vec<String>> {
    let mut replaced = Vec::new();
    let mut journal = PhaseJournal {
        qualification_ref: qref.to_owned(),
        phase: "install_commit_started".to_owned(),
        status: "INCOMPLETE".to_owned(),
        replaced_leaves: Vec::new(),
        database_custody_written: false,
        reason: None,
    };
    publish_phase_journal(report_dir, &journal, &env.expected_uids)?;
    for idx in 0..staged.len() {
        replace_one_staged_binary(
            report_dir,
            bin_dir,
            staged,
            idx,
            &mut journal,
            &mut replaced,
            &env.expected_uids,
        )?;
    }
    journal.phase = "binaries_installed".to_owned();
    publish_phase_journal(report_dir, &journal, &env.expected_uids)?;
    Ok(replaced)
}

fn verify_post_install(
    env: &DeployEnv,
    desc: &PublicReleaseDescriptor,
    old_manifest: &ActiveManifestRecord,
) -> DRes<BTreeMap<String, String>> {
    let hashes = verify_installed_binaries(env, desc, DeployStatus::Incomplete)?;
    verify_active_manifest_unchanged(env, old_manifest, DeployStatus::Incomplete)?;
    Ok(hashes)
}

pub(super) fn backup_stage_and_install(
    env: &DeployEnv,
    report_dir: &OwnedFd,
    pkg_dir: &OwnedFd,
    inp: &InstallInputs<'_>,
    budget: OperationBudget,
) -> DRes<InstallOutcome> {
    let (qref, desc, old_bins, old_manifest) = (inp.qref, inp.desc, inp.old_bins, inp.old_manifest);
    let (bin_dir, _) = open_bin_dir(env, ErrorStatus::Refused)?;
    let (_bak_dir, backup_sha) = create_backup_dir(
        report_dir,
        &bin_dir,
        qref,
        old_bins,
        old_manifest,
        &env.expected_uids,
    )?;
    let staged = stage_four_binaries(pkg_dir, &bin_dir, desc, &env.expected_uids)?;
    run_pre_replace_guards(env, &bin_dir, &staged, &old_manifest.record, budget)?;
    let replaced = commit_staged_binaries(env, report_dir, &bin_dir, &staged, qref)?;
    let hashes = verify_post_install(env, desc, &old_manifest.record)?;
    Ok(InstallOutcome {
        installed_hashes: hashes,
        replaced_leaves: replaced,
        backup_manifest_sha256: backup_sha,
    })
}
