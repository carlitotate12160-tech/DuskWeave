//! Linux-only real CLI integration tests for `dw-qualify public-release`.

use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct ProtectedCliRoot(PathBuf);

fn is_protected_chain(path: &Path) -> bool {
    let euid = rustix::process::geteuid().as_raw();
    path.ancestors().all(|anc| {
        let Ok(md) = fs::symlink_metadata(anc) else {
            return false;
        };
        md.is_dir() && (md.uid() == 0 || md.uid() == euid) && (md.mode() & 0o022) == 0
    })
}

fn protected_cli_base() -> PathBuf {
    let candidates: [Option<OsString>; 4] = [
        std::env::var_os("DW_TEST_PROTECTED_TMPDIR"),
        std::env::var_os("HOME"),
        std::env::var_os("XDG_RUNTIME_DIR"),
        option_env!("CARGO_TARGET_TMPDIR").map(OsString::from),
    ];
    for cand in candidates.into_iter().flatten() {
        let path = PathBuf::from(cand);
        if is_protected_chain(&path) {
            return path;
        }
    }
    panic!("no protected ancestor base directory available for CLI custody fixture");
}

impl ProtectedCliRoot {
    fn new(label: &str) -> Self {
        let base = protected_cli_base();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        for _ in 0..64 {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = base.join(format!(
                "dw-cli-{label}-{}-{nanos}-{id}",
                std::process::id()
            ));
            match fs::create_dir(&dir) {
                Ok(()) => {
                    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
                    return Self(dir);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("exclusive create_dir {} failed: {e}", dir.display()),
            }
        }
        panic!("exhausted exclusive CLI fixture dir attempts");
    }
}

fn make_writable_tree(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for p in entries.flatten().map(|e| e.path()) {
        if let Ok(md) = fs::symlink_metadata(&p) {
            let mode = if md.is_dir() { 0o755 } else { 0o644 };
            if !md.file_type().is_symlink() {
                let _ = fs::set_permissions(&p, fs::Permissions::from_mode(mode));
            }
            if md.is_dir() {
                make_writable_tree(&p);
            }
        }
    }
}

impl Drop for ProtectedCliRoot {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
        make_writable_tree(&self.0);
        let _ = fs::remove_dir_all(&self.0);
    }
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

struct BundleFixture {
    desc_sha: String,
    commit: &'static str,
    tree: &'static str,
    img: &'static str,
    pem: Vec<u8>,
}

fn populate_valid_bundle(pkg: &Path) -> BundleFixture {
    let genai = pkg.join("third_party/genai");
    fs::create_dir_all(&genai).unwrap();
    for d in [pkg, &pkg.join("third_party"), &genai] {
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
        "release_baseline_commit": "3da64de9df947ba5dbc4486dc51408b4939b5b93",
        "release_baseline_tree": "65be81af04354a5d443997ffacbb8d43b7a96355",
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
    BundleFixture {
        desc_sha,
        commit,
        tree,
        img,
        pem,
    }
}

fn verify_bundle_cmd(pkg: &Path, f: &BundleFixture) -> std::process::Output {
    clean_cmd()
        .args([
            "public-release",
            "verify",
            "--package-dir",
            pkg.to_str().unwrap(),
            "--expected-descriptor-sha256",
            &f.desc_sha,
            "--expected-commit",
            f.commit,
            "--expected-tree",
            f.tree,
            "--expected-driver-commit",
            f.commit,
            "--expected-driver-tree",
            f.tree,
            "--expected-image-digest",
            f.img,
        ])
        .output()
        .unwrap()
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
        let out = clean_cmd().args(args).output().unwrap();
        assert_ne!(out.status.code(), Some(0), "expected nonzero for {args:?}");
    }
}

#[test]
fn cli_public_release_package_refuses_forbidden_env_and_overlapping_paths() {
    let root = ProtectedCliRoot::new("pkg-env");
    let abs = root.0.to_str().unwrap();
    let out_overlap = clean_cmd()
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
        .unwrap();
    assert_eq!(out_overlap.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out_overlap.stdout).contains("\"status\":\"REFUSED\""));

    let out_env = clean_cmd()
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
        .unwrap();
    assert_eq!(out_env.status.code(), Some(1));
    let stdout_env = String::from_utf8_lossy(&out_env.stdout);
    assert!(stdout_env.contains("\"status\":\"REFUSED\""));
    assert!(!stdout_env.contains("sk-sentinel-not-real"));
}

