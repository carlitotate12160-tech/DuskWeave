//! Exclusive staged PhaseJournal publication, creation-proven stage cleanup, and rename failure custody.

use super::super::input::{DRes, DeployError, os_random_hex};
use super::{
    create_exclusive_owned_stage, finalize_exclusive_owned_file, remove_owned_leaf_confirmed,
};
use rustix::fd::OwnedFd;
use rustix::fs::{fsync, renameat};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct PhaseJournal {
    pub qualification_ref: String,
    pub phase: String,
    pub status: String,
    pub replaced_leaves: Vec<String>,
    pub database_custody_written: bool,
    pub reason: Option<String>,
}

fn is_terminal_success_journal(journal: &PhaseJournal) -> bool {
    journal.phase == "prepared_unapplied"
        && journal.status == "PREPARED_UNAPPLIED"
        && journal.reason.is_none()
}

fn check_journal_test_fault(journal: &PhaseJournal) -> DRes<()> {
    if journal.phase == "prepared_unapplied" {
        super::super::check_test_fail("publish_terminal_journal")
    } else if !journal.replaced_leaves.is_empty() {
        super::super::check_test_fail("publish_install_journal")
    } else {
        Ok(())
    }
}

fn dispose_acquired_stage_or_unresolved(
    report_dir: &OwnedFd,
    stage_leaf: &str,
    primary_err: DeployError,
    unresolved_prefix: &str,
) -> DeployError {
    if remove_owned_leaf_confirmed(report_dir, stage_leaf).is_err() {
        return DeployError::unknown(format!("{unresolved_prefix}:{}", primary_err.reason));
    }
    primary_err
}

fn commit_journal_stage(report_dir: &OwnedFd, tmp: &str, terminal_success: bool) -> DRes<()> {
    let rename_err =
        super::super::check_test_unknown("phase_journal_rename_fault").and_then(|()| {
            renameat(
                report_dir,
                tmp.as_bytes(),
                report_dir,
                &b"phase-journal.json"[..],
            )
            .map_err(|_| DeployError::unknown("phase_journal_rename_failed"))
        });
    if rename_err.is_err() {
        let base_err = DeployError::unknown("phase_journal_rename_failed");
        return Err(dispose_acquired_stage_or_unresolved(
            report_dir,
            tmp,
            base_err,
            "phase_journal_rename_and_disposal_unresolved",
        ));
    }
    if terminal_success {
        super::super::check_test_unknown("terminal_journal_post_rename_sync_fault")?;
    }
    fsync(report_dir).map_err(|_| DeployError::unknown("phase_journal_dir_fsync_failed"))
}

#[cfg(test)]
pub(in super::super) fn publish_phase_journal_with_stage(
    report_dir: &OwnedFd,
    journal: &PhaseJournal,
    stage_leaf: &str,
    uids: &[u32],
) -> DRes<()> {
    publish_phase_journal_at_leaf(report_dir, journal, stage_leaf, uids)
}

fn publish_phase_journal_at_leaf(
    report_dir: &OwnedFd,
    journal: &PhaseJournal,
    stage_leaf: &str,
    uids: &[u32],
) -> DRes<()> {
    check_journal_test_fault(journal)?;
    let mut raw = serde_json::to_vec_pretty(journal)
        .map_err(|_| DeployError::incomplete("phase_journal_serialize_failed"))?;
    raw.push(b'\n');
    let owner = (
        rustix::process::geteuid().as_raw(),
        rustix::process::getegid().as_raw(),
    );
    // Only unlink `stage_leaf` after exclusive CREATE|EXCL acquisition succeeds.
    let file = create_exclusive_owned_stage(report_dir, stage_leaf)?;
    if let Err(err) =
        finalize_exclusive_owned_file(report_dir, stage_leaf, file, &raw, 0o400, owner, uids)
    {
        return Err(dispose_acquired_stage_or_unresolved(
            report_dir,
            stage_leaf,
            err,
            "phase_journal_stage_disposal_unresolved",
        ));
    }
    commit_journal_stage(report_dir, stage_leaf, is_terminal_success_journal(journal))
}

pub(in super::super) fn publish_phase_journal(
    report_dir: &OwnedFd,
    journal: &PhaseJournal,
    uids: &[u32],
) -> DRes<()> {
    let tmp = format!(
        ".phase-journal.stage.{}.{}",
        std::process::id(),
        os_random_hex(4)?
    );
    publish_phase_journal_at_leaf(report_dir, journal, &tmp, uids)
}
