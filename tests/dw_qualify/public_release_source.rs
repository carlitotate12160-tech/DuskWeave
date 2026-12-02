//! Provenance and Git-process regressions using the shared public-release fixture owner.

use super::super::PackageOptions;
use super::super::descriptor::{ExpectedVerifyPins, IdentityPins, sha256_hex};
use super::super::package::{package_release, verify_release};
use super::super::source::{
    MAX_GIT_OUTPUT_BYTES, SourceBaseline, check_ancestry_exit, run_command_with_timeout,
};
use super::fixture::{
    TempWorkspace, base_opts, git_run, make_req, pkg_err, setup_repo_and_artifacts,
};
use super::with_head_hook;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::time::{Duration, Instant};

#[test]
fn source_gate_rejects_dirty_untracked_drift_root_build_and_ignored_prod() {
    let ws = TempWorkspace::new("source");
    let mut f = setup_repo_and_artifacts(&ws.0);
    fs::write(
        f.src.join("src/bin/dw-qualify/public_release.rs"),
        "// dirty\n",
    )
    .unwrap();
    assert_eq!(
        pkg_err(&f, &ws.0, "b1", &base_opts(&f, &ws.0)),
        "dirty_source_worktree"
    );
    git_run(
        &f.src,
        &["checkout", "--", "src/bin/dw-qualify/public_release.rs"],
    );

    fs::write(f.src.join("src/untracked.rs"), "// u\n").unwrap();
    assert_eq!(
        pkg_err(&f, &ws.0, "b2", &base_opts(&f, &ws.0)),
        "dirty_source_worktree"
    );
    fs::remove_file(f.src.join("src/untracked.rs")).unwrap();

    fs::write(f.src.join(".gitignore"), "*.ign\n").unwrap();
    git_run(&f.src, &["add", ".gitignore"]);
    git_run(&f.src, &["commit", "-q", "-m", "gitignore"]);
    f.head_commit = git_run(&f.src, &["rev-parse", "HEAD"]);
    f.head_tree = git_run(&f.src, &["rev-parse", "HEAD^{tree}"]);
    fs::write(f.src.join("src/secret.ign"), "ignored\n").unwrap();
    assert_eq!(
        pkg_err(&f, &ws.0, "b-ign", &base_opts(&f, &ws.0)),
        "ignored_production_input_present"
    );
    fs::remove_file(f.src.join("src/secret.ign")).unwrap();

    fs::write(f.src.join("build.rs"), "fn main() {}\n").unwrap();
    git_run(&f.src, &["add", "build.rs"]);
    git_run(&f.src, &["commit", "-q", "-m", "root build"]);
    f.head_commit = git_run(&f.src, &["rev-parse", "HEAD"]);
    f.head_tree = git_run(&f.src, &["rev-parse", "HEAD^{tree}"]);
    assert_eq!(
        pkg_err(&f, &ws.0, "b3", &base_opts(&f, &ws.0)),
        "unexpected_root_build_rs"
    );
}

#[test]
fn source_gate_allows_exact_tracked_mutants_toml_and_rejects_edits() {
    let ws = TempWorkspace::new("mutants");
    let mut f = setup_repo_and_artifacts(&ws.0);
    let cargo_dir = f.src.join(".cargo");
    fs::create_dir_all(&cargo_dir).unwrap();
    fs::set_permissions(&cargo_dir, fs::Permissions::from_mode(0o755)).unwrap();
    let mutants = cargo_dir.join("mutants.toml");
    fs::write(&mutants, "timeout_multiplier = 2.0\n").unwrap();
    fs::set_permissions(&mutants, fs::Permissions::from_mode(0o644)).unwrap();
    git_run(&f.src, &["add", ".cargo/mutants.toml"]);
    git_run(&f.src, &["commit", "-q", "-m", "mutants"]);
    f.head_commit = git_run(&f.src, &["rev-parse", "HEAD"]);
    f.head_tree = git_run(&f.src, &["rev-parse", "HEAD^{tree}"]);
    assert_eq!(
        pkg_err(&f, &ws.0, "b-mut-diff", &base_opts(&f, &ws.0)),
        "production_source_drift:.cargo/mutants.toml"
    );

    f.base_commit = f.head_commit.clone();
    f.base_tree = f.head_tree.clone();
    let ok = package_release(&make_req(&f, &ws.0.join("b-mut-ok")), &base_opts(&f, &ws.0));
    assert!(
        ok.is_ok(),
        "tracked mutants.toml in baseline must pass: {ok:?}"
    );

    fs::remove_dir_all(&cargo_dir).unwrap();
    assert_eq!(
        pkg_err(&f, &ws.0, "b-mut-gone", &base_opts(&f, &ws.0)),
        "candidate_cargo_config_present"
    );
}

