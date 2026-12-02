//! Opt-in public HTTPS release packaging and verification CLI orchestration.

#[cfg(target_os = "linux")]
mod custody;
mod descriptor;
#[cfg(target_os = "linux")]
mod package;
#[cfg(target_os = "linux")]
mod source;

use descriptor::{
    ErrorStatus, ExpectedVerifyPins, IdentityPins, PLATFORM, PUBLIC_ROOT_CERT_COUNT,
    PUBLIC_ROOT_SHA256, PUBLIC_ROOT_SIZE, PUBLIC_ROOT_VERSION, PURPOSE, PublicReleaseDescriptor,
    RELEASE_BASELINE_COMMIT, RELEASE_BASELINE_TREE, RUN_PROFILE, ReleaseError, SCHEMA_REVISION,
    SCHEMA_VERSION,
};
use serde::Serialize;
#[cfg(target_os = "linux")]
use std::fs::File;
#[cfg(target_os = "linux")]
use std::io::{Read, Seek};
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;

struct PackageRequest<'a> {
    pub source_root: &'a Path,
    pub artifact_dir: &'a Path,
    pub package_dir: &'a Path,
    pub image_ref: &'a str,
    pub image_digest: &'a str,
    pub pins: IdentityPins<'a>,
}

struct PackageOptions<'a> {
    pub expected_uids: Option<&'a [u32]>,
    pub stop_at: Option<&'a Path>,
    pub baseline: source::SourceBaseline<'a>,
    pub synthetic_fixture: bool,
}

#[cfg(target_os = "linux")]
fn allowed_uids() -> Vec<u32> {
    let euid = rustix::process::geteuid().as_raw();
    if euid == 0 { vec![0] } else { vec![0, euid] }
}

