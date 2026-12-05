//! Closed CLI inputs, fixed production layout, pins, and preparation-intent model.

use super::super::descriptor::{
    ErrorStatus, PURPOSE, RUN_PROFILE, ReleaseError, SCHEMA_REVISION, is_hex_lower,
    validate_image_digest,
};
use super::super::{parse_flags, validate_abs_path};
pub(super) use super::env::{DeployEnv, EXPECTED_LIVE_DNS_OWNER};
use duskweave::m1_inference_profile::resolver_binding;
use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat2};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

pub(super) const MAX_MANIFEST_BYTES: usize = 16_384;
pub(super) const MAX_INTENT_BYTES: usize = 32_768;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DeployStatus {
    Refused,
    Incomplete,
    Unknown,
    Blocked,
}

impl DeployStatus {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Refused => "REFUSED",
            Self::Incomplete => "INCOMPLETE",
            Self::Unknown => "UNKNOWN",
            Self::Blocked => "BLOCKED",
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct DeployError {
    pub status: DeployStatus,
    pub reason: String,
}

pub(super) type DRes<T> = Result<T, DeployError>;

impl DeployError {
    pub(super) fn at(status: DeployStatus, reason: impl Into<String>) -> Self {
        Self {
            status,
            reason: sanitize_reason(&reason.into()),
        }
    }
    pub(super) fn refused(reason: impl Into<String>) -> Self {
        Self::at(DeployStatus::Refused, reason)
    }
    pub(super) fn incomplete(reason: impl Into<String>) -> Self {
        Self::at(DeployStatus::Incomplete, reason)
    }
    pub(super) fn unknown(reason: impl Into<String>) -> Self {
        Self::at(DeployStatus::Unknown, reason)
    }
    pub(super) fn blocked(reason: impl Into<String>) -> Self {
        Self::at(DeployStatus::Blocked, reason)
    }
}

impl From<ReleaseError> for DeployError {
    fn from(err: ReleaseError) -> Self {
        let status = match err.status {
            ErrorStatus::Refused => DeployStatus::Refused,
            ErrorStatus::Incomplete => DeployStatus::Incomplete,
        };
        Self::at(status, err.reason)
    }
}

pub(super) fn sanitize_reason(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .take(128)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':' | '.' | '/') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if clean.is_empty() || clean.contains("://") {
        "sanitized_deployment_error".to_owned()
    } else {
        clean
    }
}

pub(super) fn system_now_ms() -> DRes<i64> {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| DeployError::refused("system_clock_before_epoch"))?;
    i64::try_from(dur.as_millis()).map_err(|_| DeployError::refused("system_clock_overflow"))
}

pub(super) fn check_root_euid(env: &DeployEnv) -> DRes<()> {
    if env.require_root_euid && rustix::process::geteuid().as_raw() != 0 {
        return Err(DeployError::refused("root_euid_required"));
    }
    Ok(())
}

pub(super) fn valid_pg_ident(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 63
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
}

pub(super) fn validate_window_bounds(from_ms: i64, until_ms: i64, now: i64) -> DRes<()> {
    if from_ms <= 0 || until_ms <= from_ms {
        return Err(DeployError::refused("validity_window_bounds_invalid"));
    }
    if !(from_ms <= now && now < until_ms) {
        return Err(DeployError::blocked("validity_window_expired_or_future"));
    }
    Ok(())
}

pub(super) fn os_random_bytes(out: &mut [u8]) -> DRes<()> {
    let fd = openat2(
        CWD,
        "/dev/urandom",
        OFlags::RDONLY | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )
    .map_err(|_| DeployError::unknown("os_urandom_open_failed"))?;
    File::from(fd)
        .read_exact(out)
        .map_err(|_| DeployError::unknown("os_urandom_read_failed"))
}

pub(super) fn new_random_uuid_v4() -> DRes<Uuid> {
    let mut b = [0u8; 16];
    os_random_bytes(&mut b)?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let id = Uuid::from_bytes(b);
    if id.is_nil() {
        return Err(DeployError::unknown("generated_uuid_nil"));
    }
    Ok(id)
}

pub(super) fn os_random_hex(byte_len: usize) -> DRes<String> {
    let mut buf = vec![0u8; byte_len];
    os_random_bytes(&mut buf)?;
    Ok(super::super::descriptor::format_hex(&buf))
}

#[derive(Debug, Clone)]
pub(super) struct PrepareInput {
    pub package_dir: PathBuf,
    pub expected_descriptor_sha256: String,
    pub expected_commit: String,
    pub expected_tree: String,
    pub expected_driver_commit: String,
    pub expected_driver_tree: String,
    pub expected_image_digest: String,
    pub operator_commit: String,
    pub operator_tree: String,
    pub operator_sha256: String,
    pub resolver_ipv4: String,
    pub valid_from_ms: i64,
    pub valid_until_ms: i64,
}

fn validate_window_and_net(
    img: &str,
    resolver: &str,
    from_ms: i64,
    until_ms: i64,
    now_ms: i64,
) -> DRes<()> {
    validate_image_digest(img)?;
    if !resolver_binding(RUN_PROFILE, resolver) {
        return Err(DeployError::refused("resolver_ipv4_not_global"));
    }
    validate_window_bounds(from_ms, until_ms, now_ms)
}

