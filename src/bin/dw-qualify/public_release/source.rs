//! Bounded Git provenance, unchanged-baseline enforcement, and narrow `.cargo` custody.

mod driver;
mod process;

pub(super) use driver::{OperatorPins, verify_operator_source};

use super::custody::{CustodyCtx, open_dir_nofollow, open_sub_dir_in, read_protected_file_bytes};
use super::descriptor::{
    ErrorStatus, IdentityPins, RELEASE_BASELINE_COMMIT, RELEASE_BASELINE_TREE, ReleaseError,
    is_hex_lower, validate_identity_pins,
};
use process::{GIT_TIMEOUT, run_git_bytes, run_git_status_with_timeout, run_git_text};
use rustix::fd::OwnedFd;
use rustix::fs::{AtFlags, Dir, DirEntry, statat};
use rustix::io::Errno;
use std::path::Path;
use std::time::Duration;

#[cfg(test)]
pub(in super::super) use process::{MAX_GIT_OUTPUT_BYTES, run_command_with_timeout};

const MAX_MUTANTS_TOML_BYTES: u64 = 1_048_576;

const IGNORED_PROD_PATHS: [&str; 15] = [
    "src",
    "migrations",
    "boundary/cmd",
    "boundary/internal",
    "boundary/Dockerfile",
    "boundary/Dockerfile.https-public",
    "boundary/go.mod",
    "boundary/go.sum",
    "Cargo.toml",
    "Cargo.lock",
    "go.mod",
    "go.sum",
    "third_party",
    "build.rs",
    ".cargo",
];

const ALLOWED_CANDIDATE_DIFF_PATHS: [&str; 15] = [
    "src/bin/dw-qualify/main.rs",
    "src/bin/dw-qualify/public_release.rs",
    "src/bin/dw-qualify/public_release/descriptor.rs",
    "src/bin/dw-qualify/public_release/descriptor/object.rs",
    "src/bin/dw-qualify/public_release/custody.rs",
    "src/bin/dw-qualify/public_release/custody/read.rs",
    "src/bin/dw-qualify/public_release/source.rs",
    "src/bin/dw-qualify/public_release/source/process.rs",
    "src/bin/dw-qualify/public_release/package.rs",
    "tests/dw_qualify/public_release.rs",
    "tests/dw_qualify/public_release_fixture.rs",
    "tests/dw_qualify/public_release_source.rs",
    "tests/dw_qualify/public_release_cli.rs",
    "tests/dw_qualify_cli.rs",
    "docs/ENGINEERING_STATE.md",
];

#[derive(Debug, Clone, Copy)]
pub(super) struct SourceBaseline<'a> {
    pub commit: &'a str,
    pub tree: &'a str,
}

impl Default for SourceBaseline<'static> {
    fn default() -> Self {
        Self {
            commit: RELEASE_BASELINE_COMMIT,
            tree: RELEASE_BASELINE_TREE,
        }
    }
}

fn after_head_pinned_hook(source_root: &Path) {
    #[cfg(test)]
    {
        super::tests::after_head_pinned_hit(source_root);
    }
    #[cfg(not(test))]
    let _ = source_root;
}

fn check_no_root_build_rs(src_fd: &OwnedFd) -> Result<(), ReleaseError> {
    match statat(src_fd, "build.rs", AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => Err(ReleaseError::refused("unexpected_root_build_rs")),
        Err(Errno::NOENT) => Ok(()),
        Err(_) => Err(ReleaseError::refused("source_build_rs_check_failed")),
    }
}

fn parse_permitted_cargo_blob(ls_out: &[u8]) -> Result<String, ReleaseError> {
    let body = ls_out
        .strip_suffix(b"\0")
        .filter(|b| !b.contains(&0))
        .ok_or_else(|| ReleaseError::refused("candidate_cargo_config_present"))?;
    let text = std::str::from_utf8(body)
        .map_err(|_| ReleaseError::refused("candidate_cargo_config_present"))?;
    let (meta, rel) = text
        .split_once('\t')
        .ok_or_else(|| ReleaseError::refused("candidate_cargo_config_present"))?;
    let parts: Vec<&str> = meta.split(' ').collect();
    let [mode, kind, oid] = parts.as_slice() else {
        return Err(ReleaseError::refused("candidate_cargo_config_present"));
    };
    if (*mode, *kind, rel) != ("100644", "blob", ".cargo/mutants.toml") || !is_hex_lower(oid, 40) {
        return Err(ReleaseError::refused("candidate_cargo_config_present"));
    }
    Ok((*oid).to_owned())
}

fn check_cargo_entry(entry_res: rustix::io::Result<DirEntry>) -> Result<bool, ReleaseError> {
    let entry = entry_res.map_err(|_| ReleaseError::refused("candidate_cargo_config_present"))?;
    let name = entry
        .file_name()
        .to_str()
        .map_err(|_| ReleaseError::refused("candidate_cargo_config_present"))?;
    if name == "." || name == ".." {
        return Ok(false);
    }
    if name != "mutants.toml" {
        return Err(ReleaseError::refused("candidate_cargo_config_present"));
    }
    Ok(true)
}

