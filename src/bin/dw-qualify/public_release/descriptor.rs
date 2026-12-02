//! Closed schema-4 public HTTPS release descriptor, pins, and strict validation.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub(super) const SCHEMA_VERSION: u64 = 4;
pub(super) const SCHEMA_REVISION: &str = "0041";
pub(super) const PURPOSE: &str = "LIVE";
pub(super) const RUN_PROFILE: &str = "autonomous-https-genai-live-v1";
pub(super) const PLATFORM: &str = "linux/arm64";
pub(super) const RELEASE_BASELINE_COMMIT: &str = "fda3c043ef5a4988f8cb94f5be760d01a6a58d39";
pub(super) const RELEASE_BASELINE_TREE: &str = "163c1bb855594cd551fe17e7e13a2c1c0c5f14e9";
pub(super) const PUBLIC_ROOT_VERSION: &str = "curl-cacert-2026-11-05";
pub(super) const PUBLIC_ROOT_SHA256: &str =
    "427c064216761a1e72a8b30f0d954d08cb6e4435a82091fb865afd20c8497285";
pub(super) const PUBLIC_ROOT_SIZE: u64 = 200_116;
pub(super) const PUBLIC_ROOT_CERT_COUNT: u64 = 118;
pub(super) const PUBLIC_ROOT_SOURCE_REL: &str = "boundary/trust/cacert-2026-11-05.pem";
pub(super) const PUBLIC_ROOT_MEMBER: &str = "cacert-2026-11-05.pem";
pub(super) const DESCRIPTOR_FILENAME: &str = "release-descriptor.json";
pub(super) const MAX_DESCRIPTOR_BYTES: usize = 16_384;
pub(super) const MAX_MEMBER_BYTES: u64 = 134_217_728;

pub(super) const BINARY_MEMBERS: [&str; 4] = [
    "duskweave",
    "dw-boundary-launcher",
    "dw-dns-capture",
    "dw-dns-exporter",
];

