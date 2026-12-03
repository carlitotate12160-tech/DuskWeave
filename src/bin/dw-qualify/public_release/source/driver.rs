//! Bounded provenance and executable-custody verification for the executing operator.

use super::super::custody::{
    CustodyCtx, open_dir_nofollow, open_protected_file_in, stream_hash_file,
};
use super::super::descriptor::{
    ErrorStatus, MAX_MEMBER_BYTES, RELEASE_BASELINE_COMMIT, RELEASE_BASELINE_TREE, ReleaseError,
    is_hex_lower,
};
use super::process::{GIT_TIMEOUT, run_git_text};
use super::{
    check_ancestry_exit, check_cargo_dir_policy, check_clean_git_worktree, check_no_root_build_rs,
    check_pin_pair, rev_parse_hex40,
};
use rustix::fs::fstat;
use std::fs::File;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy)]
pub(in super::super) struct OperatorPins<'a> {
    pub operator_commit: &'a str,
    pub operator_tree: &'a str,
    pub operator_sha256: &'a str,
}

fn validate_operator_pins(pins: &OperatorPins<'_>) -> Result<(), ReleaseError> {
    if !is_hex_lower(pins.operator_commit, 40) {
        return Err(ReleaseError::refused("operator_commit_invalid"));
    }
    if !is_hex_lower(pins.operator_tree, 40) {
        return Err(ReleaseError::refused("operator_tree_invalid"));
    }
    if !is_hex_lower(pins.operator_sha256, 64) {
        return Err(ReleaseError::refused("operator_sha256_invalid"));
    }
    if pins.operator_commit == pins.operator_tree {
        return Err(ReleaseError::refused("operator_commit_tree_swap"));
    }
    if pins.operator_commit == RELEASE_BASELINE_COMMIT
        || pins.operator_tree == RELEASE_BASELINE_TREE
    {
        return Err(ReleaseError::refused("operator_baseline_identity_reused"));
    }
    Ok(())
}

fn resolve_operator_exe_path(exe_override: Option<&Path>) -> Result<(PathBuf, bool), ReleaseError> {
    if let Some(p) = exe_override {
        return Ok((p.to_path_buf(), false));
    }
    let resolved = std::fs::read_link("/proc/self/exe")
        .map_err(|_| ReleaseError::refused("operator_exe_readlink_failed"))?;
    let text = resolved
        .to_str()
        .ok_or_else(|| ReleaseError::refused("operator_exe_path_invalid"))?;
    if text.ends_with(" (deleted)") {
        return Err(ReleaseError::refused("operator_exe_deleted"));
    }
    Ok((resolved, true))
}

fn verify_self_identity_match(file: &File) -> Result<(), ReleaseError> {
    let self_file = File::open("/proc/self/exe")
        .map_err(|_| ReleaseError::refused("operator_exe_open_failed"))?;
    let st_self =
        fstat(&self_file).map_err(|_| ReleaseError::refused("operator_exe_stat_failed"))?;
    let st_disk = fstat(file).map_err(|_| ReleaseError::refused("operator_exe_stat_failed"))?;
    if (st_self.st_dev, st_self.st_ino) != (st_disk.st_dev, st_disk.st_ino) {
        return Err(ReleaseError::refused("operator_exe_identity_changed"));
    }
    Ok(())
}

fn open_operator_exe(
    exe_override: Option<&Path>,
    expected_uids: &[u32],
    stop_at: &Path,
) -> Result<(super::super::custody::ProtectedFile, String, bool), ReleaseError> {
    const ALLOWED_MODES: [u32; 4] = [0o555, 0o500, 0o755, 0o700];
    let (exe_path, check_self) = resolve_operator_exe_path(exe_override)?;
    let parent = exe_path
        .parent()
        .ok_or_else(|| ReleaseError::refused("operator_exe_missing_parent"))?;
    let leaf = exe_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| ReleaseError::refused("operator_exe_name_invalid"))?;
    let parent_fd = open_dir_nofollow(parent, expected_uids, stop_at)?;
    let ctx = CustodyCtx::new(expected_uids, ErrorStatus::Refused);
    let pf = open_protected_file_in(
        &parent_fd,
        leaf,
        ctx,
        Some(&ALLOWED_MODES),
        MAX_MEMBER_BYTES,
    )?;
    Ok((pf, leaf.to_owned(), check_self))
}