fn list_only_mutants_toml(cargo_fd: &OwnedFd) -> Result<(), ReleaseError> {
    let mut dir = Dir::read_from(cargo_fd)
        .map_err(|_| ReleaseError::refused("candidate_cargo_config_present"))?;
    let mut count = 0u8;
    for item in &mut dir {
        if check_cargo_entry(item)? {
            count = count.saturating_add(1);
        }
    }
    if count != 1 {
        return Err(ReleaseError::refused("candidate_cargo_config_present"));
    }
    Ok(())
}

fn verify_mutants_toml_bytes(
    source_root: &Path,
    cargo_fd: &OwnedFd,
    blob_oid: &str,
    expected_uids: &[u32],
) -> Result<(), ReleaseError> {
    let ctx = CustodyCtx::new(expected_uids, ErrorStatus::Refused);
    let on_disk = read_protected_file_bytes(
        cargo_fd,
        "mutants.toml",
        ctx,
        Some(&[0o644, 0o444, 0o600, 0o400]),
        MAX_MUTANTS_TOML_BYTES as usize,
    )
    .map_err(|_| ReleaseError::refused("candidate_cargo_config_present"))?;
    let tracked = run_git_bytes(source_root, &["cat-file", "blob", blob_oid])?;
    if on_disk != tracked {
        return Err(ReleaseError::refused("candidate_cargo_config_present"));
    }
    Ok(())
}

fn check_cargo_dir_policy(
    source_root: &Path,
    src_fd: &OwnedFd,
    head: &str,
    expected_uids: &[u32],
) -> Result<(), ReleaseError> {
    let ls_out = run_git_bytes(source_root, &["ls-tree", "-r", "-z", head, "--", ".cargo"])?;
    if matches!(
        statat(src_fd, ".cargo", AtFlags::SYMLINK_NOFOLLOW),
        Err(Errno::NOENT)
    ) {
        return if ls_out.is_empty() {
            Ok(())
        } else {
            Err(ReleaseError::refused("candidate_cargo_config_present"))
        };
    }
    let ctx = CustodyCtx::new(expected_uids, ErrorStatus::Refused);
    let cargo_fd = open_sub_dir_in(src_fd, b".cargo", ctx)
        .map_err(|_| ReleaseError::refused("candidate_cargo_config_present"))?;
    list_only_mutants_toml(&cargo_fd)?;
    let blob_oid = parse_permitted_cargo_blob(&ls_out)?;
    verify_mutants_toml_bytes(source_root, &cargo_fd, &blob_oid, expected_uids)
}

fn check_pin_pair(actual: &str, expected: &str, reason: &str) -> Result<(), ReleaseError> {
    if actual != expected {
        return Err(ReleaseError::refused(reason));
    }
    Ok(())
}

fn rev_parse_hex40(source_root: &Path, rev: &str) -> Result<String, ReleaseError> {
    let oid = run_git_text(source_root, &["rev-parse", rev])?
        .trim()
        .to_owned();
    if !is_hex_lower(&oid, 40) {
        return Err(ReleaseError::refused("git_head_identity_invalid"));
    }
    Ok(oid)
}

fn read_git_head_and_tree(
    source_root: &Path,
    pins: &IdentityPins<'_>,
) -> Result<String, ReleaseError> {
    if run_git_text(source_root, &["rev-parse", "--is-inside-work-tree"])?.trim() != "true" {
        return Err(ReleaseError::refused("source_not_git_worktree"));
    }
    let head = rev_parse_hex40(source_root, "HEAD")?;
    let tree_rev = format!("{head}^{{tree}}");
    let tree = rev_parse_hex40(source_root, &tree_rev)?;
    for (actual, expected, reason) in [
        (
            head.as_str(),
            pins.build_source_commit,
            "source_commit_mismatch",
        ),
        (
            tree.as_str(),
            pins.build_source_tree,
            "source_tree_mismatch",
        ),
        (head.as_str(), pins.driver_commit, "driver_commit_mismatch"),
        (tree.as_str(), pins.driver_tree, "driver_tree_mismatch"),
    ] {
        check_pin_pair(actual, expected, reason)?;
    }
    Ok(head)
}

fn check_index_record(rec: &[u8]) -> Result<(), ReleaseError> {
    let Some((&tag, rest)) = rec.split_first() else {
        return Err(ReleaseError::refused("unverified_git_index_state"));
    };
    let Some(path_bytes) = rest.strip_prefix(b" ") else {
        return Err(ReleaseError::refused("unverified_git_index_state"));
    };
    let path = std::str::from_utf8(path_bytes)
        .map_err(|_| ReleaseError::refused("unverified_git_index_state"))?;
    if path.is_empty() || tag != b'H' {
        return Err(ReleaseError::refused("unverified_git_index_state"));
    }
    Ok(())
}