#[test]
fn cli_public_release_verify_accepts_valid_bundle_and_refuses_tamper_or_synthetic() {
    let root = ProtectedCliRoot::new("verify-ok");
    let pkg = root.0.join("bundle");
    let f = populate_valid_bundle(&pkg);

    let out = verify_bundle_cmd(&pkg, &f);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("\"status\":\"BUNDLE_VERIFIED\""), "{s}");

    fs::set_permissions(
        pkg.join("cacert-2026-11-05.pem"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    let mut bad_pem = f.pem.clone();
    bad_pem[0] ^= 0xff;
    write_mode(&pkg.join("cacert-2026-11-05.pem"), &bad_pem, 0o444);
    let out_bad = verify_bundle_cmd(&pkg, &f);
    assert_eq!(out_bad.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out_bad.stdout).contains("\"status\":\"REFUSED\""));
}

#[test]
fn cli_public_release_verify_refuses_old_baseline_with_matching_hash() {
    let root = ProtectedCliRoot::new("old-base");
    let pkg = root.0.join("bundle");
    let mut f = populate_valid_bundle(&pkg);
    let desc_path = pkg.join("release-descriptor.json");
    let mut raw: serde_json::Value =
        serde_json::from_slice(&fs::read(&desc_path).unwrap()).unwrap();
    raw["release_baseline_commit"] = serde_json::json!("fda3c043ef5a4988f8cb94f5be760d01a6a58d39");
    raw["release_baseline_tree"] = serde_json::json!("163c1bb855594cd551fe17e7e13a2c1c0c5f14e9");
    let mut new_bytes = serde_json::to_vec_pretty(&raw).unwrap();
    new_bytes.push(b'\n');
    f.desc_sha = sha256_lower(&new_bytes);
    fs::set_permissions(&desc_path, fs::Permissions::from_mode(0o644)).unwrap();
    write_mode(&desc_path, &new_bytes, 0o444);

    let out = verify_bundle_cmd(&pkg, &f);
    assert_eq!(out.status.code(), Some(1));
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(
        s.contains("\"status\":\"REFUSED\"")
            && s.contains("\"reason\":\"descriptor_baseline_refused\""),
        "{s}"
    );
}

#[test]
fn cli_public_release_verify_and_package_refuse_unsafe_grandparent() {
    let root = ProtectedCliRoot::new("unsafe-gp");
    let gp = root.0.join("gp_0777");
    let parent = gp.join("parent");
    let pkg = parent.join("bundle");
    fs::create_dir_all(&pkg).unwrap();
    let f = populate_valid_bundle(&pkg);
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&gp, fs::Permissions::from_mode(0o777)).unwrap();

    let out = verify_bundle_cmd(&pkg, &f);
    assert_eq!(
        out.status.code(),
        Some(1),
        "unsafe grandparent must refuse: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(
        s.contains("\"status\":\"REFUSED\"") && s.contains("unprotected_directory"),
        "{s}"
    );

    let src = gp.join("src");
    let art = gp.join("art");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&art).unwrap();
    let pkg_out = parent.join("pkg-out");
    let out_pkg = clean_cmd()
        .args([
            "public-release",
            "package",
            "--source-root",
            src.to_str().unwrap(),
            "--artifact-dir",
            art.to_str().unwrap(),
            "--package-dir",
            pkg_out.to_str().unwrap(),
            "--image-ref",
            "dw-public:r1",
            "--image-digest",
            f.img,
            "--expected-commit",
            f.commit,
            "--expected-tree",
            f.tree,
            "--expected-driver-commit",
            f.commit,
            "--expected-driver-tree",
            f.tree,
        ])
        .output()
        .unwrap();
    assert_eq!(out_pkg.status.code(), Some(1));
    let sp = String::from_utf8_lossy(&out_pkg.stdout);
    assert!(
        sp.contains("\"status\":\"REFUSED\"") && sp.contains("unprotected_directory"),
        "{sp}"
    );

    let ok_src = root.0.join("ok-src");
    let ok_art = root.0.join("ok-art");
    let ok_pkg = root.0.join("ok-pkg");
    fs::create_dir_all(&ok_src).unwrap();
    fs::create_dir_all(&ok_art).unwrap();
    let out_pkg2 = clean_cmd()
        .args([
            "public-release",
            "package",
            "--source-root",
            ok_src.to_str().unwrap(),
            "--artifact-dir",
            ok_art.to_str().unwrap(),
            "--package-dir",
            ok_pkg.to_str().unwrap(),
            "--image-ref",
            "dw-public:r1",
            "--image-digest",
            f.img,
            "--expected-commit",
            f.commit,
            "--expected-tree",
            f.tree,
            "--expected-driver-commit",
            f.commit,
            "--expected-driver-tree",
            f.tree,
        ])
        .output()
        .unwrap();
    assert_eq!(out_pkg2.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out_pkg2.stdout).contains("\"status\":\"REFUSED\""));
}