#[test]
fn source_gate_rejects_assume_unchanged_and_skip_worktree_edits() {
    let ws = TempWorkspace::new("index-flags");
    let f = setup_repo_and_artifacts(&ws.0);
    let tracked = f.src.join("Cargo.toml");

    git_run(
        &f.src,
        &["update-index", "--assume-unchanged", "Cargo.toml"],
    );
    fs::write(&tracked, "[package]\nname = \"tampered\"\n").unwrap();
    assert_eq!(
        pkg_err(&f, &ws.0, "b-assume", &base_opts(&f, &ws.0)),
        "unverified_git_index_state"
    );
    git_run(
        &f.src,
        &["update-index", "--no-assume-unchanged", "Cargo.toml"],
    );
    git_run(&f.src, &["checkout", "--", "Cargo.toml"]);

    git_run(&f.src, &["update-index", "--skip-worktree", "Cargo.toml"]);
    fs::write(&tracked, "[package]\nname = \"tampered2\"\n").unwrap();
    assert_eq!(
        pkg_err(&f, &ws.0, "b-skip", &base_opts(&f, &ws.0)),
        "unverified_git_index_state"
    );
}

#[test]
fn source_gate_rejects_rename_from_production_file_to_allowed_path() {
    let ws = TempWorkspace::new("rename");
    let mut f = setup_repo_and_artifacts(&ws.0);
    let prod = f.src.join("src/core_mod.rs");
    fs::write(
        &prod,
        "// sufficiently large production module body to trigger git rename detection\n".repeat(8),
    )
    .unwrap();
    git_run(&f.src, &["add", "src/core_mod.rs"]);
    git_run(&f.src, &["commit", "-q", "-m", "add prod file"]);
    f.base_commit = git_run(&f.src, &["rev-parse", "HEAD"]);
    f.base_tree = git_run(&f.src, &["rev-parse", "HEAD^{tree}"]);

    fs::create_dir_all(f.src.join("tests/dw_qualify")).unwrap();
    git_run(
        &f.src,
        &[
            "mv",
            "src/core_mod.rs",
            "tests/dw_qualify/public_release.rs",
        ],
    );
    git_run(&f.src, &["commit", "-q", "-m", "rename prod to allowed"]);
    f.head_commit = git_run(&f.src, &["rev-parse", "HEAD"]);
    f.head_tree = git_run(&f.src, &["rev-parse", "HEAD^{tree}"]);

    assert_eq!(
        pkg_err(&f, &ws.0, "b-rename", &base_opts(&f, &ws.0)),
        "production_source_drift:src/core_mod.rs"
    );
}

