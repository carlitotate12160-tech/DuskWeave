//! Atomic binary backup, single-owner stage lifecycle, replacement outcome tracking, and journal updates.

use super::super::custody::{CustodyCtx, create_exclusive_dir_in, fsync_dirs};
use super::super::descriptor::{BINARY_MEMBERS, ErrorStatus, PublicReleaseDescriptor};
use super::files::{
    PhaseJournal, ReplaceOutcome, publish_phase_journal, remove_owned_leaf_confirmed,
    replace_staged_leaf_with_outcome, write_exclusive_owned_bytes_in, write_root_json_exclusive,
};
use super::host_pg::check_quiescence;
use super::input::{DRes, DeployEnv, DeployError, DeployStatus};
use super::install_observe::{
    ActiveManifestObs, BackupManifest, PreviousBinaryRecord, open_bin_dir,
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

struct StagedBinary {
    leaf: String,
    stage_leaf: String,
    sha256: String,
    size: u64,
}

struct StageGuard<'a> {
    bin_dir: &'a OwnedFd,
    unpublished: Vec<String>,
}

impl<'a> StageGuard<'a> {
    fn new(bin_dir: &'a OwnedFd) -> Self {
        Self {
            bin_dir,
            unpublished: Vec::with_capacity(BINARY_MEMBERS.len()),
        }
    }

    fn track(&mut self, stage_leaf: String) {
        self.unpublished.push(stage_leaf);
    }

    fn mark_published(&mut self, stage_leaf: &str) {
        self.unpublished.retain(|s| s != stage_leaf);
    }

    fn cleanup_confirmed(&mut self) -> DRes<()> {
        let leaves = std::mem::take(&mut self.unpublished);
        let mut unresolved = Vec::new();
        for leaf in leaves {
            if remove_owned_leaf_confirmed(self.bin_dir, &leaf).is_err() {
                unresolved.push(leaf);
            }
        }
        if !unresolved.is_empty() {
            return Err(DeployError::unknown(format!(
                "stage_cleanup_unresolved:{}",
                unresolved.join(",")
            )));
        }
        Ok(())
    }
}

impl Drop for StageGuard<'_> {
    fn drop(&mut self) {
        let _ = self.cleanup_confirmed();
    }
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
    for rec in old_bins {
        backup_one_binary(bin_dir, &bak_dir, rec, uids)?;
    }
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

fn stage_one_binary(
    pkg_dir: &OwnedFd,
    guard: &mut StageGuard<'_>,
    desc: &PublicReleaseDescriptor,
    name: &str,
    pid: u32,
    uids: &[u32],
) -> DRes<StagedBinary> {
    let m = desc
        .members
        .iter()
        .find(|m| m.path == name)
        .ok_or_else(|| DeployError::refused(format!("descriptor_missing_binary:{name}")))?;
    let stage_leaf = format!(".dw_stage_{name}.{pid}");
    guard.track(stage_leaf.clone());
    let spec = CopySpec {
        src_leaf: name,
        dst_leaf: &stage_leaf,
        expected_sha: &m.sha256,
        expected_len: m.size,
        mode: INSTALLED_MODE,
        verify_elf: true,
        err_status: ErrorStatus::Incomplete,
    };
    stream_copy_verified(pkg_dir, guard.bin_dir, spec, uids)?;
    Ok(StagedBinary {
        leaf: name.to_owned(),
        stage_leaf,
        sha256: m.sha256.clone(),
        size: m.size,
    })
}

fn stage_four_binaries(
    pkg_dir: &OwnedFd,
    guard: &mut StageGuard<'_>,
    desc: &PublicReleaseDescriptor,
    uids: &[u32],
) -> DRes<Vec<StagedBinary>> {
    ensure_no_stale_stage(guard.bin_dir, DeployStatus::Refused)?;
    let mut staged = Vec::with_capacity(BINARY_MEMBERS.len());
    let pid = std::process::id();
    for name in BINARY_MEMBERS {
        staged.push(stage_one_binary(pkg_dir, guard, desc, name, pid, uids)?);
    }
    super::check_test_fail("after_stage_sync")?;
    fsync(guard.bin_dir).map_err(|_| DeployError::incomplete("stage_dir_fsync_failed"))?;
    Ok(staged)
}

fn fail_with_custody(
    report_dir: &OwnedFd,
    guard: &mut StageGuard<'_>,
    journal: &mut PhaseJournal,
    primary_err: DeployError,
    uids: &[u32],
) -> DeployError {
    let clean_err = guard.cleanup_confirmed().err();
    journal.reason = Some(primary_err.reason.clone());
    let journal_err = publish_phase_journal(report_dir, journal, uids).err();
    let tag = match (clean_err.is_some(), journal_err.is_some()) {
        (false, false) => return primary_err,
        (true, true) => "install_stage_and_journal_custody_unresolved",
        (true, false) => "install_stage_disposal_unresolved",
        (false, true) => "phase_journal_custody_unresolved",
    };
    DeployError::unknown(format!("{tag}:{}", primary_err.reason))
}

