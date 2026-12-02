//! Owner-local deterministic regressions for public HTTPS release packaging and verification.

use super::custody::FaultStage;
use super::descriptor::{
    ExpectedVerifyPins, IdentityPins, MAX_DESCRIPTOR_BYTES, PUBLIC_ROOT_SHA256, PUBLIC_ROOT_SIZE,
    PUBLIC_ROOT_SOURCE_REL, RELEASE_BASELINE_COMMIT, RELEASE_BASELINE_TREE, parse_and_validate,
    sha256_hex,
};
use super::package::{package_release, verify_release};
use super::source::SourceBaseline;
use super::{
    PackageOptions, PackageRequest, allowed_uids, check_non_overlapping, is_forbidden_env_key,
    parse_flags, validate_abs_path,
};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
type FaultSlot = Option<(FaultStage, &'static str)>;
thread_local! { static FAULT_SLOT: std::cell::RefCell<FaultSlot> = const { std::cell::RefCell::new(None) }; }

pub(super) fn fault_hit(stage: FaultStage, leaf: &str) -> bool {
    FAULT_SLOT.with(|c| *c.borrow() == Some((stage, leaf)))
}

fn with_fault<R>(stage: FaultStage, leaf: &'static str, f: impl FnOnce() -> R) -> R {
    struct Reset(FaultSlot);
    impl Drop for Reset {
        fn drop(&mut self) {
            FAULT_SLOT.with(|c| *c.borrow_mut() = self.0);
        }
    }
    let _guard = Reset(FAULT_SLOT.with(|c| c.borrow_mut().replace((stage, leaf))));
    f()
}

struct TempWorkspace(PathBuf);

impl TempWorkspace {
    fn new(label: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("dw-pubrel-{label}-{}-{id}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        Self(dir)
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

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
        make_writable_tree(&self.0);
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn synthetic_elf_aarch64(payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; 64];
    out[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    out[16..24].copy_from_slice(&[2, 0, 183, 0, 1, 0, 0, 0]);
    out[40..42].copy_from_slice(&64u16.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

fn real_pinned_pem() -> Vec<u8> {
    fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join(PUBLIC_ROOT_SOURCE_REL)).unwrap()
}

const GIT_ENV: [(&str, &str); 4] = [
    ("PATH", "/usr/bin:/bin"),
    ("LC_ALL", "C"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
];

fn git_run(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("/usr/bin/git")
        .env_clear()
        .envs(GIT_ENV)
        .args(["-C", repo.to_str().unwrap()])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?} failed");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

struct RepoFixture {
    src: PathBuf,
    art: PathBuf,
    base_commit: String,
    base_tree: String,
    head_commit: String,
    head_tree: String,
}

fn setup_repo_and_artifacts(root: &Path) -> RepoFixture {
    let src = root.join("src");
    let art = root.join("art");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&art).unwrap();
    fs::set_permissions(&src, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&art, fs::Permissions::from_mode(0o755)).unwrap();

    for bin in [
        "duskweave",
        "dw-boundary-launcher",
        "dw-dns-capture",
        "dw-dns-exporter",
    ] {
        let p = art.join(bin);
        fs::write(&p, synthetic_elf_aarch64(bin.as_bytes())).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o555)).unwrap();
    }

    for rel_dir in [
        "boundary",
        "boundary/trust",
        "third_party",
        "third_party/genai",
    ] {
        let d = src.join(rel_dir);
        fs::create_dir_all(&d).unwrap();
        fs::set_permissions(&d, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let pem_path = src.join(PUBLIC_ROOT_SOURCE_REL);
    fs::write(&pem_path, real_pinned_pem()).unwrap();
    fs::set_permissions(&pem_path, fs::Permissions::from_mode(0o644)).unwrap();

    let genai_dir = src.join("third_party/genai");
    for notice in ["LICENSE-APACHE", "LICENSE-MIT", "source-manifest.json"] {
        let np = genai_dir.join(notice);
        fs::write(&np, format!("notice:{notice}\n")).unwrap();
        fs::set_permissions(&np, fs::Permissions::from_mode(0o644)).unwrap();
    }
    fs::write(src.join("Cargo.toml"), "[package]\nname = \"dw\"\n").unwrap();

    git_run(&src, &["init", "-q"]);
    git_run(
        &src,
        &["config", "user.email", "release-test@duskweave.invalid"],
    );
    git_run(&src, &["config", "user.name", "Release Test"]);
    git_run(&src, &["add", "."]);
    git_run(&src, &["commit", "-q", "-m", "baseline"]);
    let base_commit = git_run(&src, &["rev-parse", "HEAD"]);
    let base_tree = git_run(&src, &["rev-parse", "HEAD^{tree}"]);

    let allowed_file = src.join("src/bin/dw-qualify/public_release.rs");
    fs::create_dir_all(allowed_file.parent().unwrap()).unwrap();
    fs::write(&allowed_file, "// candidate tooling\n").unwrap();
    git_run(&src, &["add", "."]);
    git_run(&src, &["commit", "-q", "-m", "candidate"]);
    let head_commit = git_run(&src, &["rev-parse", "HEAD"]);
    let head_tree = git_run(&src, &["rev-parse", "HEAD^{tree}"]);

    RepoFixture {
        src,
        art,
        base_commit,
        base_tree,
        head_commit,
        head_tree,
    }
}

#[test]
fn real_pinned_pem_matches_constants() {
    let pem = real_pinned_pem();
    assert_eq!(pem.len() as u64, PUBLIC_ROOT_SIZE);
    assert_eq!(sha256_hex(&pem), PUBLIC_ROOT_SHA256);
}

fn make_req<'a>(f: &'a RepoFixture, pkg: &'a Path) -> PackageRequest<'a> {
    PackageRequest {
        source_root: &f.src,
        artifact_dir: &f.art,
        package_dir: pkg,
        image_ref: "dw-public:r1",
        image_digest: "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        pins: IdentityPins {
            build_source_commit: &f.head_commit,
            build_source_tree: &f.head_tree,
            driver_commit: &f.head_commit,
            driver_tree: &f.head_tree,
        },
    }
}

fn base_opts<'a>(f: &'a RepoFixture, stop: &'a Path) -> PackageOptions<'a> {
    PackageOptions {
        expected_uids: None,
        stop_at: Some(stop),
        baseline: SourceBaseline {
            commit: &f.base_commit,
            tree: &f.base_tree,
        },
        synthetic_fixture: false,
    }
}

#[test]
fn package_then_verify_round_trip_and_tamper_refusal() {
    let ws = TempWorkspace::new("roundtrip");
    let f = setup_repo_and_artifacts(&ws.0);
    let pkg = ws.0.join("bundle");
    let img = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let prep = package_release(&make_req(&f, &pkg), &base_opts(&f, &ws.0)).expect("pkg");
    assert_eq!(prep.status, "BUNDLE_PREPARED");
    assert!(
        !prep.image_host_qualification_established && prep.descriptor_bytes <= MAX_DESCRIPTOR_BYTES
    );

    let pins = ExpectedVerifyPins {
        expected_descriptor_sha256: &prep.descriptor_sha256,
        expected_commit: &f.head_commit,
        expected_tree: &f.head_tree,
        expected_driver_commit: &f.head_commit,
        expected_driver_tree: &f.head_tree,
        expected_image_digest: img,
    };
    let verified = verify_release(&pkg, &pins, None, Some(&ws.0), false).expect("verify");
    assert_eq!(verified.status, "BUNDLE_VERIFIED");
    assert_eq!(verified.descriptor_sha256, prep.descriptor_sha256);
    assert!(!verified.image_host_qualification_established);

    let target_bin = pkg.join("duskweave");
    fs::set_permissions(&target_bin, fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(&target_bin, synthetic_elf_aarch64(b"tampered")).unwrap();
    fs::set_permissions(&target_bin, fs::Permissions::from_mode(0o555)).unwrap();
    let r = verify_release(&pkg, &pins, None, Some(&ws.0), false)
        .unwrap_err()
        .reason;
    assert!(
        r.starts_with("member_size_mismatch:") || r.starts_with("member_digest_mismatch:"),
        "{r}"
    );
}

#[test]
fn descriptor_rejects_duplicate_keys_unknown_fields_bad_pins_and_synthetic_default() {
    let h = "b".repeat(64);
    let c1 = "1111111111111111111111111111111111111111";
    let c2 = "2222222222222222222222222222222222222222";
    let mut members: Vec<_> = [
        "duskweave",
        "dw-boundary-launcher",
        "dw-dns-capture",
        "dw-dns-exporter",
        "third_party/genai/LICENSE-APACHE",
        "third_party/genai/LICENSE-MIT",
        "third_party/genai/source-manifest.json",
    ]
    .into_iter()
    .map(|p| serde_json::json!({"path": p, "size": 10, "sha256": h}))
    .collect();
    members.insert(4, serde_json::json!({"path": "cacert-2026-11-05.pem", "size": PUBLIC_ROOT_SIZE, "sha256": PUBLIC_ROOT_SHA256}));
    let text = serde_json::json!({
        "schema_version": 4, "schema_revision": "0041", "purpose": "LIVE",
        "run_profile": "autonomous-https-genai-live-v1", "platform": "linux/arm64",
        "release_baseline_commit": RELEASE_BASELINE_COMMIT, "release_baseline_tree": RELEASE_BASELINE_TREE,
        "build_source_commit": c1, "build_source_tree": c2, "driver_commit": c1, "driver_tree": c2,
        "image_ref": "dw-public:r1", "image_digest": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "public_root_version": "curl-cacert-2026-11-05", "public_root_sha256": PUBLIC_ROOT_SHA256,
        "public_root_size": PUBLIC_ROOT_SIZE, "public_root_cert_count": 118,
        "synthetic_fixture": false, "members": members
    }).to_string();
    assert!(parse_and_validate(text.as_bytes(), false).is_ok());

    for (from, to) in [
        (
            "\"purpose\":\"LIVE\"",
            "\"purpose\":\"LIVE\",\"purpose\":\"LIVE\"",
        ),
        ("\"purpose\":\"LIVE\"", "\"purpose\":\"LIVE\",\"extra\":1"),
        (
            "\"platform\":\"linux/arm64\"",
            "\"platform\":\"linux/amd64\"",
        ),
        ("\"schema_version\":4", "\"schema_version\":3"),
        (
            "\"driver_commit\":\"1111111111111111111111111111111111111111\"",
            "\"driver_commit\":\"2222222222222222222222222222222222222222\"",
        ),
    ] {
        assert!(
            parse_and_validate(text.replacen(from, to, 1).as_bytes(), false).is_err(),
            "{to}"
        );
    }
    let syn = text.replacen(
        "\"synthetic_fixture\":false",
        "\"synthetic_fixture\":true",
        1,
    );
    assert!(parse_and_validate(syn.as_bytes(), false).is_err());
    assert!(parse_and_validate(syn.as_bytes(), true).is_ok());
}

#[test]
fn custody_faults_and_symlink_or_cargo_rejections() {
    let ws = TempWorkspace::new("faults");
    let f = setup_repo_and_artifacts(&ws.0);
    let opts = base_opts(&f, &ws.0);

    let err = with_fault(FaultStage::Fsync, "release-descriptor.json", || {
        package_release(&make_req(&f, &ws.0.join("bundle-fsync-fail")), &opts)
    })
    .unwrap_err();
    assert_eq!(err.status.as_str(), "INCOMPLETE");
    assert_eq!(err.reason, "custody_fsync_failed");

    let cargo_dir = f.src.join(".cargo");
    fs::create_dir_all(&cargo_dir).unwrap();
    fs::write(cargo_dir.join("config.toml"), "[net]\noffline=false\n").unwrap();
    assert_eq!(
        pkg_err(&f, &ws.0, "bundle-cargo", &opts),
        "candidate_cargo_config_present"
    );
    fs::remove_dir_all(&cargo_dir).unwrap();

    let bin_path = f.art.join("duskweave");
    let real_bin = ws.0.join("real-bin");
    fs::rename(&bin_path, &real_bin).unwrap();
    symlink(&real_bin, &bin_path).unwrap();
    assert!(pkg_err(&f, &ws.0, "bundle-sym", &opts).starts_with("protected_open_failed:"));
}

fn pkg_err(f: &RepoFixture, ws: &Path, leaf: &str, opts: &PackageOptions<'_>) -> String {
    let p = ws.join(leaf);
    package_release(&make_req(f, &p), opts).unwrap_err().reason
}

fn ver_err(p: &Path, pins: &ExpectedVerifyPins<'_>, uids: Option<&[u32]>, stop: &Path) -> String {
    verify_release(p, pins, uids, Some(stop), true)
        .unwrap_err()
        .reason
}

#[test]
fn custody_short_write_dir_fsync_wrong_uid_mode_hardlink_elf_and_inventory_refusals() {
    let ws = TempWorkspace::new("custody2");
    let f = setup_repo_and_artifacts(&ws.0);
    let opts = base_opts(&f, &ws.0);

    let p_short = ws.0.join("b-short");
    let e = with_fault(FaultStage::ShortWrite, "duskweave", || {
        package_release(&make_req(&f, &p_short), &opts)
    })
    .unwrap_err();
    assert_eq!(e.status.as_str(), "INCOMPLETE");
    assert!(!p_short.join("release-descriptor.json").exists());

    let p_dirsync = ws.0.join("b-dirsync");
    let e = with_fault(FaultStage::DirFsync, "release-descriptor.json", || {
        package_release(&make_req(&f, &p_dirsync), &opts)
    })
    .unwrap_err();
    assert_eq!(e.status.as_str(), "INCOMPLETE");

    let p_ok = ws.0.join("b-ok");
    let prep = package_release(&make_req(&f, &p_ok), &opts).unwrap();
    assert_eq!(pkg_err(&f, &ws.0, "b-ok", &opts), "package_dir_collision");

    let pins = ExpectedVerifyPins {
        expected_descriptor_sha256: &prep.descriptor_sha256,
        expected_commit: &f.head_commit,
        expected_tree: &f.head_tree,
        expected_driver_commit: &f.head_commit,
        expected_driver_tree: &f.head_tree,
        expected_image_digest: "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    };
    let bad_uid = PackageOptions {
        expected_uids: Some(&[u32::MAX]),
        ..opts
    };
    assert_eq!(
        pkg_err(&f, &ws.0, "b-uid", &bad_uid),
        "unprotected_directory"
    );
    assert!(ver_err(&p_ok, &pins, Some(&[u32::MAX]), &ws.0).starts_with("unprotected_"));
    let bad_pin = ExpectedVerifyPins {
        expected_driver_commit: &f.base_commit,
        ..pins
    };
    assert_eq!(
        ver_err(&p_ok, &bad_pin, None, &ws.0),
        "descriptor_pin_mismatch:driver_commit"
    );

    fs::write(p_ok.join(".hidden"), b"x").unwrap();
    assert!(ver_err(&p_ok, &pins, None, &ws.0).starts_with("hidden_package_entry:"));
    fs::remove_file(p_ok.join(".hidden")).unwrap();

    fs::write(p_ok.join("extra"), b"x").unwrap();
    fs::set_permissions(p_ok.join("extra"), fs::Permissions::from_mode(0o444)).unwrap();
    assert_eq!(
        ver_err(&p_ok, &pins, None, &ws.0),
        "package_inventory_mismatch"
    );
    fs::remove_file(p_ok.join("extra")).unwrap();

    let mut bad_elf = synthetic_elf_aarch64(b"x");
    bad_elf[18] = 62;
    let dpath = f.art.join("duskweave");
    fs::set_permissions(&dpath, fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(&dpath, &bad_elf).unwrap();
    fs::set_permissions(&dpath, fs::Permissions::from_mode(0o555)).unwrap();
    assert!(pkg_err(&f, &ws.0, "b-arch", &opts).starts_with("elf_arch_not_aarch64:"));

    let link_target = ws.0.join("hl-src");
    fs::write(&link_target, synthetic_elf_aarch64(b"hl")).unwrap();
    fs::remove_file(&dpath).unwrap();
    fs::hard_link(&link_target, &dpath).unwrap();
    assert!(pkg_err(&f, &ws.0, "b-hl", &opts).starts_with("unsafe_regular_file:"));

    fs::remove_file(&dpath).unwrap();
    fs::write(&dpath, synthetic_elf_aarch64(b"ok")).unwrap();
    fs::set_permissions(&dpath, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(pkg_err(&f, &ws.0, "b-mode", &opts).starts_with("unprotected_file_owner_or_mode:"));
}

#[test]
fn source_gate_rejects_dirty_untracked_drift_root_build_and_mutants_edit() {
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
fn cli_helpers_and_uid_checks() {
    assert!(!allowed_uids().is_empty());
    assert!(is_forbidden_env_key("DEEPSEEK_API_KEY") && is_forbidden_env_key("DW_FOO"));
    assert!(is_forbidden_env_key("KEY_FILE") && !is_forbidden_env_key("LLVM_PROFILE_FILE"));
    assert!(
        parse_flags(&["--a", "1"], &["--a"]).is_ok() && parse_flags(&["--a"], &["--a"]).is_err()
    );
    assert!(validate_abs_path("rel/path", "--x").is_err());
    assert!(validate_abs_path("/abs/../norm", "--x").is_err());
    let (s, a, p) = (
        Path::new("/a/src"),
        Path::new("/a/src/art"),
        Path::new("/a/pkg"),
    );
    assert!(check_non_overlapping(s, a, p).is_err());
}