#[test]
fn source_gate_rejects_trailing_space_newline_and_non_utf8_paths_and_allows_exact() {
    let ws = TempWorkspace::new("diff-paths");
    let mut f = setup_repo_and_artifacts(&ws.0);

    let allowed_new = f.src.join("tests/dw_qualify/public_release_source.rs");
    fs::create_dir_all(allowed_new.parent().unwrap()).unwrap();
    fs::write(&allowed_new, "// allowed\n").unwrap();
    git_run(&f.src, &["add", "."]);
    git_run(&f.src, &["commit", "-q", "-m", "exact allowed"]);
    f.head_commit = git_run(&f.src, &["rev-parse", "HEAD"]);
    f.head_tree = git_run(&f.src, &["rev-parse", "HEAD^{tree}"]);
    assert!(
        package_release(
            &make_req(&f, &ws.0.join("b-exact-ok")),
            &base_opts(&f, &ws.0)
        )
        .is_ok()
    );

    let bad_space = f.src.join("docs/ENGINEERING_STATE.md ");
    fs::create_dir_all(bad_space.parent().unwrap()).unwrap();
    fs::write(&bad_space, "# spoof\n").unwrap();
    git_run(&f.src, &["add", "docs/ENGINEERING_STATE.md "]);
    git_run(&f.src, &["commit", "-q", "-m", "trailing space"]);
    f.head_commit = git_run(&f.src, &["rev-parse", "HEAD"]);
    f.head_tree = git_run(&f.src, &["rev-parse", "HEAD^{tree}"]);
    assert_eq!(
        pkg_err(&f, &ws.0, "b-space", &base_opts(&f, &ws.0)),
        "unexpected_candidate_diff:docs/ENGINEERING_STATE.md "
    );

    let bad_nl = f.src.join("tests/dw_qualify/public_release.rs\n");
    fs::write(&bad_nl, "// nl\n").unwrap();
    git_run(&f.src, &["add", "tests/dw_qualify/public_release.rs\n"]);
    git_run(&f.src, &["commit", "-q", "-m", "newline"]);
    f.head_commit = git_run(&f.src, &["rev-parse", "HEAD"]);
    f.head_tree = git_run(&f.src, &["rev-parse", "HEAD^{tree}"]);
    assert!(
        pkg_err(&f, &ws.0, "b-nl", &base_opts(&f, &ws.0)).starts_with("unexpected_candidate_diff:")
    );

    let raw_non_utf8 = f.src.join(OsStr::from_bytes(b"bad-\xff.txt"));
    fs::write(&raw_non_utf8, b"x").unwrap();
    let add_out = Command::new("/usr/bin/git")
        .args(["-C", f.src.to_str().unwrap(), "add"])
        .arg(OsStr::from_bytes(b"bad-\xff.txt"))
        .output()
        .unwrap();
    assert!(add_out.status.success());
    git_run(&f.src, &["commit", "-q", "-m", "non-utf8"]);
    f.head_commit = git_run(&f.src, &["rev-parse", "HEAD"]);
    f.head_tree = git_run(&f.src, &["rev-parse", "HEAD^{tree}"]);
    assert_eq!(
        pkg_err(&f, &ws.0, "b-utf8-idx", &base_opts(&f, &ws.0)),
        "unverified_git_index_state"
    );

    let rm_out = Command::new("/usr/bin/git")
        .args(["-C", f.src.to_str().unwrap(), "rm", "-q"])
        .arg(OsStr::from_bytes(b"bad-\xff.txt"))
        .output()
        .unwrap();
    assert!(rm_out.status.success());
    git_run(&f.src, &["commit", "-q", "-m", "remove non-utf8"]);
    f.base_commit = f.head_commit.clone();
    f.base_tree = f.head_tree.clone();
    f.head_commit = git_run(&f.src, &["rev-parse", "HEAD"]);
    f.head_tree = git_run(&f.src, &["rev-parse", "HEAD^{tree}"]);
    assert_eq!(
        pkg_err(&f, &ws.0, "b-utf8-diff", &base_opts(&f, &ws.0)),
        "git_diff_malformed_path"
    );
}