fn verify_operator_binary(
    exe_override: Option<&Path>,
    expected_sha256: &str,
    expected_uids: &[u32],
    stop_at: &Path,
) -> Result<(), ReleaseError> {
    let (mut pf, leaf, check_self) = open_operator_exe(exe_override, expected_uids, stop_at)?;
    if check_self {
        verify_self_identity_match(&pf.file)?;
    }
    let ctx = CustodyCtx::new(expected_uids, ErrorStatus::Refused);
    let sha = stream_hash_file(&mut pf, &leaf, ctx, false)?;
    if sha != expected_sha256 {
        return Err(ReleaseError::refused("operator_sha256_mismatch"));
    }
    Ok(())
}

fn verify_same_dir_inode(
    src_fd: &rustix::fd::OwnedFd,
    toplevel: &Path,
    expected_uids: &[u32],
    stop_at: &Path,
) -> Result<(), ReleaseError> {
    let top_fd = open_dir_nofollow(toplevel, expected_uids, stop_at)?;
    let st_src = fstat(src_fd).map_err(|_| ReleaseError::refused("operator_source_stat_failed"))?;
    let st_top =
        fstat(&top_fd).map_err(|_| ReleaseError::refused("operator_source_stat_failed"))?;
    if (st_src.st_dev, st_src.st_ino) != (st_top.st_dev, st_top.st_ino) {
        return Err(ReleaseError::refused("operator_source_not_git_root"));
    }
    Ok(())
}

fn verify_operator_git_root(
    source_root: &Path,
    src_fd: &rustix::fd::OwnedFd,
    expected_uids: &[u32],
    stop_at: &Path,
) -> Result<(), ReleaseError> {
    if run_git_text(source_root, &["rev-parse", "--is-inside-work-tree"])?.trim() != "true" {
        return Err(ReleaseError::refused("operator_source_not_git_worktree"));
    }
    let toplevel_raw = run_git_text(source_root, &["rev-parse", "--show-toplevel"])?;
    let toplevel = Path::new(toplevel_raw.trim());
    if toplevel != source_root {
        return Err(ReleaseError::refused("operator_source_not_git_root"));
    }
    verify_same_dir_inode(src_fd, toplevel, expected_uids, stop_at)
}

fn verify_operator_head_and_tree(
    source_root: &Path,
    pins: &OperatorPins<'_>,
) -> Result<String, ReleaseError> {
    let head = rev_parse_hex40(source_root, "HEAD")?;
    let tree = rev_parse_hex40(source_root, &format!("{head}^{{tree}}"))?;
    check_pin_pair(&head, pins.operator_commit, "operator_commit_mismatch")?;
    check_pin_pair(&tree, pins.operator_tree, "operator_tree_mismatch")?;
    Ok(head)
}

fn verify_operator_git_pins(
    source_root: &Path,
    src_fd: &rustix::fd::OwnedFd,
    pins: &OperatorPins<'_>,
    expected_uids: &[u32],
    baseline_commit: Option<&str>,
) -> Result<(), ReleaseError> {
    let head = verify_operator_head_and_tree(source_root, pins)?;
    if let Some(base) = baseline_commit {
        check_ancestry_exit(source_root, base, &head, GIT_TIMEOUT)?;
    }
    check_cargo_dir_policy(source_root, src_fd, &head, expected_uids)
}

pub(in super::super) fn verify_operator_source(
    source_root: &Path,
    pins: &OperatorPins<'_>,
    expected_uids: &[u32],
    exe_uids: &[u32],
    stop_at: &Path,
    baseline_commit: Option<&str>,
    exe_override: Option<&Path>,
) -> Result<(), ReleaseError> {
    validate_operator_pins(pins)?;
    let src_fd = open_dir_nofollow(source_root, expected_uids, stop_at)?;
    verify_operator_git_root(source_root, &src_fd, expected_uids, stop_at)?;
    check_no_root_build_rs(&src_fd)?;
    verify_operator_git_pins(source_root, &src_fd, pins, expected_uids, baseline_commit)?;
    check_clean_git_worktree(source_root)?;
    verify_operator_binary(exe_override, pins.operator_sha256, exe_uids, stop_at)
}
