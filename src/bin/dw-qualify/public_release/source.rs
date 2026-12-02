//! Bounded Git provenance, unchanged-baseline enforcement, and narrow `.cargo` custody.

use super::custody::{CustodyCtx, open_dir_nofollow, open_sub_dir_in, read_protected_file_bytes};
use super::descriptor::{
    ErrorStatus, IdentityPins, RELEASE_BASELINE_COMMIT, RELEASE_BASELINE_TREE, ReleaseError,
    is_hex_lower, validate_identity_pins,
};
use rustix::fd::OwnedFd;
use rustix::fs::{AtFlags, Dir, DirEntry, statat};
use rustix::io::Errno;
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

const GIT_BIN: &str = "/usr/bin/git";
const GIT_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_GIT_OUTPUT_BYTES: usize = 1_048_576;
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

const ALLOWED_CANDIDATE_DIFF_PATHS: [&str; 9] = [
    "src/bin/dw-qualify/main.rs",
    "src/bin/dw-qualify/public_release.rs",
    "src/bin/dw-qualify/public_release/descriptor.rs",
    "src/bin/dw-qualify/public_release/custody.rs",
    "src/bin/dw-qualify/public_release/source.rs",
    "src/bin/dw-qualify/public_release/package.rs",
    "tests/dw_qualify/public_release.rs",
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

fn read_bounded_stdout(pipe: std::process::ChildStdout) -> Result<Vec<u8>, ()> {
    let mut out = Vec::new();
    pipe.take((MAX_GIT_OUTPUT_BYTES + 1) as u64)
        .read_to_end(&mut out)
        .map_err(|_| ())?;
    if out.len() > MAX_GIT_OUTPUT_BYTES {
        return Err(());
    }
    Ok(out)
}

fn wait_git_output(
    mut child: Child,
    rx: mpsc::Receiver<Result<Vec<u8>, ()>>,
    handle: std::thread::JoinHandle<()>,
    timeout: Duration,
) -> Result<Vec<u8>, ReleaseError> {
    let bytes = match rx.recv_timeout(timeout) {
        Ok(Ok(data)) => data,
        res => {
            let _ = child.kill();
            let _ = child.wait();
            let _ = handle.join();
            let reason = if matches!(res, Ok(Err(()))) {
                "git_provenance_output_exceeded"
            } else {
                "git_provenance_timeout"
            };
            return Err(ReleaseError::refused(reason));
        }
    };
    let _ = handle.join();
    let status = child
        .wait()
        .map_err(|_| ReleaseError::refused("git_provenance_invocation_failed"))?;
    if !status.success() {
        return Err(ReleaseError::refused("git_provenance_command_failed"));
    }
    Ok(bytes)
}

fn run_git_bytes_with_timeout(
    source_root: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<Vec<u8>, ReleaseError> {
    let mut cmd = Command::new(GIT_BIN);
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .arg("-C")
        .arg(source_root)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|_| ReleaseError::refused("git_provenance_invocation_failed"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ReleaseError::refused("git_provenance_invocation_failed"))?;
    let (tx, rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        let _ = tx.send(read_bounded_stdout(stdout));
    });
    wait_git_output(child, rx, handle, timeout)
}

fn run_git_text(source_root: &Path, args: &[&str]) -> Result<String, ReleaseError> {
    let raw = run_git_bytes_with_timeout(source_root, args, GIT_TIMEOUT)?;
    String::from_utf8(raw).map_err(|_| ReleaseError::refused("git_provenance_non_utf8"))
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
    let tracked =
        run_git_bytes_with_timeout(source_root, &["cat-file", "blob", blob_oid], GIT_TIMEOUT)?;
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
    let ls_out = run_git_bytes_with_timeout(
        source_root,
        &["ls-tree", "-r", "-z", head, "--", ".cargo"],
        GIT_TIMEOUT,
    )?;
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
    let cargo_fd = open_sub_dir_in(src_fd, b".cargo", expected_uids)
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
    let tree = rev_parse_hex40(source_root, "HEAD^{tree}")?;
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

fn check_clean_git_worktree(source_root: &Path) -> Result<(), ReleaseError> {
    let status = run_git_text(
        source_root,
        &["status", "--porcelain=v1", "--untracked-files=all"],
    )?;
    if !status.trim().is_empty() {
        return Err(ReleaseError::refused("dirty_source_worktree"));
    }
    let mut ignored_args = vec!["ls-files", "--others", "-i", "--exclude-standard", "--"];
    ignored_args.extend(IGNORED_PROD_PATHS);
    let ignored = run_git_text(source_root, &ignored_args)?;
    if !ignored.trim().is_empty() {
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

fn check_baseline_diff(
    source_root: &Path,
    baseline: SourceBaseline<'_>,
) -> Result<(), ReleaseError> {
    let base_tree_arg = format!("{}^{{tree}}", baseline.commit);
    let base_tree = run_git_text(source_root, &["rev-parse", &base_tree_arg])?;
    if base_tree.trim() != baseline.tree {
        return Err(ReleaseError::refused("release_baseline_tree_mismatch"));
    }
    run_git_bytes_with_timeout(
        source_root,
        &["merge-base", "--is-ancestor", baseline.commit, "HEAD"],
        GIT_TIMEOUT,
    )
    .map_err(|_| ReleaseError::refused("release_baseline_not_ancestor"))?;
    let diff = run_git_text(
        source_root,
        &["diff", "--name-only", baseline.commit, "HEAD"],
    )?;
    for line in diff.lines().map(str::trim).filter(|l| !l.is_empty()) {
        check_diff_path(line)?;
    }
    Ok(())
}

fn verify_git_and_cargo(
    source_root: &Path,
    src_fd: &OwnedFd,
    pins: &IdentityPins<'_>,
    expected_uids: &[u32],
) -> Result<(), ReleaseError> {
    check_no_root_build_rs(src_fd)?;
    let head = read_git_head_and_tree(source_root, pins)?;
    check_cargo_dir_policy(source_root, src_fd, &head, expected_uids)?;
    check_clean_git_worktree(source_root)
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
    verify_git_and_cargo(source_root, &src_fd, pins, expected_uids)?;
    check_baseline_diff(source_root, baseline)?;
    Ok(src_fd)
}