fn check_tracked_index_flags(ls_out: &[u8]) -> Result<(), ReleaseError> {
    let Some(body) = ls_out.strip_suffix(b"\0") else {
        return Err(ReleaseError::refused("unverified_git_index_state"));
    };
    for rec in body.split(|&b| b == 0) {
        check_index_record(rec)?;
    }
    Ok(())
}

fn check_clean_git_worktree(source_root: &Path) -> Result<(), ReleaseError> {
    let status = run_git_bytes(
        source_root,
        &["status", "--porcelain=v1", "--untracked-files=all", "-z"],
    )?;
    if !status.is_empty() {
        return Err(ReleaseError::refused("dirty_source_worktree"));
    }
    let tracked = run_git_bytes(source_root, &["ls-files", "-v", "-z"])?;
    check_tracked_index_flags(&tracked)?;
    let mut ignored_args = vec![
        "ls-files",
        "--others",
        "-i",
        "--exclude-standard",
        "-z",
        "--",
    ];
    ignored_args.extend(IGNORED_PROD_PATHS);
    let ignored = run_git_bytes(source_root, &ignored_args)?;
    if !ignored.is_empty() {
        return Err(ReleaseError::refused("ignored_production_input_present"));
    }
    Ok(())
}

fn check_diff_path(path: &str) -> Result<(), ReleaseError> {
    const PROD_PREFIXES: [&str; 9] = [
        "src/",
        "migrations/",
        "boundary/",
        "third_party/",
        "Cargo.",
        "go.",
        "build.rs",
        ".cargo/",
        ".github/",
    ];
    if ALLOWED_CANDIDATE_DIFF_PATHS.contains(&path) {
        return Ok(());
    }
    let tag = if PROD_PREFIXES.iter().any(|p| path.starts_with(p)) || path == "build.rs" {
        "production_source_drift"
    } else {
        "unexpected_candidate_diff"
    };
    Err(ReleaseError::refused(format!("{tag}:{path}")))
}

fn check_nul_diff_paths(diff_out: &[u8]) -> Result<(), ReleaseError> {
    if diff_out.is_empty() {
        return Ok(());
    }
    let Some(body) = diff_out.strip_suffix(b"\0") else {
        return Err(ReleaseError::refused("git_diff_malformed_path"));
    };
    for rec in body.split(|&b| b == 0) {
        let path = std::str::from_utf8(rec)
            .map_err(|_| ReleaseError::refused("git_diff_malformed_path"))?;
        if path.is_empty() {
            return Err(ReleaseError::refused("git_diff_malformed_path"));
        }
        check_diff_path(path)?;
    }
    Ok(())
}

pub(super) fn check_ancestry_exit(
    source_root: &Path,
    baseline_commit: &str,
    head: &str,
    timeout: Duration,
) -> Result<(), ReleaseError> {
    let out = run_git_status_with_timeout(
        source_root,
        &["merge-base", "--is-ancestor", baseline_commit, head],
        timeout,
    )?;
    match out.status_code {
        Some(0) => Ok(()),
        Some(1) => Err(ReleaseError::refused("release_baseline_not_ancestor")),
        _ => Err(ReleaseError::refused("git_provenance_command_failed")),
    }
}

fn check_baseline_diff(
    source_root: &Path,
    baseline: SourceBaseline<'_>,
    head: &str,
) -> Result<(), ReleaseError> {
    let base_tree_arg = format!("{}^{{tree}}", baseline.commit);
    let base_tree = run_git_text(source_root, &["rev-parse", &base_tree_arg])?;
    if base_tree.trim() != baseline.tree {
        return Err(ReleaseError::refused("release_baseline_tree_mismatch"));
    }
    check_ancestry_exit(source_root, baseline.commit, head, GIT_TIMEOUT)?;
    let diff = run_git_bytes(
        source_root,
        &[
            "diff",
            "--no-renames",
            "--name-only",
            "-z",
            baseline.commit,
            head,
        ],
    )?;
    check_nul_diff_paths(&diff)
}

fn verify_git_and_cargo(
    source_root: &Path,
    src_fd: &OwnedFd,
    pins: &IdentityPins<'_>,
    expected_uids: &[u32],
) -> Result<String, ReleaseError> {
    check_no_root_build_rs(src_fd)?;
    let head = read_git_head_and_tree(source_root, pins)?;
    after_head_pinned_hook(source_root);
    check_cargo_dir_policy(source_root, src_fd, &head, expected_uids)?;
    check_clean_git_worktree(source_root)?;
    Ok(head)
}

pub(super) fn verify_public_release_source(
    source_root: &Path,
    pins: &IdentityPins<'_>,
    expected_uids: &[u32],
    stop_at: &Path,
    baseline: SourceBaseline<'_>,
) -> Result<OwnedFd, ReleaseError> {
    validate_identity_pins(pins)?;
    let src_fd = open_dir_nofollow(source_root, expected_uids, stop_at)?;
    let head = verify_git_and_cargo(source_root, &src_fd, pins, expected_uids)?;
    check_baseline_diff(source_root, baseline, &head)?;
    Ok(src_fd)
}
