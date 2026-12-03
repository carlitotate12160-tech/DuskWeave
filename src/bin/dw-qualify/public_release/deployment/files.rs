//! Deployment-exclusive operation locks, staging/backup/journal, and owned credential files.

use super::super::custody::{
    CustodyCtx, open_dir_nofollow, open_protected_file_in, read_protected_file_bytes,
    stream_hash_file, validate_file_stat,
};
use super::super::descriptor::{ErrorStatus, sha256_hex};
use super::input::{DRes, DeployEnv, DeployError, DeployStatus, os_random_hex};
use rustix::fd::{AsFd, OwnedFd};
use rustix::fs::{
    AtFlags, FlockOperation, Mode, OFlags, ResolveFlags, fchmod, fchown, flock, fstat, fsync,
    openat2, renameat, statat, unlinkat,
};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::Write;
use std::path::Path;

const NO_SYM: ResolveFlags = ResolveFlags::BENEATH.union(ResolveFlags::NO_SYMLINKS);

pub(super) struct OperationLock {
    _fd: OwnedFd,
}

pub(super) enum ReplaceOutcome {
    RenamedAndVerified,
    NotRenamed(DeployError),
    RenamedPostCheckFailed(DeployError),
}

fn split_parent_leaf<'a>(path: &'a Path, tag: &str) -> DRes<(&'a Path, &'a str)> {
    let parent = path
        .parent()
        .ok_or_else(|| DeployError::refused(format!("{tag}_missing_parent")))?;
    let leaf = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| DeployError::refused(format!("{tag}_invalid_leaf")))?;
    Ok((parent, leaf))
}

fn open_and_lock(
    parent_fd: &OwnedFd,
    leaf: &str,
    flags: OFlags,
    mode: Mode,
    uids: &[u32],
    missing_tag: &str,
) -> DRes<OperationLock> {
    let fd = openat2(parent_fd, leaf.as_bytes(), flags, mode, NO_SYM).map_err(|e| {
        if e == Errno::NOENT {
            DeployError::refused(missing_tag)
        } else {
            DeployError::refused("operation_lock_open_failed")
        }
    })?;
    let st = fstat(&fd).map_err(|_| DeployError::refused("operation_lock_stat_failed"))?;
    let ctx = CustodyCtx::new(uids, ErrorStatus::Refused);
    validate_file_stat(&st, leaf, ctx, Some(&[0o600, 0o400]), 4096)?;
    flock(&fd, FlockOperation::NonBlockingLockExclusive)
        .map_err(|_| DeployError::refused("operation_lock_busy"))?;
    Ok(OperationLock { _fd: fd })
}

pub(super) fn acquire_prepare_lock(env: &DeployEnv) -> DRes<OperationLock> {
    let (parent, leaf) = split_parent_leaf(&env.lock_path, "lock")?;
    let parent_fd = open_dir_nofollow(parent, &env.expected_uids, &env.stop_at)?;
    let flags = OFlags::RDWR | OFlags::CREATE | OFlags::CLOEXEC;
    open_and_lock(
        &parent_fd,
        leaf,
        flags,
        Mode::from_bits_truncate(0o600),
        &env.expected_uids,
        "operation_lock_missing",
    )
}

pub(super) fn open_existing_reconcile_lock(env: &DeployEnv) -> DRes<OperationLock> {
    let (parent, leaf) = split_parent_leaf(&env.lock_path, "lock")?;
    let parent_fd = open_dir_nofollow(parent, &env.expected_uids, &env.stop_at)?;
    let flags = OFlags::RDWR | OFlags::CLOEXEC;
    open_and_lock(
        &parent_fd,
        leaf,
        flags,
        Mode::empty(),
        &env.expected_uids,
        "operation_lock_missing",
    )
}

pub(super) fn write_exclusive_owned_bytes_in(
    dir: &OwnedFd,
    leaf: &str,
    data: &[u8],
    mode: u32,
    owner: (u32, u32),
    verify_uids: &[u32],
) -> DRes<String> {
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
    let fd = openat2(
        dir,
        leaf.as_bytes(),
        flags,
        Mode::from_bits_truncate(0o400),
        NO_SYM,
    )
    .map_err(|e| {
        let tag = if e == Errno::EXIST {
            "destination_collision"
        } else {
            "exclusive_create_failed"
        };
        DeployError::incomplete(format!("{tag}:{leaf}"))
    })?;
    let mut file = File::from(fd);
    file.write_all(data)
        .map_err(|_| DeployError::incomplete(format!("custody_write_failed:{leaf}")))?;
    fchown(
        file.as_fd(),
        Some(rustix::fs::Uid::from_raw(owner.0)),
        Some(rustix::fs::Gid::from_raw(owner.1)),
    )
    .map_err(|_| DeployError::incomplete(format!("custody_chown_failed:{leaf}")))?;
    fchmod(file.as_fd(), Mode::from_bits_truncate(mode))
        .map_err(|_| DeployError::incomplete(format!("custody_chmod_failed:{leaf}")))?;
    fsync(file.as_fd())
        .map_err(|_| DeployError::incomplete(format!("custody_fsync_failed:{leaf}")))?;
    drop(file);
    verify_readback_owned(dir, leaf, data, mode, owner, verify_uids)
}

