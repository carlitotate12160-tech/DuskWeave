//! Operator Git root-only provenance, no-index-write, descriptor-swap, and fresh-clock tests.

use super::super::super::descriptor::{DESCRIPTOR_FILENAME, ExpectedVerifyPins, sha256_hex};
use super::super::super::source::{OperatorPins, verify_operator_source};
use super::super::input::DeployStatus;
use super::super::prepare::load_verified_package_fd;
use super::super::test_hooks;
use super::deployment_fixture::TestWorkspace;
use rustix::process::geteuid;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[test]
fn operator_source_rejects_git_subdirectory_and_does_not_rewrite_git_index() {
    let ws = TestWorkspace::create("srcchk", false, false);
    let uid = geteuid().as_raw();
    let pins = OperatorPins {
        operator_commit: &ws.op_commit,
        operator_tree: &ws.op_tree,
        operator_sha256: &ws.op_sha256,
    };

    // 1. Subdirectory of pinned git repo MUST be refused (not treated as git root)
    let sub_dir = ws.op_dir.join("src");
    let sub_err = verify_operator_source(
        &sub_dir,
        &pins,
        &[uid],
        &[uid],
        &ws.root,
        Some(&ws.op_baseline_commit),
        Some(&ws.op_exe),
    )
    .unwrap_err();
    assert_eq!(sub_err.reason, "operator_source_not_git_root");

    // 2. Metadata-only touch of a tracked file: GIT_OPTIONAL_LOCKS=0 prevents rewriting .git/index!
    let index_path = ws.op_dir.join(".git/index");
    let before_bytes = fs::read(&index_path).expect("read .git/index");
    let before_meta = fs::metadata(&index_path).expect("stat .git/index");
    let before_mtime = before_meta.modified().expect("mtime");

    let tracked = ws.op_dir.join("Cargo.toml");
    fs::set_permissions(&ws.op_dir, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&tracked, fs::Permissions::from_mode(0o644)).unwrap();
    let touch_ok = Command::new("/usr/bin/touch")
        .args(["-d", "2026-01-01T00:00:00Z"])
        .arg(&tracked)
        .status()
        .expect("touch tracked")
        .success();
    assert!(touch_ok);
    fs::set_permissions(&tracked, fs::Permissions::from_mode(0o444)).unwrap();

    verify_operator_source(
        &ws.op_dir,
        &pins,
        &[uid],
        &[uid],
        &ws.root,
        Some(&ws.op_baseline_commit),
        Some(&ws.op_exe),
    )
    .expect("operator source verifies cleanly after metadata touch");

    let after_bytes = fs::read(&index_path).expect("read .git/index after");
    let after_mtime = fs::metadata(&index_path)
        .expect("stat .git/index after")
        .modified()
        .expect("mtime after");
    assert_eq!(
        sha256_hex(&before_bytes),
        sha256_hex(&after_bytes),
        ".git/index bytes must not change"
    );
    assert_eq!(
        before_mtime, after_mtime,
        ".git/index mtime must not change"
    );
}

#[test]
fn package_loader_rejects_descriptor_swap_between_verify_and_second_read() {
    let ws = TestWorkspace::create("descswap", false, false);
    let env = ws.deploy_env(false);
    let pins = ExpectedVerifyPins {
        expected_descriptor_sha256: &ws.descriptor_sha256,
        expected_commit: &ws.build_commit,
        expected_tree: &ws.build_tree,
        expected_driver_commit: &ws.op_commit,
        expected_driver_tree: &ws.op_tree,
        expected_image_digest: &ws.image_digest,
    };

    // Positive read succeeds
    let (_fd, desc) = load_verified_package_fd(&ws.pkg_dir, &pins, &env).expect("valid package");
    assert_eq!(desc.schema_version, 4);

    // Controlled swap between verify_release and second read -> REFUSED
    test_hooks::set_after_verify_pkg(Some(Box::new(|pkg_dir| {
        let p = pkg_dir.join(DESCRIPTOR_FILENAME);
        let mut raw = fs::read(&p).unwrap();
        raw.push(b' ');
        fs::set_permissions(&p, fs::Permissions::from_mode(0o644)).unwrap();
        fs::write(&p, &raw).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o444)).unwrap();
    })));
    let err =
        load_verified_package_fd(&ws.pkg_dir, &pins, &env).expect_err("swapped descriptor refused");
    test_hooks::set_after_verify_pkg(None);
    assert_eq!(err.status, DeployStatus::Refused);
    assert_eq!(err.reason, "descriptor_sha256_mismatch");
}

#[test]
fn operator_source_rejects_bad_pins_non_git_root_sha_mismatch_and_outside_self_exe() {
    use super::super::super::descriptor::RELEASE_BASELINE_COMMIT;

    let ws = TestWorkspace::create("srcpin", false, false);
    let uid = geteuid().as_raw();
    let bad_cases = [
        (
            OperatorPins {
                operator_commit: "bad",
                operator_tree: &ws.op_tree,
                operator_sha256: &ws.op_sha256,
            },
            "operator_commit_invalid",
        ),
        (
            OperatorPins {
                operator_commit: &ws.op_commit,
                operator_tree: "bad",
                operator_sha256: &ws.op_sha256,
            },
            "operator_tree_invalid",
        ),
        (
            OperatorPins {
                operator_commit: &ws.op_commit,
                operator_tree: &ws.op_tree,
                operator_sha256: "bad",
            },
            "operator_sha256_invalid",
        ),
        (
            OperatorPins {
                operator_commit: &ws.op_commit,
                operator_tree: &ws.op_commit,
                operator_sha256: &ws.op_sha256,
            },
            "operator_commit_tree_swap",
        ),
        (
            OperatorPins {
                operator_commit: RELEASE_BASELINE_COMMIT,
                operator_tree: &ws.op_tree,
                operator_sha256: &ws.op_sha256,
            },
            "operator_baseline_identity_reused",
        ),
    ];
    for (pins, expected) in bad_cases {
        let err = verify_operator_source(
            &ws.op_dir,
            &pins,
            &[uid],
            &[uid],
            &ws.root,
            Some(&ws.op_baseline_commit),
            Some(&ws.op_exe),
        )
        .unwrap_err();
        assert_eq!(err.reason, expected);
    }

    let valid_pins = OperatorPins {
        operator_commit: &ws.op_commit,
        operator_tree: &ws.op_tree,
        operator_sha256: &ws.op_sha256,
    };
    let non_git = verify_operator_source(
        &ws.op_dir.join(".git"),
        &valid_pins,
        &[uid],
        &[uid],
        &ws.root,
        Some(&ws.op_baseline_commit),
        Some(&ws.op_exe),
    )
    .unwrap_err();
    assert_eq!(non_git.reason, "operator_source_not_git_worktree");

    let wrong_sha = "0".repeat(64);
    let sha_pins = OperatorPins {
        operator_commit: &ws.op_commit,
        operator_tree: &ws.op_tree,
        operator_sha256: &wrong_sha,
    };
    let sha_err = verify_operator_source(
        &ws.op_dir,
        &sha_pins,
        &[uid],
        &[uid],
        &ws.root,
        Some(&ws.op_baseline_commit),
        Some(&ws.op_exe),
    )
    .unwrap_err();
    assert_eq!(sha_err.reason, "operator_sha256_mismatch");

    let self_err = verify_operator_source(
        &ws.op_dir,
        &valid_pins,
        &[uid],
        &[uid],
        &ws.root,
        Some(&ws.op_baseline_commit),
        None,
    )
    .unwrap_err();
    assert!(!self_err.reason.is_empty());
}
