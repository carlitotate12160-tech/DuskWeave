//! Real local Git provenance, self-executable identity, and original-reconcile contract tests.

use super::super::super::super::descriptor::sha256_hex;
use super::super::super::input::DeployStatus;
use super::super::super::process::OperationBudget;
use super::super::evidence::BridgePins;
use super::super::tests::fixture::BridgeFixture;
use super::{expected_reconcile, run_orig_reconcile, verify_bridge_identity};
use rustix::process::geteuid;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use uuid::Uuid;

struct OwnedDir(PathBuf);

impl Drop for OwnedDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git_cmd(dir: &Path, args: &[&str], date: &str) -> String {
    let out = Command::new("/usr/bin/git")
        .env_clear()
        .current_dir(dir)
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "dw-test")
        .env("GIT_AUTHOR_EMAIL", "dw@test.local")
        .env("GIT_COMMITTER_NAME", "dw-test")
        .env("GIT_COMMITTER_EMAIL", "dw@test.local")
        .env("GIT_AUTHOR_DATE", date)
        .env("GIT_COMMITTER_DATE", date)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "tag.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .output()
        .expect("run local git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn init_bridge_git_repo(dir: &Path, extra_file: Option<&str>) -> (String, String, String, String) {
    fs::create_dir_all(dir.join("src/bin/dw-qualify")).unwrap();
    fs::write(
        dir.join("src/bin/dw-qualify/main.rs"),
        "fn main() { /* base */ }\n",
    )
    .unwrap();
    git_cmd(dir, &["init", "-q"], "1700000100 +0000");
    git_cmd(dir, &["add", "."], "1700000100 +0000");
    git_cmd(dir, &["commit", "-q", "-m", "base"], "1700000100 +0000");
    let base_commit = git_cmd(dir, &["rev-parse", "HEAD"], "1700000100 +0000");
    let base_tree = git_cmd(dir, &["rev-parse", "HEAD^{tree}"], "1700000100 +0000");

    fs::write(
        dir.join("src/bin/dw-qualify/main.rs"),
        "fn main() { /* bridge */ }\n",
    )
    .unwrap();
    if let Some(rel) = extra_file {
        let p = dir.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&p, "// unauthorized drift\n").unwrap();
    }
    git_cmd(dir, &["add", "."], "1700000200 +0000");
    git_cmd(dir, &["commit", "-q", "-m", "bridge"], "1700000200 +0000");
    let head_commit = git_cmd(dir, &["rev-parse", "HEAD"], "1700000200 +0000");
    let head_tree = git_cmd(dir, &["rev-parse", "HEAD^{tree}"], "1700000200 +0000");
    fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
    (base_commit, base_tree, head_commit, head_tree)
}

#[test]
fn verify_bridge_identity_exercises_real_git_and_self_exe_and_rejects_drift() {
    let exe = fs::read_link("/proc/self/exe").expect("read /proc/self/exe");
    let self_sha = sha256_hex(&fs::read(&exe).expect("read self exe"));
    let stop_at = exe
        .parent()
        .and_then(Path::parent)
        .expect("exe parent^2")
        .to_path_buf();
    let scratch = OwnedDir(stop_at.join(format!("dw_cb_verify_{}", Uuid::new_v4())));
    fs::create_dir_all(&scratch.0).unwrap();
    fs::set_permissions(&scratch.0, fs::Permissions::from_mode(0o755)).unwrap();

    let repo = scratch.0.join("repo");
    let (base_c, base_t, head_c, head_t) = init_bridge_git_repo(&repo, None);

    let now = 1_796_562_336_487_i64;
    let mut fx = BridgeFixture::create("verify_git", now - 10_000, now + 60_000);
    let uid = geteuid().as_raw();
    fx.env.stop_at = stop_at.clone();
    fx.env.expected_uids = vec![uid];
    fx.env.operator_exe_uids = vec![uid];
    fx.intent.build_source_commit = base_c.clone();
    fx.intent.build_source_tree = base_t.clone();
    let pins = BridgePins {
        commit: head_c.clone(),
        tree: head_t.clone(),
        sha256: self_sha.clone(),
    };
    let b = OperationBudget::new();

    // 1. Happy path through real verify_operator_source(..., None) + real Git rev-parse + diff.
    verify_bridge_identity(&repo, &fx.env, &pins, &fx.intent, b)
        .expect("real self-exe + allowed-diff git repo must verify");

    // 2. Base tree mismatch refused.
    let mut bad_tree = fx.intent.clone();
    bad_tree.build_source_tree = head_t.clone();
    let err_tree = verify_bridge_identity(&repo, &fx.env, &pins, &bad_tree, b).unwrap_err();
    assert_eq!(
        (err_tree.status, err_tree.reason.as_str()),
        (DeployStatus::Refused, "bridge_base_tree_mismatch")
    );

    // 3. Disallowed source drift in real git diff refused.
    let drift_repo = scratch.0.join("drift_repo");
    let (db_c, db_t, dh_c, dh_t) = init_bridge_git_repo(&drift_repo, Some("src/main.rs"));
    let mut drift_intent = fx.intent.clone();
    drift_intent.build_source_commit = db_c;
    drift_intent.build_source_tree = db_t;
    let drift_pins = BridgePins {
        commit: dh_c,
        tree: dh_t,
        sha256: self_sha,
    };
    let err_drift =
        verify_bridge_identity(&drift_repo, &fx.env, &drift_pins, &drift_intent, b).unwrap_err();
    assert_eq!(
        (err_drift.status, err_drift.reason.as_str()),
        (DeployStatus::Refused, "bridge_source_drift:src/main.rs")
    );
}