fn check_written_owner_size(
    pf: &super::super::custody::ProtectedFile,
    leaf: &str,
    expected_len: u64,
    owner: (u32, u32),
) -> DRes<()> {
    let st = fstat(pf.file.as_fd())
        .map_err(|_| DeployError::incomplete(format!("protected_stat_failed:{leaf}")))?;
    if (pf.snap.uid, pf.len, st.st_gid) != (owner.0, expected_len, owner.1) {
        return Err(DeployError::incomplete(format!(
            "written_owner_or_size_mismatch:{leaf}"
        )));
    }
    Ok(())
}

fn static_mode_slice(mode: u32) -> DRes<&'static [u32]> {
    match mode {
        0o400 => Ok(&[0o400]),
        0o444 => Ok(&[0o444]),
        0o555 => Ok(&[0o555]),
        _ => Err(DeployError::incomplete("unsupported_file_mode")),
    }
}

fn verify_readback_owned(
    dir: &OwnedFd,
    leaf: &str,
    expected: &[u8],
    mode: u32,
    owner: (u32, u32),
    verify_uids: &[u32],
) -> DRes<String> {
    let ctx = CustodyCtx::new(verify_uids, ErrorStatus::Incomplete);
    let mut pf = open_protected_file_in(
        dir,
        leaf,
        ctx,
        Some(static_mode_slice(mode)?),
        expected.len() as u64,
    )?;
    check_written_owner_size(&pf, leaf, expected.len() as u64, owner)?;
    let rb_sha = stream_hash_file(&mut pf, leaf, ctx, false)?;
    let exp_sha = sha256_hex(expected);
    if rb_sha != exp_sha {
        return Err(DeployError::incomplete(format!(
            "written_digest_mismatch:{leaf}"
        )));
    }
    fsync(dir).map_err(|_| DeployError::incomplete("custody_dir_fsync_failed"))?;
    Ok(exp_sha)
}

fn verify_replaced_leaf(
    dir: &OwnedFd,
    target_leaf: &str,
    expected_sha: &str,
    expected_len: u64,
    mode: u32,
    uids: &[u32],
) -> DRes<()> {
    let ctx = CustodyCtx::new(uids, ErrorStatus::Incomplete);
    let mut pf = open_protected_file_in(
        dir,
        target_leaf,
        ctx,
        Some(static_mode_slice(mode)?),
        expected_len,
    )?;
    let sha = stream_hash_file(&mut pf, target_leaf, ctx, true)?;
    if pf.len != expected_len || sha != expected_sha {
        return Err(DeployError::incomplete(format!(
            "installed_digest_mismatch:{target_leaf}"
        )));
    }
    Ok(())
}

pub(super) fn replace_staged_leaf_with_outcome(
    dir: &OwnedFd,
    stage_leaf: &str,
    target_leaf: &str,
    expected_sha: &str,
    expected_len: u64,
    mode: u32,
    uids: &[u32],
) -> ReplaceOutcome {
    if renameat(dir, stage_leaf.as_bytes(), dir, target_leaf.as_bytes()).is_err() {
        return ReplaceOutcome::NotRenamed(DeployError::incomplete(format!(
            "atomic_replace_failed:{target_leaf}"
        )));
    }
    if let Err(err) = super::check_test_fail("after_rename_before_verify") {
        return ReplaceOutcome::RenamedPostCheckFailed(err);
    }
    if fsync(dir).is_err() {
        return ReplaceOutcome::RenamedPostCheckFailed(DeployError::incomplete(
            "install_dir_fsync_failed",
        ));
    }
    match verify_replaced_leaf(dir, target_leaf, expected_sha, expected_len, mode, uids) {
        Ok(()) => ReplaceOutcome::RenamedAndVerified,
        Err(err) => ReplaceOutcome::RenamedPostCheckFailed(err),
    }
}