#[test]
fn source_gate_keeps_pinned_commit_across_head_switch_and_checks_pins() {
    let ws = TempWorkspace::new("head-pin");
    let f = setup_repo_and_artifacts(&ws.0);
    let orphan = git_run(&f.src, &["commit-tree", &f.head_tree, "-m", "orphan"]);
    git_run(&f.src, &["update-ref", "refs/heads/orphan", &orphan]);

    let ok = with_head_hook(
        |repo| {
            git_run(repo, &["symbolic-ref", "HEAD", "refs/heads/orphan"]);
        },
        || package_release(&make_req(&f, &ws.0.join("b-pinned")), &base_opts(&f, &ws.0)),
    );
    assert!(
        ok.is_ok(),
        "pinned commit diff must succeed even if HEAD moves: {ok:?}"
    );

    git_run(&f.src, &["symbolic-ref", "HEAD", "refs/heads/orphan"]);
    let p_non_anc = ws.0.join("b-non-anc");
    let mut bad_req = make_req(&f, &p_non_anc);
    bad_req.pins = IdentityPins {
        build_source_commit: &orphan,
        build_source_tree: &f.head_tree,
        driver_commit: &orphan,
        driver_tree: &f.head_tree,
    };
    assert_eq!(
        package_release(&bad_req, &base_opts(&f, &ws.0))
            .unwrap_err()
            .reason,
        "release_baseline_not_ancestor"
    );

    let bad_base = PackageOptions {
        baseline: SourceBaseline {
            commit: &f.base_commit,
            tree: "3333333333333333333333333333333333333333",
        },
        ..base_opts(&f, &ws.0)
    };
    assert_eq!(
        package_release(&bad_req, &bad_base).unwrap_err().reason,
        "release_baseline_tree_mismatch"
    );

    let wrong_commit = IdentityPins {
        build_source_commit: &f.base_commit,
        build_source_tree: &f.head_tree,
        driver_commit: &orphan,
        driver_tree: &f.head_tree,
    };
    let p_mismatch = ws.0.join("b-pin-mismatch");
    let mut wrong_req = make_req(&f, &p_mismatch);
    wrong_req.pins = wrong_commit;
    assert_eq!(
        package_release(&wrong_req, &base_opts(&f, &ws.0))
            .unwrap_err()
            .reason,
        "source_commit_mismatch"
    );
    let bare = ws.0.join("bare.git");
    fs::create_dir(&bare).unwrap();
    fs::set_permissions(&bare, fs::Permissions::from_mode(0o755)).unwrap();
    git_run(&bare, &["init", "--bare", "-q"]);
    assert_eq!(
        pkg_err(
            &super::fixture::RepoFixture {
                src: bare,
                art: f.art.clone(),
                base_commit: f.base_commit.clone(),
                base_tree: f.base_tree.clone(),
                head_commit: f.head_commit.clone(),
                head_tree: f.head_tree.clone(),
            },
            &ws.0,
            "b-bare",
            &base_opts(&f, &ws.0),
        ),
        "source_not_git_worktree"
    );
    assert_eq!(
        pkg_err(
            &super::fixture::RepoFixture {
                src: ws.0.clone(),
                art: f.art.clone(),
                base_commit: f.base_commit.clone(),
                base_tree: f.base_tree.clone(),
                head_commit: f.head_commit.clone(),
                head_tree: f.head_tree.clone(),
            },
            &ws.0,
            "b-nogit",
            &base_opts(&f, &ws.0),
        ),
        "git_provenance_command_failed"
    );
}

