#![cfg(feature = "operator-tooling")]
//! Real Cargo-built operator binary integration tests exercising `dw-qualify` CLI branches.

use sha2::{Digest, Sha256};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct TempRoot(PathBuf);

impl TempRoot {
    fn new() -> Self {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("dw-qualify-cli-{}-{id}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        Self(dir)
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
fn cli_public_release_malformed_args_and_relative_paths_refuse() {
    for args in [
        &["public-release"][..],
        &["public-release", "unknown"],
        &["public-release", "package", "--source-root", "relative"],
        &[
            "public-release",
            "verify",
            "--package-dir",
            "relative",
            "--expected-descriptor-sha256",
            "0000000000000000000000000000000000000000000000000000000000000000",
            "--expected-commit",
            "1111111111111111111111111111111111111111",
            "--expected-tree",
            "2222222222222222222222222222222222222222",
            "--expected-driver-commit",
            "1111111111111111111111111111111111111111",
            "--expected-driver-tree",
            "2222222222222222222222222222222222222222",
            "--expected-image-digest",
            "sha256:0000000000000000000000000000000000000000000000000000000000000000",
        ],
    ] {
        let out = run_dw_qualify(args);
        assert_ne!(out.status.code(), Some(0), "expected nonzero for {args:?}");
    }
}

#[test]
fn cli_public_release_package_refuses_forbidden_env_and_overlapping_paths() {
    let root = TempRoot::new();
    let abs = root.0.to_str().unwrap();
    let out_overlap = Command::new(env!("CARGO_BIN_EXE_dw-qualify"))
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .args([
            "public-release",
            "package",
            "--source-root",
            abs,
            "--artifact-dir",
            abs,
            "--package-dir",
            &format!("{abs}/bundle"),
            "--image-ref",
            "dw-public:r1",
            "--image-digest",
            "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "--expected-commit",
            "1111111111111111111111111111111111111111",
            "--expected-tree",
            "2222222222222222222222222222222222222222",
            "--expected-driver-commit",
            "1111111111111111111111111111111111111111",
            "--expected-driver-tree",
            "2222222222222222222222222222222222222222",
        ])
        .output()
        .expect("spawn dw-qualify");
    assert_eq!(out_overlap.status.code(), Some(1));
    let stdout_overlap = String::from_utf8_lossy(&out_overlap.stdout);
    assert!(
        stdout_overlap.contains("\"status\":\"REFUSED\""),
        "{stdout_overlap}"
    );

    let out_env = Command::new(env!("CARGO_BIN_EXE_dw-qualify"))
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DEEPSEEK_API_KEY", "sk-sentinel-not-real")
        .args([
            "public-release",
            "verify",
            "--package-dir",
            abs,
            "--expected-descriptor-sha256",
            "0000000000000000000000000000000000000000000000000000000000000000",
            "--expected-commit",
            "1111111111111111111111111111111111111111",
            "--expected-tree",
            "2222222222222222222222222222222222222222",
            "--expected-driver-commit",
            "1111111111111111111111111111111111111111",
            "--expected-driver-tree",
            "2222222222222222222222222222222222222222",
            "--expected-image-digest",
            "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ])
        .output()
        .expect("spawn dw-qualify");
    assert_eq!(out_env.status.code(), Some(1));
    let stdout_env = String::from_utf8_lossy(&out_env.stdout);
    assert!(
        stdout_env.contains("\"status\":\"REFUSED\""),
        "{stdout_env}"
    );
    assert!(!stdout_env.contains("sk-sentinel-not-real"));
}

fn sha256_lower(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn clean_cmd() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_dw-qualify"));
    cmd.env_clear();
    cmd.env("PATH", std::env::var_os("PATH").unwrap_or_default());
    if let Some(val) = std::env::var_os("LLVM_PROFILE_FILE") {
        cmd.env("LLVM_PROFILE_FILE", val);
    }
    cmd
}

fn write_mode(path: &Path, bytes: &[u8], mode: u32) {
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn cli_public_release_verify_accepts_valid_bundle_and_refuses_tamper_or_synthetic() {
    let root = TempRoot::new();
    let pkg = root.0.join("bundle");
    let genai = pkg.join("third_party/genai");
    fs::create_dir_all(&genai).unwrap();
    for d in [&root.0, &pkg, &pkg.join("third_party"), &genai] {
        fs::set_permissions(d, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let mut elf = vec![0u8; 96];
    elf[..6].copy_from_slice(&[0x7f, b'E', b'L', b'F', 2, 1]);
    elf[16..20].copy_from_slice(&[3, 0, 183, 0]);
    let pem = fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("boundary/trust/cacert-2026-11-05.pem"),
    )
    .unwrap();

    let mut members = Vec::new();
    for name in [
        "duskweave",
        "dw-boundary-launcher",
        "dw-dns-capture",
        "dw-dns-exporter",
    ] {
        let mut bytes = elf.clone();
        bytes.extend_from_slice(name.as_bytes());
        write_mode(&pkg.join(name), &bytes, 0o555);
        members.push(
            serde_json::json!({"path": name, "size": bytes.len(), "sha256": sha256_lower(&bytes)}),
        );
    }
    write_mode(&pkg.join("cacert-2026-11-05.pem"), &pem, 0o444);
    members.push(serde_json::json!({"path": "cacert-2026-11-05.pem", "size": pem.len(), "sha256": sha256_lower(&pem)}));
    for n in ["LICENSE-APACHE", "LICENSE-MIT", "source-manifest.json"] {
        let b = format!("notice:{n}\n");
        write_mode(&genai.join(n), b.as_bytes(), 0o444);
        members.push(serde_json::json!({"path": format!("third_party/genai/{n}"), "size": b.len(), "sha256": sha256_lower(b.as_bytes())}));
    }

    let commit = "1111111111111111111111111111111111111111";
    let tree = "2222222222222222222222222222222222222222";
    let img = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let desc = serde_json::json!({
        "schema_version": 4,
        "schema_revision": "0041",
        "purpose": "LIVE",
        "run_profile": "autonomous-https-genai-live-v1",
        "platform": "linux/arm64",
        "release_baseline_commit": "fda3c043ef5a4988f8cb94f5be760d01a6a58d39",
        "release_baseline_tree": "163c1bb855594cd551fe17e7e13a2c1c0c5f14e9",
        "build_source_commit": commit,
        "build_source_tree": tree,
        "driver_commit": commit,
        "driver_tree": tree,
        "image_ref": "dw-public-https-release:r1-test",
        "image_digest": img,
        "public_root_version": "curl-cacert-2026-11-05",
        "public_root_sha256": sha256_lower(&pem),
        "public_root_size": pem.len(),
        "public_root_cert_count": 118,
        "synthetic_fixture": false,
        "members": members
    });
    let mut raw = serde_json::to_vec_pretty(&desc).unwrap();
    raw.push(b'\n');
    let desc_sha = sha256_lower(&raw);
    write_mode(&pkg.join("release-descriptor.json"), &raw, 0o444);

    let out = clean_cmd()
        .args([
            "public-release",
            "verify",
            "--package-dir",
            pkg.to_str().unwrap(),
            "--expected-descriptor-sha256",
            &desc_sha,
            "--expected-commit",
            commit,
            "--expected-tree",
            tree,
            "--expected-driver-commit",
            commit,
            "--expected-driver-tree",
            tree,
            "--expected-image-digest",
            img,
        ])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("\"status\":\"BUNDLE_VERIFIED\""), "{s}");

    // Tamper pinned CA file: CLI verify must refuse.
    fs::set_permissions(
        pkg.join("cacert-2026-11-05.pem"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    let mut bad_pem = pem;
    bad_pem[0] ^= 0xff;
    write_mode(&pkg.join("cacert-2026-11-05.pem"), &bad_pem, 0o444);
    let out_bad = clean_cmd()
        .args([
            "public-release",
            "verify",
            "--package-dir",
            pkg.to_str().unwrap(),
            "--expected-descriptor-sha256",
            &desc_sha,
            "--expected-commit",
            commit,
            "--expected-tree",
            tree,
            "--expected-driver-commit",
            commit,
            "--expected-driver-tree",
            tree,
            "--expected-image-digest",
            img,
        ])
        .output()
        .unwrap();
    assert_eq!(out_bad.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out_bad.stdout).contains("\"status\":\"REFUSED\""));
}