pub(super) fn remove_owned_leaf_confirmed(dir: &OwnedFd, leaf: &str) -> DRes<()> {
    match unlinkat(dir, leaf.as_bytes(), AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => {}
        Err(_) => {
            return Err(DeployError::unknown(format!(
                "owned_leaf_unlink_unresolved:{leaf}"
            )));
        }
    }
    match statat(dir, leaf.as_bytes(), AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => Ok(()),
        _ => Err(DeployError::unknown(format!(
            "owned_leaf_disposal_unresolved:{leaf}"
        ))),
    }
}

pub(super) fn write_root_json_exclusive<T: Serialize>(
    dir: &OwnedFd,
    leaf: &str,
    value: &T,
    mode: u32,
    uids: &[u32],
) -> DRes<(String, Vec<u8>)> {
    let mut raw = serde_json::to_vec_pretty(value)
        .map_err(|_| DeployError::incomplete(format!("json_serialize_failed:{leaf}")))?;
    raw.push(b'\n');
    let owner = (
        rustix::process::geteuid().as_raw(),
        rustix::process::getegid().as_raw(),
    );
    let sha = write_exclusive_owned_bytes_in(dir, leaf, &raw, mode, owner, uids)?;
    Ok((sha, raw))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct PhaseJournal {
    pub qualification_ref: String,
    pub phase: String,
    pub status: String,
    pub replaced_leaves: Vec<String>,
    pub database_custody_written: bool,
    pub reason: Option<String>,
}

fn check_journal_test_fault(journal: &PhaseJournal) -> DRes<()> {
    if journal.phase == "prepared_unapplied" {
        super::check_test_fail("publish_terminal_journal")
    } else if !journal.replaced_leaves.is_empty() {
        super::check_test_fail("publish_install_journal")
    } else {
        Ok(())
    }
}

fn commit_journal_stage(report_dir: &OwnedFd, tmp: &str) -> DRes<()> {
    if renameat(
        report_dir,
        tmp.as_bytes(),
        report_dir,
        &b"phase-journal.json"[..],
    )
    .is_err()
    {
        let _ = remove_owned_leaf_confirmed(report_dir, tmp);
        return Err(DeployError::unknown("phase_journal_rename_failed"));
    }
    fsync(report_dir).map_err(|_| DeployError::unknown("phase_journal_dir_fsync_failed"))
}

pub(super) fn publish_phase_journal(
    report_dir: &OwnedFd,
    journal: &PhaseJournal,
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
    let tmp = format!(
        ".phase-journal.stage.{}.{}",
        std::process::id(),
        os_random_hex(4)?
    );
    if let Err(err) = write_exclusive_owned_bytes_in(report_dir, &tmp, &raw, 0o400, owner, uids) {
        let _ = remove_owned_leaf_confirmed(report_dir, &tmp);
        return Err(err);
    }
    commit_journal_stage(report_dir, &tmp)
}

pub(super) fn read_strict_json_in<T: for<'de> Deserialize<'de>>(
    dir: &OwnedFd,
    leaf: &str,
    uids: &[u32],
    modes: &'static [u32],
    max_bytes: usize,
    err_status: DeployStatus,
) -> DRes<(T, Vec<u8>, String)> {
    let e_status = match err_status {
        DeployStatus::Incomplete => ErrorStatus::Incomplete,
        _ => ErrorStatus::Refused,
    };
    let ctx = CustodyCtx::new(uids, e_status);
    let raw = read_protected_file_bytes(dir, leaf, ctx, Some(modes), max_bytes)
        .map_err(|e| DeployError::at(err_status, e.reason))?;
    let sha = sha256_hex(&raw);
    let text = std::str::from_utf8(&raw)
        .map_err(|_| DeployError::at(err_status, format!("non_utf8_json:{leaf}")))?;
    let parsed: T = serde_json::from_str(text)
        .map_err(|_| DeployError::at(err_status, format!("malformed_json:{leaf}")))?;
    Ok((parsed, raw, sha))
}

pub(super) fn read_protected_path_bytes(
    path: &Path,
    uids: &[u32],
    stop_at: &Path,
    modes: Option<&'static [u32]>,
    max: usize,
    status: ErrorStatus,
) -> DRes<Vec<u8>> {
    let (parent, leaf) = split_parent_leaf(path, "protected_path")?;
    let dir_fd = open_dir_nofollow(parent, uids, stop_at)?;
    let ctx = CustodyCtx::new(uids, status);
    Ok(read_protected_file_bytes(&dir_fd, leaf, ctx, modes, max)?)
}