#[cfg(target_os = "linux")]
fn check_elf_header(hdr: &[u8; 64], name: &str, status: ErrorStatus) -> Result<(), ReleaseError> {
    if hdr[..4] != *b"\x7fELF" || hdr[4] != 2 || hdr[5] != 1 {
        return Err(ReleaseError::at(
            status,
            format!("elf_class_or_endian_refused:{name}"),
        ));
    }
    let e_type = u16::from_le_bytes([hdr[16], hdr[17]]);
    let e_machine = u16::from_le_bytes([hdr[18], hdr[19]]);
    if !matches!(e_type, 2 | 3) || e_machine != 183 {
        return Err(ReleaseError::at(
            status,
            format!("elf_arch_not_aarch64:{name}"),
        ));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn verify_elf64_aarch64(
    file: &mut File,
    name: &str,
    status: ErrorStatus,
) -> Result<(), ReleaseError> {
    let mut hdr = [0u8; 64];
    file.read_exact(&mut hdr)
        .map_err(|_| ReleaseError::at(status, format!("elf_header_read_or_truncated:{name}")))?;
    check_elf_header(&hdr, name, status)?;
    file.rewind()
        .map_err(|_| ReleaseError::at(status, format!("elf_rewind_failed:{name}")))
}

#[cfg(target_os = "linux")]
fn default_stop_at(fallback: &Path) -> PathBuf {
    if rustix::process::geteuid().as_raw() == 0 {
        PathBuf::from("/")
    } else {
        fallback.to_path_buf()
    }
}

#[derive(Debug, Clone, Serialize)]
struct ReleaseSummary {
    pub status: &'static str,
    pub schema_version: u64,
    pub schema_revision: &'static str,
    pub purpose: &'static str,
    pub run_profile: &'static str,
    pub platform: &'static str,
    pub package_dir: String,
    pub descriptor_sha256: String,
    pub descriptor_bytes: usize,
    pub largest_member_bytes: u64,
    pub build_source_commit: String,
    pub build_source_tree: String,
    pub driver_commit: String,
    pub driver_tree: String,
    pub image_ref: String,
    pub image_digest: String,
    pub image_host_qualification_established: bool,
}

fn build_descriptor(
    req: &PackageRequest<'_>,
    synthetic_fixture: bool,
    members: Vec<descriptor::MemberEntry>,
) -> PublicReleaseDescriptor {
    PublicReleaseDescriptor {
        schema_version: SCHEMA_VERSION,
        schema_revision: SCHEMA_REVISION.to_owned(),
        purpose: PURPOSE.to_owned(),
        run_profile: RUN_PROFILE.to_owned(),
        platform: PLATFORM.to_owned(),
        release_baseline_commit: RELEASE_BASELINE_COMMIT.to_owned(),
        release_baseline_tree: RELEASE_BASELINE_TREE.to_owned(),
        build_source_commit: req.pins.build_source_commit.to_owned(),
        build_source_tree: req.pins.build_source_tree.to_owned(),
        driver_commit: req.pins.driver_commit.to_owned(),
        driver_tree: req.pins.driver_tree.to_owned(),
        image_ref: req.image_ref.to_owned(),
        image_digest: req.image_digest.to_owned(),
        public_root_version: PUBLIC_ROOT_VERSION.to_owned(),
        public_root_sha256: PUBLIC_ROOT_SHA256.to_owned(),
        public_root_size: PUBLIC_ROOT_SIZE,
        public_root_cert_count: PUBLIC_ROOT_CERT_COUNT,
        synthetic_fixture,
        members,
    }
}

fn build_summary(
    status: &'static str,
    package_dir: &Path,
    desc_sha: String,
    desc_bytes: usize,
    desc: &PublicReleaseDescriptor,
) -> ReleaseSummary {
    ReleaseSummary {
        status,
        schema_version: SCHEMA_VERSION,
        schema_revision: SCHEMA_REVISION,
        purpose: PURPOSE,
        run_profile: RUN_PROFILE,
        platform: PLATFORM,
        package_dir: package_dir.to_string_lossy().into_owned(),
        descriptor_sha256: desc_sha,
        descriptor_bytes: desc_bytes,
        largest_member_bytes: desc.members.iter().map(|m| m.size).max().unwrap_or(0),
        build_source_commit: desc.build_source_commit.clone(),
        build_source_tree: desc.build_source_tree.clone(),
        driver_commit: desc.driver_commit.clone(),
        driver_tree: desc.driver_tree.clone(),
        image_ref: desc.image_ref.clone(),
        image_digest: desc.image_digest.clone(),
        image_host_qualification_established: false,
    }
}

#[derive(Serialize)]
struct ErrorReport<'a> {
    status: &'static str,
    reason: &'a str,
}

fn emit_json<T: Serialize>(value: &T) {
    if let Ok(line) = serde_json::to_string(value) {
        println!("{line}");
    }
}

fn emit_error(err: &ReleaseError) -> ExitCode {
    emit_json(&ErrorReport {
        status: err.status.as_str(),
        reason: &err.reason,
    });
    ExitCode::from(1)
}

fn is_forbidden_env_key(key: &str) -> bool {
    key == "DEEPSEEK_API_KEY"
        || key.starts_with("DW_")
        || (key.ends_with("_FILE") && key != "LLVM_PROFILE_FILE")
        || matches!(
            key,
            "CANDIDATE_BUILD_ROOT" | "SSL_CERT_FILE" | "SSL_CERT_DIR"
        )
}

fn sanitize_env_pairs<'a>(
    vars: impl Iterator<Item = (&'a str, &'a str)>,
) -> Result<(), ReleaseError> {
    for (key, _) in vars {
        if is_forbidden_env_key(key) {
            return Err(ReleaseError::refused(format!(
                "forbidden_env_variable:{key}"
            )));
        }
    }
    Ok(())
}

fn sanitize_process_env() -> Result<(), ReleaseError> {
    let mut keys = Vec::new();
    for (k, _) in std::env::vars_os() {
        let key = k
            .into_string()
            .map_err(|_| ReleaseError::refused("forbidden_env_variable:non_utf8"))?;
        keys.push(key);
    }
    sanitize_env_pairs(keys.iter().map(|k| (k.as_str(), "")))
}

fn parse_flags(args: &[&str], required: &[&str]) -> Result<Vec<String>, ReleaseError> {
    if !args.len().is_multiple_of(2) {
        return Err(ReleaseError::refused("malformed_cli_arguments"));
    }
    let mut slots: Vec<Option<String>> = vec![None; required.len()];
    for pair in args.chunks_exact(2) {
        let idx = required
            .iter()
            .position(|&name| name == pair[0])
            .ok_or_else(|| ReleaseError::refused("unknown_cli_flag"))?;
        if slots[idx].is_some() || pair[1].is_empty() {
            return Err(ReleaseError::refused("duplicate_or_empty_cli_flag"));
        }
        slots[idx] = Some(pair[1].to_owned());
    }
    slots
        .into_iter()
        .collect::<Option<Vec<String>>>()
        .ok_or_else(|| ReleaseError::refused("missing_required_cli_flag"))
}