fn publish_journal_or_unresolved(
    report_dir: &OwnedFd,
    guard: &mut StageGuard<'_>,
    journal: &PhaseJournal,
    uids: &[u32],
) -> DRes<()> {
    let Err(j_err) = publish_phase_journal(report_dir, journal, uids) else {
        return Ok(());
    };
    let clean_err = guard.cleanup_confirmed().err();
    let tag = if clean_err.is_some() {
        "install_stage_and_journal_custody_unresolved"
    } else {
        "phase_journal_custody_unresolved"
    };
    Err(DeployError::unknown(format!("{tag}:{}", j_err.reason)))
}

fn replace_one_staged_binary(
    report_dir: &OwnedFd,
    guard: &mut StageGuard<'_>,
    item: &StagedBinary,
    idx: usize,
    journal: &mut PhaseJournal,
    replaced: &mut Vec<String>,
    uids: &[u32],
) -> DRes<()> {
    let outcome = replace_staged_leaf_with_outcome(
        guard.bin_dir,
        &item.stage_leaf,
        &item.leaf,
        &item.sha256,
        item.size,
        INSTALLED_MODE,
        uids,
    );
    match outcome {
        ReplaceOutcome::NotRenamed(err) => {
            return Err(fail_with_custody(report_dir, guard, journal, err, uids));
        }
        ReplaceOutcome::RenamedPostCheckFailed(err) => {
            guard.mark_published(&item.stage_leaf);
            replaced.push(item.leaf.clone());
            journal.replaced_leaves = replaced.clone();
            return Err(fail_with_custody(report_dir, guard, journal, err, uids));
        }
        ReplaceOutcome::RenamedAndVerified => {
            guard.mark_published(&item.stage_leaf);
            replaced.push(item.leaf.clone());
            journal.replaced_leaves = replaced.clone();
        }
    }
    publish_journal_or_unresolved(report_dir, guard, journal, uids)?;
    if idx == 0
        && let Err(err) = super::check_test_fail("after_first_replace")
    {
        return Err(fail_with_custody(report_dir, guard, journal, err, uids));
    }
    Ok(())
}

fn commit_staged_binaries(
    env: &DeployEnv,
    report_dir: &OwnedFd,
    guard: &mut StageGuard<'_>,
    staged: &[StagedBinary],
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
    publish_journal_or_unresolved(report_dir, guard, &journal, &env.expected_uids)?;
    for (idx, item) in staged.iter().enumerate() {
        replace_one_staged_binary(
            report_dir,
            guard,
            item,
            idx,
            &mut journal,
            &mut replaced,
            &env.expected_uids,
        )?;
    }
    journal.phase = "binaries_installed".to_owned();
    publish_journal_or_unresolved(report_dir, guard, &journal, &env.expected_uids)?;
    Ok(replaced)
}

fn run_stage_and_commit(
    env: &DeployEnv,
    report_dir: &OwnedFd,
    pkg_dir: &OwnedFd,
    guard: &mut StageGuard<'_>,
    inp: &InstallInputs<'_>,
    budget: OperationBudget,
) -> DRes<Vec<String>> {
    let staged = stage_four_binaries(pkg_dir, guard, inp.desc, &env.expected_uids)?;
    check_quiescence(env, false, budget)?;
    verify_active_manifest_unchanged(env, &inp.old_manifest.record, DeployStatus::Refused)?;
    super::check_test_fail("before_first_replace")?;
    commit_staged_binaries(env, report_dir, guard, &staged, inp.qref)
}

fn run_guarded_install(
    env: &DeployEnv,
    report_dir: &OwnedFd,
    pkg_dir: &OwnedFd,
    bin_dir: &OwnedFd,
    inp: &InstallInputs<'_>,
    budget: OperationBudget,
) -> DRes<Vec<String>> {
    let mut guard = StageGuard::new(bin_dir);
    let res = run_stage_and_commit(env, report_dir, pkg_dir, &mut guard, inp, budget);
    let clean_err = guard.cleanup_confirmed().err();
    match (res, clean_err) {
        (Ok(replaced), None) => Ok(replaced),
        (Ok(_), Some(c)) => Err(c),
        (Err(e), None) => Err(e),
        (Err(e), Some(_)) => Err(DeployError::unknown(format!(
            "install_stage_disposal_unresolved:{}",
            e.reason
        ))),
    }
}

pub(super) fn backup_stage_and_install(
    env: &DeployEnv,
    report_dir: &OwnedFd,
    pkg_dir: &OwnedFd,
    inp: &InstallInputs<'_>,
    budget: OperationBudget,
) -> DRes<InstallOutcome> {
    let (bin_dir, _) = open_bin_dir(env, ErrorStatus::Refused)?;
    let (_bak_dir, backup_sha) = create_backup_dir(
        report_dir,
        &bin_dir,
        inp.qref,
        inp.old_bins,
        inp.old_manifest,
        &env.expected_uids,
    )?;
    let replaced = run_guarded_install(env, report_dir, pkg_dir, &bin_dir, inp, budget)?;
    let hashes = verify_installed_binaries(env, inp.desc, DeployStatus::Incomplete)?;
    verify_active_manifest_unchanged(env, &inp.old_manifest.record, DeployStatus::Incomplete)?;
    Ok(InstallOutcome {
        installed_hashes: hashes,
        replaced_leaves: replaced,
        backup_manifest_sha256: backup_sha,
    })
}