impl PrepareInput {
    pub(super) fn parse(args: &[&str], now_ms: i64) -> DRes<Self> {
        const FLAGS: [&str; 13] = [
            "--package-dir",
            "--expected-descriptor-sha256",
            "--expected-commit",
            "--expected-tree",
            "--expected-driver-commit",
            "--expected-driver-tree",
            "--expected-image-digest",
            "--operator-commit",
            "--operator-tree",
            "--operator-sha256",
            "--resolver-ipv4",
            "--valid-from-ms",
            "--valid-until-ms",
        ];
        let mut vals = parse_flags(args, &FLAGS)?.into_iter();
        let pkg = validate_abs_path(&vals.next().unwrap_or_default(), "--package-dir")?;
        let mut next = || vals.next().unwrap_or_default();
        let (desc_sha, exp_c, exp_t, drv_c, drv_t, img) =
            (next(), next(), next(), next(), next(), next());
        let (op_c, op_t, op_sha, resolver) = (next(), next(), next(), next());
        let from_ms: i64 = next()
            .parse()
            .map_err(|_| DeployError::refused("valid_from_ms_invalid"))?;
        let until_ms: i64 = next()
            .parse()
            .map_err(|_| DeployError::refused("valid_until_ms_invalid"))?;
        validate_window_and_net(&img, &resolver, from_ms, until_ms, now_ms)?;
        Ok(Self {
            package_dir: pkg,
            expected_descriptor_sha256: desc_sha,
            expected_commit: exp_c,
            expected_tree: exp_t,
            expected_driver_commit: drv_c,
            expected_driver_tree: drv_t,
            expected_image_digest: img,
            operator_commit: op_c,
            operator_tree: op_t,
            operator_sha256: op_sha,
            resolver_ipv4: resolver,
            valid_from_ms: from_ms,
            valid_until_ms: until_ms,
        })
    }
}

#[derive(Debug, Clone)]
pub(super) struct ReconcileInput {
    pub operator_commit: String,
    pub operator_tree: String,
    pub operator_sha256: String,
    pub expected_preparation_sha256: String,
}

impl ReconcileInput {
    pub(super) fn parse(args: &[&str]) -> DRes<Self> {
        const FLAGS: [&str; 4] = [
            "--operator-commit",
            "--operator-tree",
            "--operator-sha256",
            "--expected-preparation-sha256",
        ];
        let mut vals = parse_flags(args, &FLAGS)?.into_iter();
        let (op_c, op_t, op_sha, prep_sha) = (
            vals.next().unwrap_or_default(),
            vals.next().unwrap_or_default(),
            vals.next().unwrap_or_default(),
            vals.next().unwrap_or_default(),
        );
        if !is_hex_lower(&prep_sha, 64) {
            return Err(DeployError::refused("expected_preparation_sha256_invalid"));
        }
        Ok(Self {
            operator_commit: op_c,
            operator_tree: op_t,
            operator_sha256: op_sha,
            expected_preparation_sha256: prep_sha,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct PreparationIntent {
    pub schema_version: u64,
    pub qualification_ref: String,
    pub purpose: String,
    pub run_profile: String,
    pub schema_revision: String,
    pub package_dir: String,
    pub descriptor_sha256: String,
    pub build_source_commit: String,
    pub build_source_tree: String,
    pub driver_commit: String,
    pub driver_tree: String,
    pub image_ref: String,
    pub image_digest: String,
    pub operator_commit: String,
    pub operator_tree: String,
    pub operator_sha256: String,
    pub resolver_ipv4: String,
    pub valid_from_ms: i64,
    pub valid_until_ms: i64,
    pub database: String,
    pub role_prefix: String,
    pub pg_container: String,
    pub credential_plan_path: String,
    pub backup_dir: String,
    pub config_root: String,
    pub install_bin_dir: String,
    pub active_manifest_path: String,
}

pub(super) fn build_intent(
    qref: Uuid,
    input: &PrepareInput,
    env: &DeployEnv,
    image_ref: &str,
) -> PreparationIntent {
    PreparationIntent {
        schema_version: 1,
        qualification_ref: qref.to_string(),
        purpose: PURPOSE.to_owned(),
        run_profile: RUN_PROFILE.to_owned(),
        schema_revision: SCHEMA_REVISION.to_owned(),
        package_dir: env_path(&input.package_dir),
        descriptor_sha256: input.expected_descriptor_sha256.clone(),
        build_source_commit: input.expected_commit.clone(),
        build_source_tree: input.expected_tree.clone(),
        driver_commit: input.expected_driver_commit.clone(),
        driver_tree: input.expected_driver_tree.clone(),
        image_ref: image_ref.to_owned(),
        image_digest: input.expected_image_digest.clone(),
        operator_commit: input.operator_commit.clone(),
        operator_tree: input.operator_tree.clone(),
        operator_sha256: input.operator_sha256.clone(),
        resolver_ipv4: input.resolver_ipv4.clone(),
        valid_from_ms: input.valid_from_ms,
        valid_until_ms: input.valid_until_ms,
        database: env.database.clone(),
        role_prefix: env.role_prefix.clone(),
        pg_container: env.pg_container.clone(),
        credential_plan_path: env_path(&env.config_root.join("owner-custody.json")),
        backup_dir: env_path(&env.report_root.join("install-backup")),
        config_root: env_path(&env.config_root),
        install_bin_dir: env_path(&env.install_bin_dir),
        active_manifest_path: env_path(&env.active_manifest_path),
    }
}

pub(super) fn env_path(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}
