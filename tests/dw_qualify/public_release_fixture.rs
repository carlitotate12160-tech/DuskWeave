//! Exclusive fixture construction and request helpers for `dw-qualify` public-release tests.

use super::super::descriptor::{
    ExpectedVerifyPins, IdentityPins, PUBLIC_ROOT_SHA256, PUBLIC_ROOT_SOURCE_REL, sha256_hex,
};
use super::super::package::{package_release, verify_release};
use super::super::source::SourceBaseline;
use super::super::{PackageOptions, PackageRequest};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

pub(super) struct TempWorkspace(pub PathBuf);

pub(super) fn exclusive_create_numbered(parent: &Path, prefix: &str, seq: &AtomicUsize) -> PathBuf {
    for _ in 0..64 {
        let id = seq.fetch_add(1, Ordering::Relaxed);
        let dir = parent.join(format!("{prefix}-{id}"));
        match fs::create_dir(&dir) {
            Ok(()) => {
                fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
                return dir;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => panic!("exclusive create_dir {} failed: {e}", dir.display()),
        }
    }
    panic!(
        "exhausted exclusive fixture directory attempts in {}",
        parent.display()
    );
}

impl TempWorkspace {
    pub(super) fn new(label: &str) -> Self {
        Self::new_in(&std::env::temp_dir(), label)
    }

    pub(super) fn new_in(base: &Path, label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let prefix = format!("dw-pubrel-{label}-{}-{nanos}", std::process::id());
        Self(exclusive_create_numbered(base, &prefix, &NEXT_ID))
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

pub(super) fn synthetic_elf_aarch64(payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; 64];
    out[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    out[16..24].copy_from_slice(&[2, 0, 183, 0, 1, 0, 0, 0]);
    out[40..42].copy_from_slice(&64u16.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

pub(super) fn real_pinned_pem() -> Vec<u8> {
    fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join(PUBLIC_ROOT_SOURCE_REL)).unwrap()
}

const GIT_ENV: [(&str, &str); 4] = [
    ("PATH", "/usr/bin:/bin"),
    ("LC_ALL", "C"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
];

pub(super) fn git_run(repo: &Path, args: &[&str]) -> String {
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

pub(super) struct RepoFixture {
    pub src: PathBuf,
    pub art: PathBuf,
    pub base_commit: String,
    pub base_tree: String,
    pub head_commit: String,
    pub head_tree: String,
}

fn write_artifact_bins(art: &Path) {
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
}

fn write_source_inputs(src: &Path) {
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
}

pub(super) fn setup_repo_and_artifacts(root: &Path) -> RepoFixture {
    let src = root.join("src");
    let art = root.join("art");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&art).unwrap();
    fs::set_permissions(&src, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&art, fs::Permissions::from_mode(0o755)).unwrap();

    write_artifact_bins(&art);
    write_source_inputs(&src);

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

pub(super) fn make_req<'a>(f: &'a RepoFixture, pkg: &'a Path) -> PackageRequest<'a> {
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

pub(super) fn base_opts<'a>(f: &'a RepoFixture, stop: &'a Path) -> PackageOptions<'a> {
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

pub(super) fn pkg_err(f: &RepoFixture, ws: &Path, leaf: &str, opts: &PackageOptions<'_>) -> String {
    let p = ws.join(leaf);
    package_release(&make_req(f, &p), opts).unwrap_err().reason
}

pub(super) fn ver_err(
    p: &Path,
    pins: &ExpectedVerifyPins<'_>,
    uids: Option<&[u32]>,
    stop: &Path,
) -> String {
    verify_release(p, pins, uids, Some(stop), true)
        .unwrap_err()
        .reason
}

pub(super) fn check_real_pem_constants() -> bool {
    let pem = real_pinned_pem();
    pem.len() as u64 == super::super::descriptor::PUBLIC_ROOT_SIZE
        && sha256_hex(&pem) == PUBLIC_ROOT_SHA256
}