#[test]
fn git_process_enforces_single_deadline_output_cap_and_exit_distinction() {
    let ws = TempWorkspace::new("proc");
    let f = setup_repo_and_artifacts(&ws.0);

    // 1. Stdout closes immediately (EOF), child sleeps 30s -> must time out in ~150ms.
    let mut cmd_eof_sleep = Command::new("/bin/sh");
    cmd_eof_sleep.args(["-c", "exec 1>&-; sleep 30"]);
    let start = Instant::now();
    let err = run_command_with_timeout(cmd_eof_sleep, Duration::from_millis(150)).unwrap_err();
    assert_eq!(err.reason, "git_provenance_timeout");
    assert!(start.elapsed() < Duration::from_secs(2));

    // 2. Stdout held open by background grandchild -> must time out and kill entire group.
    let mut cmd_open = Command::new("/bin/sh");
    cmd_open.args(["-c", "(sleep 30) & wait"]);
    let start = Instant::now();
    let err = run_command_with_timeout(cmd_open, Duration::from_millis(150)).unwrap_err();
    assert_eq!(err.reason, "git_provenance_timeout");
    assert!(start.elapsed() < Duration::from_secs(2));

    // 3. Output exceeds 1 MiB cap -> git_provenance_output_exceeded.
    let mut cmd_cap = Command::new("/bin/sh");
    cmd_cap.args([
        "-c",
        &format!(
            "dd if=/dev/zero bs=4096 count={} 2>/dev/null",
            MAX_GIT_OUTPUT_BYTES / 4096 + 2
        ),
    ]);
    let err = run_command_with_timeout(cmd_cap, Duration::from_secs(5)).unwrap_err();
    assert_eq!(err.reason, "git_provenance_output_exceeded");

    // 4. Normal success & semantic nonzero exit.
    let mut cmd_ok = Command::new("/bin/sh");
    cmd_ok.args(["-c", "printf 'ok'"]);
    let ok = run_command_with_timeout(cmd_ok, Duration::from_secs(5)).unwrap();
    assert_eq!((ok.status_code, ok.stdout), (Some(0), b"ok".to_vec()));

    let mut cmd_nz = Command::new("/bin/sh");
    cmd_nz.args(["-c", "printf 'diff'; exit 1"]);
    let nz = run_command_with_timeout(cmd_nz, Duration::from_secs(5)).unwrap();
    assert_eq!((nz.status_code, nz.stdout), (Some(1), b"diff".to_vec()));

    // 5. Missing executable -> invocation failed.
    let bad_bin = Command::new("/nonexistent/git-bin-missing");
    assert_eq!(
        run_command_with_timeout(bad_bin, Duration::from_secs(1))
            .unwrap_err()
            .reason,
        "git_provenance_invocation_failed"
    );

    // 6. Ancestry distinguishes exit 1 (not ancestor) from exit 128 (git command error).
    assert_eq!(
        check_ancestry_exit(
            &f.src,
            "ffffffffffffffffffffffffffffffffffffffff",
            &f.head_commit,
            Duration::from_secs(5),
        )
        .unwrap_err()
        .reason,
        "git_provenance_command_failed"
    );
}

#[test]
fn verify_rejects_positional_member_array_even_with_matching_external_hash() {
    let ws = TempWorkspace::new("arr-verify");
    let f = setup_repo_and_artifacts(&ws.0);
    let pkg = ws.0.join("bundle");
    package_release(&make_req(&f, &pkg), &base_opts(&f, &ws.0)).unwrap();
    let desc_path = pkg.join("release-descriptor.json");
    let mut raw: serde_json::Value =
        serde_json::from_slice(&fs::read(&desc_path).unwrap()).unwrap();
    let m0 = raw["members"][0].clone();
    raw["members"][0] = serde_json::json!([m0["path"], m0["size"], m0["sha256"]]);
    let mut new_bytes = serde_json::to_vec_pretty(&raw).unwrap();
    new_bytes.push(b'\n');
    let new_sha = sha256_hex(&new_bytes);
    fs::set_permissions(&desc_path, fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(&desc_path, &new_bytes).unwrap();
    fs::set_permissions(&desc_path, fs::Permissions::from_mode(0o444)).unwrap();
    let pins = ExpectedVerifyPins {
        expected_descriptor_sha256: &new_sha,
        expected_commit: &f.head_commit,
        expected_tree: &f.head_tree,
        expected_driver_commit: &f.head_commit,
        expected_driver_tree: &f.head_tree,
        expected_image_digest: "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    };
    assert_eq!(
        verify_release(&pkg, &pins, None, Some(&ws.0), false)
            .unwrap_err()
            .reason,
        "descriptor_json_malformed"
    );
}
