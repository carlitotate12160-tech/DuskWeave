#![cfg(feature = "operator-tooling")]
//! Real Cargo-built operator binary integration tests exercising `dw-qualify` CLI branches.

#[cfg(target_os = "linux")]
#[path = "dw_qualify/public_release_cli.rs"]
mod public_release_cli;

#[cfg(target_os = "linux")]
#[path = "dw_qualify/deployment_cli.rs"]
mod deployment_cli;

#[cfg(target_os = "linux")]
#[path = "dw_qualify/candidate_bridge_cli.rs"]
mod candidate_bridge_cli;

#[cfg(target_os = "linux")]
#[path = "dw_qualify/dev_deploy_cli.rs"]
mod dev_deploy_cli;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct TempRoot(PathBuf);

fn create_exclusive_numbered(base: &Path, prefix: &str, seq: &AtomicUsize) -> PathBuf {
    for _ in 0..64 {
        let id = seq.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!("{prefix}-{id}"));
        match fs::create_dir(&dir) {
            Ok(()) => return dir,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => panic!("exclusive create_dir {} failed: {e}", dir.display()),
        }
    }
    panic!("exhausted exclusive temp root attempts");
}

impl TempRoot {
    fn new() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let prefix = format!("dw-qualify-cli-{}-{nanos}", std::process::id());
        Self(create_exclusive_numbered(
            &std::env::temp_dir(),
            &prefix,
            &NEXT,
        ))
    }

    fn write(&self, rel: &str, body: &str) {
        let path = self.0.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_dw_qualify(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_dw-qualify"))
        .args(args)
        .output()
        .expect("spawn dw-qualify binary")
}

#[test]
fn cli_valid_fixture_tree_reports_counts_and_exits_zero() {
    let root = TempRoot::new();
    root.write(
        "README.md",
        "# Title\n[self](#title)\n[ext](https://example.invalid)\n",
    );
    let out = run_dw_qualify(&["check-links", "--root", root.0.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("OK relative links: 1"), "{stdout}");
    assert!(stdout.contains("Broken relative links: 0"), "{stdout}");
    assert!(stdout.contains("Broken anchors: 0"), "{stdout}");
    assert!(
        stdout.contains("External links (not fetched): 1"),
        "{stdout}"
    );
    assert!(out.stderr.is_empty());
}

#[test]
fn cli_broken_link_and_anchor_report_issues_and_exit_one() {
    let root = TempRoot::new();
    root.write(
        "README.md",
        "# Heading\n[missing](absent.md)\n[bad](#absent)\n",
    );
    let out = run_dw_qualify(&["check-links", "--root", root.0.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Broken relative links: 1"), "{stdout}");
    assert!(stdout.contains("Broken anchors: 1"), "{stdout}");
    assert!(
        stdout.contains("BROKEN README.md:2 -> absent.md"),
        "{stdout}"
    );
    assert!(stdout.contains("ANCHOR README.md:3 -> #absent"), "{stdout}");
}

#[test]
fn cli_malformed_arguments_print_usage_and_exit_two() {
    for args in [&[][..], &["check-links"], &["other", "--root", "."]] {
        let out = run_dw_qualify(args);
        assert_eq!(out.status.code(), Some(2));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("usage: dw-qualify check-links --root DIRECTORY"),
            "{stderr}"
        );
    }
}

#[test]
fn cli_nonexistent_root_reports_io_failure_and_exit_two() {
    let root = TempRoot::new();
    let missing = root.0.join("does-not-exist");
    let out = run_dw_qualify(&["check-links", "--root", missing.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("link_check_io_failed"), "{stderr}");
}

#[test]
fn cli_temp_root_preserves_stale_collision() {
    let parent = TempRoot::new();
    let stale = parent.0.join("collide-0");
    fs::create_dir(&stale).unwrap();
    fs::write(stale.join("keep.txt"), b"keep").unwrap();
    let seq = AtomicUsize::new(0);
    let created = create_exclusive_numbered(&parent.0, "collide", &seq);
    assert_eq!(created, parent.0.join("collide-1"));
    assert_eq!(fs::read(stale.join("keep.txt")).unwrap(), b"keep");
}

#[cfg(not(target_os = "linux"))]
#[test]
fn cli_non_linux_public_release_refuses_unsupported_platform() {
    let out = run_dw_qualify(&["public-release", "verify"]);
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\"status\":\"REFUSED\""), "{stdout}");
    assert!(
        stdout.contains("\"reason\":\"unsupported_platform\""),
        "{stdout}"
    );
}

#[cfg(not(target_os = "linux"))]
#[test]
fn cli_non_linux_dev_deploy_refuses_unsupported_platform() {
    let out = run_dw_qualify(&[
        "dev-deploy",
        "--input",
        "/etc/duskweave/m1/dev-host-deploy/request.json",
    ]);
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\"status\":\"REFUSED\""), "{stdout}");
    assert!(
        stdout.contains("\"reason\":\"unsupported_platform\""),
        "{stdout}"
    );
}