fn validate_abs_path(raw: &str, flag: &str) -> Result<PathBuf, ReleaseError> {
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err(ReleaseError::refused(format!("path_not_absolute:{flag}")));
    }
    let clean = path
        .components()
        .all(|c| matches!(c, Component::RootDir | Component::Normal(_)));
    if !clean {
        return Err(ReleaseError::refused(format!("path_not_normalized:{flag}")));
    }
    Ok(path.to_path_buf())
}

fn paths_overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

fn resolved_pkg_path(pkg: &Path) -> Option<PathBuf> {
    let parent = pkg.parent()?.canonicalize().ok()?;
    let leaf = pkg.file_name()?;
    Some(parent.join(leaf))
}

fn check_non_overlapping(src: &Path, art: &Path, pkg: &Path) -> Result<(), ReleaseError> {
    let lexical = paths_overlap(src, art) || paths_overlap(src, pkg) || paths_overlap(art, pkg);
    if lexical {
        return Err(ReleaseError::refused("overlapping_release_paths"));
    }
    let cs = src.canonicalize().ok();
    let ca = art.canonicalize().ok();
    let cp = resolved_pkg_path(pkg);
    let pairs = [
        (cs.as_deref(), ca.as_deref()),
        (cs.as_deref(), cp.as_deref()),
        (ca.as_deref(), cp.as_deref()),
    ];
    for (a, b) in pairs {
        if let (Some(x), Some(y)) = (a, b)
            && paths_overlap(x, y)
        {
            return Err(ReleaseError::refused("overlapping_release_paths"));
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn run_package(args: &[&str]) -> Result<ReleaseSummary, ReleaseError> {
    const FLAGS: [&str; 9] = [
        "--source-root",
        "--artifact-dir",
        "--package-dir",
        "--image-ref",
        "--image-digest",
        "--expected-commit",
        "--expected-tree",
        "--expected-driver-commit",
        "--expected-driver-tree",
    ];
    let vals = parse_flags(args, &FLAGS)?;
    sanitize_process_env()?;
    let src = validate_abs_path(&vals[0], "--source-root")?;
    let art = validate_abs_path(&vals[1], "--artifact-dir")?;
    let pkg = validate_abs_path(&vals[2], "--package-dir")?;
    check_non_overlapping(&src, &art, &pkg)?;

    let req = PackageRequest {
        source_root: &src,
        artifact_dir: &art,
        package_dir: &pkg,
        image_ref: &vals[3],
        image_digest: &vals[4],
        pins: IdentityPins {
            build_source_commit: &vals[5],
            build_source_tree: &vals[6],
            driver_commit: &vals[7],
            driver_tree: &vals[8],
        },
    };
    let opts = PackageOptions {
        expected_uids: None,
        stop_at: None,
        baseline: source::SourceBaseline::default(),
        synthetic_fixture: false,
    };
    package::package_release(&req, &opts)
}

#[cfg(target_os = "linux")]
fn run_verify(args: &[&str]) -> Result<ReleaseSummary, ReleaseError> {
    const FLAGS: [&str; 7] = [
        "--package-dir",
        "--expected-descriptor-sha256",
        "--expected-commit",
        "--expected-tree",
        "--expected-driver-commit",
        "--expected-driver-tree",
        "--expected-image-digest",
    ];
    let vals = parse_flags(args, &FLAGS)?;
    sanitize_process_env()?;
    let pkg = validate_abs_path(&vals[0], "--package-dir")?;
    let pins = ExpectedVerifyPins {
        expected_descriptor_sha256: &vals[1],
        expected_commit: &vals[2],
        expected_tree: &vals[3],
        expected_driver_commit: &vals[4],
        expected_driver_tree: &vals[5],
        expected_image_digest: &vals[6],
    };
    package::verify_release(&pkg, &pins, None, None, false)
}

#[cfg(target_os = "linux")]
pub(super) fn run(args: &[&str]) -> ExitCode {
    let result = match args.split_first() {
        Some((&"package", rest)) => run_package(rest),
        Some((&"verify", rest)) => run_verify(rest),
        _ => {
            emit_json(&ErrorReport {
                status: "REFUSED",
                reason: "unknown_public_release_subcommand",
            });
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(summary) => {
            emit_json(&summary);
            ExitCode::SUCCESS
        }
        Err(err) => emit_error(&err),
    }
}

#[cfg(not(target_os = "linux"))]
pub(super) fn run(_args: &[&str]) -> ExitCode {
    emit_error(&ReleaseError::refused("unsupported_platform"))
}

#[cfg(test)]
#[path = "../../../tests/dw_qualify/public_release.rs"]
mod tests;