pub(super) const FIXED_MEMBERS: [&str; 8] = [
    "duskweave",
    "dw-boundary-launcher",
    "dw-dns-capture",
    "dw-dns-exporter",
    "cacert-2026-11-05.pem",
    "third_party/genai/LICENSE-APACHE",
    "third_party/genai/LICENSE-MIT",
    "third_party/genai/source-manifest.json",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ErrorStatus {
    Refused,
    Incomplete,
}

impl ErrorStatus {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Refused => "REFUSED",
            Self::Incomplete => "INCOMPLETE",
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct ReleaseError {
    pub status: ErrorStatus,
    pub reason: String,
}

pub(super) type Res<T> = Result<T, ReleaseError>;

impl ReleaseError {
    pub(super) fn at(status: ErrorStatus, reason: impl Into<String>) -> Self {
        Self {
            status,
            reason: reason.into(),
        }
    }

    pub(super) fn refused(reason: impl Into<String>) -> Self {
        Self::at(ErrorStatus::Refused, reason)
    }

    pub(super) fn incomplete(reason: impl Into<String>) -> Self {
        Self::at(ErrorStatus::Incomplete, reason)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct MemberEntry {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct PublicReleaseDescriptor {
    pub schema_version: u64,
    pub schema_revision: String,
    pub purpose: String,
    pub run_profile: String,
    pub platform: String,
    pub release_baseline_commit: String,
    pub release_baseline_tree: String,
    pub build_source_commit: String,
    pub build_source_tree: String,
    pub driver_commit: String,
    pub driver_tree: String,
    pub image_ref: String,
    pub image_digest: String,
    pub public_root_version: String,
    pub public_root_sha256: String,
    pub public_root_size: u64,
    pub public_root_cert_count: u64,
    pub synthetic_fixture: bool,
    pub members: Vec<MemberEntry>,
}

#[derive(Debug, Clone)]
pub(super) struct ExpectedVerifyPins<'a> {
    pub expected_descriptor_sha256: &'a str,
    pub expected_commit: &'a str,
    pub expected_tree: &'a str,
    pub expected_driver_commit: &'a str,
    pub expected_driver_tree: &'a str,
    pub expected_image_digest: &'a str,
}

#[derive(Debug, Clone)]
pub(super) struct IdentityPins<'a> {
    pub build_source_commit: &'a str,
    pub build_source_tree: &'a str,
    pub driver_commit: &'a str,
    pub driver_tree: &'a str,
}

pub(super) fn is_hex_lower(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(super) fn validate_image_digest(value: &str) -> Result<(), ReleaseError> {
    let hex = value
        .strip_prefix("sha256:")
        .ok_or_else(|| ReleaseError::refused("descriptor_field_invalid:image_digest"))?;
    if !is_hex_lower(hex, 64) {
        return Err(ReleaseError::refused(
            "descriptor_field_invalid:image_digest",
        ));
    }
    Ok(())
}

fn valid_repo_segment(seg: &str) -> bool {
    let bytes = seg.as_bytes();
    let head_ok = bytes
        .first()
        .is_some_and(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9'));
    let body_ok = bytes
        .iter()
        .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-'));
    head_ok && body_ok && seg != "." && !seg.contains("..")
}

fn valid_tag(tag: &str) -> bool {
    let bytes = tag.as_bytes();
    let head_ok = bytes
        .first()
        .is_some_and(|b| matches!(b, b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_'));
    let body_ok = bytes
        .iter()
        .all(|b| matches!(b, b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'.' | b'-'));
    bytes.len() <= 128 && head_ok && body_ok
}

pub(super) fn validate_image_ref(value: &str) -> Result<(), ReleaseError> {
    if value.is_empty() || value.len() > 256 || value.contains('@') {
        return Err(ReleaseError::refused("descriptor_field_invalid:image_ref"));
    }
    let Some((repo, tag)) = value.split_once(':') else {
        return Err(ReleaseError::refused("descriptor_field_invalid:image_ref"));
    };
    if !repo.split('/').all(valid_repo_segment) || !valid_tag(tag) {
        return Err(ReleaseError::refused("descriptor_field_invalid:image_ref"));
    }
    Ok(())
}

pub(super) fn validate_identity_pins(pins: &IdentityPins<'_>) -> Result<(), ReleaseError> {
    let fields = [
        ("build_source_commit", pins.build_source_commit),
        ("build_source_tree", pins.build_source_tree),
        ("driver_commit", pins.driver_commit),
        ("driver_tree", pins.driver_tree),
    ];
    for (name, val) in fields {
        if !is_hex_lower(val, 40) {
            return Err(ReleaseError::refused(format!(
                "descriptor_field_invalid:{name}"
            )));
        }
    }
    let commits = [pins.build_source_commit, pins.driver_commit];
    let trees = [pins.build_source_tree, pins.driver_tree];
    if commits.iter().any(|c| trees.contains(c)) {
        return Err(ReleaseError::refused("descriptor_commit_tree_swap"));
    }
    if commits.contains(&RELEASE_BASELINE_COMMIT) || trees.contains(&RELEASE_BASELINE_TREE) {
        return Err(ReleaseError::refused("descriptor_baseline_identity_reused"));
    }
    Ok(())
}

pub(super) fn format_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    format_hex(Sha256::digest(bytes).as_slice())
}

fn validate_fixed_header(desc: &PublicReleaseDescriptor) -> Res<()> {
    let checks = [
        (
            desc.schema_version == SCHEMA_VERSION,
            "descriptor_schema_or_profile_refused",
        ),
        (
            desc.schema_revision == SCHEMA_REVISION,
            "descriptor_schema_or_profile_refused",
        ),
        (
            desc.purpose == PURPOSE,
            "descriptor_schema_or_profile_refused",
        ),
        (
            desc.run_profile == RUN_PROFILE,
            "descriptor_schema_or_profile_refused",
        ),
        (
            desc.platform == PLATFORM,
            "descriptor_schema_or_profile_refused",
        ),
        (
            desc.release_baseline_commit == RELEASE_BASELINE_COMMIT,
            "descriptor_baseline_refused",
        ),
        (
            desc.release_baseline_tree == RELEASE_BASELINE_TREE,
            "descriptor_baseline_refused",
        ),
        (
            desc.public_root_version == PUBLIC_ROOT_VERSION,
            "descriptor_public_root_refused",
        ),
        (
            desc.public_root_sha256 == PUBLIC_ROOT_SHA256,
            "descriptor_public_root_refused",
        ),
        (
            desc.public_root_size == PUBLIC_ROOT_SIZE,
            "descriptor_public_root_refused",
        ),
        (
            desc.public_root_cert_count == PUBLIC_ROOT_CERT_COUNT,
            "descriptor_public_root_refused",
        ),
    ];
    for (ok, reason) in checks {
        if !ok {
            return Err(ReleaseError::refused(reason));
        }
    }
    Ok(())
}

fn validate_member_root(entry: &MemberEntry) -> Res<()> {
    if entry.path == PUBLIC_ROOT_MEMBER
        && (entry.size != PUBLIC_ROOT_SIZE || entry.sha256 != PUBLIC_ROOT_SHA256)
    {
        return Err(ReleaseError::refused("descriptor_public_root_refused"));
    }
    Ok(())
}

fn validate_one_member(entry: &MemberEntry, expected_path: &str) -> Res<()> {
    if entry.path != expected_path {
        return Err(ReleaseError::refused(
            "descriptor_member_inventory_mismatch",
        ));
    }
    if entry.size == 0 || entry.size > MAX_MEMBER_BYTES {
        return Err(ReleaseError::refused("descriptor_member_size_invalid"));
    }
    if !is_hex_lower(&entry.sha256, 64) {
        return Err(ReleaseError::refused("descriptor_member_digest_invalid"));
    }
    validate_member_root(entry)
}

fn validate_members(members: &[MemberEntry]) -> Res<()> {
    if members.len() != FIXED_MEMBERS.len() {
        return Err(ReleaseError::refused("descriptor_member_count_invalid"));
    }
    for (entry, expected_path) in members.iter().zip(FIXED_MEMBERS.iter()) {
        validate_one_member(entry, expected_path)?;
    }
    Ok(())
}

pub(super) fn parse_and_validate(
    raw: &[u8],
    allow_synthetic: bool,
) -> Res<PublicReleaseDescriptor> {
    if raw.len() > MAX_DESCRIPTOR_BYTES {
        return Err(ReleaseError::refused("descriptor_exceeds_size_limit"));
    }
    let text =
        std::str::from_utf8(raw).map_err(|_| ReleaseError::refused("descriptor_json_malformed"))?;
    let desc: PublicReleaseDescriptor = serde_json::from_str(text)
        .map_err(|_| ReleaseError::refused("descriptor_json_malformed"))?;
    validate_fixed_header(&desc)?;
    validate_descriptor_identities(&desc, allow_synthetic)?;
    validate_members(&desc.members)?;
    Ok(desc)
}

fn validate_descriptor_identities(
    desc: &PublicReleaseDescriptor,
    allow_synthetic: bool,
) -> Res<()> {
    if desc.synthetic_fixture && !allow_synthetic {
        return Err(ReleaseError::refused("descriptor_synthetic_refused"));
    }
    validate_identity_pins(&IdentityPins {
        build_source_commit: &desc.build_source_commit,
        build_source_tree: &desc.build_source_tree,
        driver_commit: &desc.driver_commit,
        driver_tree: &desc.driver_tree,
    })?;
    validate_image_ref(&desc.image_ref)?;
    validate_image_digest(&desc.image_digest)
}

pub(super) fn validate_expected_verify_pins(pins: &ExpectedVerifyPins<'_>) -> Res<()> {
    if !is_hex_lower(pins.expected_descriptor_sha256, 64) {
        return Err(ReleaseError::refused("expected_descriptor_sha256_invalid"));
    }
    validate_identity_pins(&IdentityPins {
        build_source_commit: pins.expected_commit,
        build_source_tree: pins.expected_tree,
        driver_commit: pins.expected_driver_commit,
        driver_tree: pins.expected_driver_tree,
    })?;
    validate_image_digest(pins.expected_image_digest)
}

pub(super) fn verify_external_pins(
    desc: &PublicReleaseDescriptor,
    pins: &ExpectedVerifyPins<'_>,
) -> Res<()> {
    let pairs = [
        (
            "build_source_commit",
            desc.build_source_commit.as_str(),
            pins.expected_commit,
        ),
        (
            "build_source_tree",
            desc.build_source_tree.as_str(),
            pins.expected_tree,
        ),
        (
            "driver_commit",
            desc.driver_commit.as_str(),
            pins.expected_driver_commit,
        ),
        (
            "driver_tree",
            desc.driver_tree.as_str(),
            pins.expected_driver_tree,
        ),
        (
            "image_digest",
            desc.image_digest.as_str(),
            pins.expected_image_digest,
        ),
    ];
    for (field, actual, expected) in pairs {
        if actual != expected {
            return Err(ReleaseError::refused(format!(
                "descriptor_pin_mismatch:{field}"
            )));
        }
    }
    Ok(())
}