#[test]
fn run_orig_reconcile_verifies_pinned_executable_cli_contract_and_rejects_faults() {
    let now = 1_796_562_336_487_i64;
    let mut fx = BridgeFixture::create("orig_rec", now - 10_000, now + 60_000);
    let exp = expected_reconcile(&fx.intent, &fx.prep_rec, &fx.inp.prep_sha);
    let exp_json = serde_json::to_string(&exp).unwrap();
    let script_path = fx.root.join("bin/orig-op");
    let script = format!(
        "#!/bin/sh\n\
         if [ \"$1\" != \"public-release\" ] || [ \"$2\" != \"reconcile-deployment\" ]; then exit 9; fi\n\
         if [ \"$3\" != \"--operator-commit\" ] || [ \"$4\" != \"{}\" ]; then exit 10; fi\n\
         if [ \"$9\" != \"--expected-preparation-sha256\" ] || [ \"${{10}}\" != \"{}\" ]; then exit 11; fi\n\
         printf '%s\\n' '{}'\n",
        fx.intent.operator_commit, fx.inp.prep_sha, exp_json
    );
    fs::write(&script_path, script.as_bytes()).unwrap();
    fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).unwrap();
    fx.intent.operator_sha256 = sha256_hex(script.as_bytes());
    let b = OperationBudget::new();

    // 1. Happy path verifies pinned sha256, invokes executable with exact CLI flags, and parses JSON.
    let got = run_orig_reconcile(
        &script_path,
        &fx.env,
        &fx.intent,
        &fx.prep_rec,
        &fx.inp.prep_sha,
        b,
    )
    .expect("pinned stand-in operator reconcile succeeds");
    assert_eq!(
        serde_json::to_value(&got).unwrap(),
        serde_json::to_value(&exp).unwrap()
    );

    // 2. Executable SHA-256 mismatch refused before execution.
    let mut wrong_sha = fx.intent.clone();
    wrong_sha.operator_sha256 = "0".repeat(64);
    let e_sha = run_orig_reconcile(
        &script_path,
        &fx.env,
        &wrong_sha,
        &fx.prep_rec,
        &fx.inp.prep_sha,
        b,
    )
    .unwrap_err();
    assert_eq!(e_sha.reason, "orig_operator_sha256_mismatch");

    // 3. Nonzero exit refused.
    let fail_bin = fx.root.join("bin/orig-fail");
    let fail_script = b"#!/bin/sh\nexit 2\n";
    fs::write(&fail_bin, fail_script).unwrap();
    fs::set_permissions(&fail_bin, fs::Permissions::from_mode(0o755)).unwrap();
    let mut fail_intent = fx.intent.clone();
    fail_intent.operator_sha256 = sha256_hex(fail_script);
    let e_nz = run_orig_reconcile(
        &fail_bin,
        &fx.env,
        &fail_intent,
        &fx.prep_rec,
        &fx.inp.prep_sha,
        b,
    )
    .unwrap_err();
    assert_eq!(e_nz.reason, "original_reconcile_failed");

    // 4. Invalid path (no leaf) refused.
    let e_path = run_orig_reconcile(
        Path::new("/"),
        &fx.env,
        &fx.intent,
        &fx.prep_rec,
        &fx.inp.prep_sha,
        b,
    )
    .unwrap_err();
    assert_eq!(e_path.reason, "orig_operator_path_invalid");
}
