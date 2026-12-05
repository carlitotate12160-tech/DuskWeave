//! Isolated synthetic Git repository fixture builder and caller-preservation regression test.

use super::super::super::descriptor::sha256_hex;
use super::deployment_harness::{
    ChildRunSpec, canonical_test_name, emit_completion_witness, run_exact_child_with_witness,
};
use super::deployment_resources::OwnedTempDir;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const GIT_ISO_TARGET_ENV: &str = "TEST_PDC_GIT_ISO_TARGET";
const FIXED_GIT_PATH: &str = "/usr/bin:/bin";

pub(super) fn run_git(dir: &Path, args: &[&str], date: &str) -> String {
    let out = Command::new("/usr/bin/git")
        .env_clear()
        .current_dir(dir)
        .env("PATH", FIXED_GIT_PATH)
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
        .expect("git invocation");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

pub(super) fn init_git_repo(
    dir: &Path,
    flavor: &str,
    base_date: &str,
    cand_date: &str,
) -> (String, String, String) {
    fs::create_dir_all(dir.join("src/bin/dw-qualify")).expect("mkdir src");
    fs::write(
        dir.join("Cargo.toml"),
        format!("[package]\nname=\"dw-test-{flavor}\"\nversion=\"0.0.0\"\n"),
    )
    .expect("cargo toml");
    fs::write(
        dir.join("src/bin/dw-qualify/main.rs"),
        format!("fn main() {{ /* {flavor}-base */ }}\n"),
    )
    .expect("main.rs");
    run_git(dir, &["init", "-q"], base_date);
    run_git(dir, &["add", "."], base_date);
    run_git(
        dir,
        &["commit", "-q", "-m", &format!("{flavor}-base")],
        base_date,
    );
    let base_commit = run_git(dir, &["rev-parse", "HEAD"], base_date);
    fs::write(
        dir.join("src/bin/dw-qualify/main.rs"),
        format!("fn main() {{ /* {flavor}-cand */ }}\n"),
    )
    .expect("update main");
    run_git(dir, &["add", "src/bin/dw-qualify/main.rs"], cand_date);
    run_git(
        dir,
        &["commit", "-q", "-m", &format!("{flavor}-cand")],
        cand_date,
    );
    let head_commit = run_git(dir, &["rev-parse", "HEAD"], cand_date);
    let head_tree = run_git(dir, &["rev-parse", "HEAD^{tree}"], cand_date);
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o755));
    (base_commit, head_commit, head_tree)
}

fn snapshot_repo_state(repo: &Path) -> (String, String, String, String, Vec<u8>) {
    let head = run_git(repo, &["rev-parse", "HEAD"], "1700000000 +0000");
    let tree = run_git(repo, &["rev-parse", "HEAD^{tree}"], "1700000000 +0000");
    let status = run_git(repo, &["status", "--porcelain"], "1700000000 +0000");
    let idx_sha = sha256_hex(&fs::read(repo.join(".git/index")).expect("read caller index"));
    let main_bytes = fs::read(repo.join("src/bin/dw-qualify/main.rs")).expect("read caller main");
    (head, tree, status, idx_sha, main_bytes)
}

#[test]
fn git_fixture_builder_ignores_inherited_git_env_and_preserves_caller_repo() {
    let fn_name = "git_fixture_builder_ignores_inherited_git_env_and_preserves_caller_repo";
    let exact = canonical_test_name(module_path!(), fn_name);
    if let Ok(target) = std::env::var(GIT_ISO_TARGET_ENV) {
        let dir = PathBuf::from(target);
        let (base, head, tree) = init_git_repo(&dir, "iso", "1700000100 +0000", "1700000200 +0000");
        assert_ne!(base, head);
        assert_eq!(tree.len(), 40);
        emit_completion_witness(&exact);
        return;
    }

    let tmp = OwnedTempDir::new("git_iso");
    let caller_repo = tmp.path().join("caller-repo");
    let fixture_dir = tmp.path().join("fixture-repo");
    let poison_cfg = tmp.path().join("poison.gitconfig");
    init_git_repo(
        &caller_repo,
        "caller",
        "1700000010 +0000",
        "1700000020 +0000",
    );
    fs::write(
        &poison_cfg,
        "[core]\n\thooksPath = /nonexistent/dw-poison-hooks\n[user]\n\tname = poison-author\n[commit]\n\tgpgsign = true\n",
    )
    .expect("write poison gitconfig");
    let before = snapshot_repo_state(&caller_repo);

    let target_s = fixture_dir.to_string_lossy().into_owned();
    let git_dir_s = caller_repo.join(".git").to_string_lossy().into_owned();
    let work_tree_s = caller_repo.to_string_lossy().into_owned();
    let index_s = caller_repo
        .join(".git/index")
        .to_string_lossy()
        .into_owned();
    let poison_s = poison_cfg.to_string_lossy().into_owned();
    let spec = ChildRunSpec {
        exact_name: &exact,
        label: "git_iso",
        use_sudo: false,
        extra_env: &[
            (GIT_ISO_TARGET_ENV, &target_s),
            ("GIT_DIR", &git_dir_s),
            ("GIT_WORK_TREE", &work_tree_s),
            ("GIT_INDEX_FILE", &index_s),
            ("GIT_CONFIG_GLOBAL", &poison_s),
            ("GIT_CONFIG_COUNT", "1"),
            ("GIT_CONFIG_KEY_0", "user.name"),
            ("GIT_CONFIG_VALUE_0", "poison-env-author"),
        ],
        timeout: Duration::from_secs(30),
    };
    run_exact_child_with_witness(&spec, true).expect("isolated git fixture child succeeds");

    let after = snapshot_repo_state(&caller_repo);
    assert_eq!(
        before, after,
        "caller repo HEAD/tree/status/index/worktree must be untouched"
    );
    assert!(
        fixture_dir.join(".git").is_dir(),
        "fixture has its own .git"
    );
    let toplevel = run_git(
        &fixture_dir,
        &["rev-parse", "--show-toplevel"],
        "1700000000 +0000",
    );
    assert_eq!(
        fs::canonicalize(&toplevel).expect("canon toplevel"),
        fs::canonicalize(&fixture_dir).expect("canon fixture")
    );
    let log = run_git(
        &fixture_dir,
        &["log", "--format=%an:%s"],
        "1700000000 +0000",
    );
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines, vec!["dw-test:iso-cand", "dw-test:iso-base"]);
}
