//! Closed `m1_dev_host_deploy_v1` CLI parsing, shared wire schemas, memfd helper, and bounds.

use super::super::super::custody::{CustodyCtx, open_dir_nofollow, read_protected_file_bytes};
use super::super::super::descriptor::{
    ErrorStatus, MAX_MEMBER_BYTES, MemberEntry, RUN_PROFILE, is_hex_lower, sha256_hex,
    validate_image_digest,
};
use super::super::super::validate_abs_path;
use super::super::binding::CandidateSqlRow;
use super::super::input::{
    DRes, DeployEnv, DeployError, DeployStatus, MAX_INTENT_BYTES, validate_window_bounds,
};
use super::super::provision_custody::OwnerCustodyDoc;
use duskweave::m1_inference_profile::resolver_binding;
use rustix::fs::{MemfdFlags, Mode, fchmod, memfd_create};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub(super) const DEV_REQUEST_VERSION: &str = "m1_dev_host_deploy_v1";
pub(super) const DEV_REPORT_ROOT: &str = "/srv/duskweave/reports/dev-host-deploy";
pub(super) const DEV_NATIVE_SELECTOR: &str = "dev_host_native::dev_host_native_boundary_verifier";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct DevArtifactBinarySpec {
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct DevArtifactBinaries {
    pub duskweave: DevArtifactBinarySpec,
    #[serde(rename = "dw-boundary-launcher")]
    pub dw_boundary_launcher: DevArtifactBinarySpec,
    #[serde(rename = "dw-dns-capture")]
    pub dw_dns_capture: DevArtifactBinarySpec,
    #[serde(rename = "dw-dns-exporter")]
    pub dw_dns_exporter: DevArtifactBinarySpec,
}

impl DevArtifactBinaries {
    pub(in super::super) fn to_member_entries(&self) -> [MemberEntry; 4] {
        [
            ("duskweave", &self.duskweave),
            ("dw-boundary-launcher", &self.dw_boundary_launcher),
            ("dw-dns-capture", &self.dw_dns_capture),
            ("dw-dns-exporter", &self.dw_dns_exporter),
        ]
        .map(|(path, spec)| MemberEntry {
            path: path.to_owned(),
            size: spec.size,
            sha256: spec.sha256.clone(),
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct DevDeployRequest {
    pub version: String,
    pub operation_id: String,
    pub source_root: String,
    pub source_commit: String,
    pub source_tree: String,
    pub operator_sha256: String,
    pub artifact_dir: String,
    pub binaries: DevArtifactBinaries,
    pub image_digest: String,
    pub native_test_exe: String,
    pub native_test_sha256: String,
    pub resolver_ipv4: String,
    pub valid_from_ms: i64,
    pub valid_until_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct NativeVerifierRequest {
    pub version: String,
    pub operation_id: String,
    pub nonce: String,
    pub source_commit: String,
    pub source_tree: String,
    pub native_test_exe: String,
    pub native_test_sha256: String,
    pub image_digest: String,
    pub boot_id: String,
    pub launcher_sha256: String,
    pub capture_sha256: String,
    pub exporter_sha256: String,
    pub witness_path: String,
    pub resolver_ipv4: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in super::super) enum DevPgOp {
    ProbeCompatible {
        now_ms: i64,
    },
    InsertAndReadback {
        row: Box<CandidateSqlRow>,
        now_ms: i64,
    },
    Inspect {
        qualification_ref: Option<String>,
        now_ms: i64,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct NativeScenarioOutcome {
    pub passed: bool,
    pub duration_ms: u64,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct NativeCompletionWitness {
    pub version: String,
    pub operation_id: String,
    pub nonce: String,
    pub source_commit: String,
    pub source_tree: String,
    pub native_test_exe: String,
    pub native_test_sha256: String,
    pub image_digest: String,
    pub boot_id: String,
    pub launcher_sha256: String,
    pub capture_sha256: String,
    pub exporter_sha256: String,
    pub disposal_confirmed: bool,
    pub confinement_verified: bool,
    pub stop_within_1000ms: bool,
    pub scenarios: BTreeMap<String, NativeScenarioOutcome>,
}

/// What a failed native verifier run reported; only its own marker lines are retained.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct NativeVerifierFailure {
    pub operation_id: String,
    pub status: String,
    pub reason: String,
    pub exit_code: Option<i32>,
    pub stdout_bytes: usize,
    pub stderr_bytes: usize,
    pub markers: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct SqlStateCounts {
    pub active_autonomous_control: i64,
    pub active_session_fences: i64,
    pub active_or_protected_steps: i64,
    pub unconfirmed_effect_control: i64,
    pub current_grants: i64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct DevPgRequest {
    pub operation_id: String,
    pub expected_database: String,
    pub expected_role_prefix: String,
    pub custody: OwnerCustodyDoc,
    pub op: DevPgOp,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in super::super) enum DevPgResult {
    Roles(BTreeMap<String, String>),
    Row(CandidateSqlRow),
    Inspect {
        row: Option<CandidateSqlRow>,
        counts: SqlStateCounts,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct DevPgResponse {
    pub ok: bool,
    pub operation_id: String,
    pub database: String,
    pub result: Option<DevPgResult>,
    pub error_status: Option<String>,
    pub error_reason: Option<String>,
}

fn parse_dev_pg_error_status(raw: Option<&str>, fallback: DeployStatus) -> DeployStatus {
    match raw {
        Some("REFUSED") => DeployStatus::Refused,
        Some("INCOMPLETE") => DeployStatus::Incomplete,
        Some("BLOCKED") => DeployStatus::Blocked,
        Some("UNKNOWN") => DeployStatus::Unknown,
        _ => fallback,
    }
}

impl DevPgResponse {
    pub(super) fn err(operation_id: String, database: String, err: DeployError) -> Self {
        Self {
            ok: false,
            operation_id,
            database,
            result: None,
            error_status: Some(err.status.as_str().to_owned()),
            error_reason: Some(err.reason),
        }
    }

    pub(super) fn into_result(
        self,
        fallback: DeployStatus,
        expected_op: &str,
        expected_db: &str,
    ) -> DRes<DevPgResult> {
        if self.operation_id != expected_op || self.database != expected_db {
            return Err(DeployError::unknown("dev_pg_response_identity_mismatch"));
        }
        if self.ok {
            return self
                .result
                .ok_or_else(|| DeployError::unknown("dev_pg_missing_result"));
        }
        let st = parse_dev_pg_error_status(self.error_status.as_deref(), fallback);
        Err(DeployError::at(
            st,
            self.error_reason
                .unwrap_or_else(|| "dev_pg_child_failed".to_owned()),
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum DevCliCommand {
    Deploy { input_path: PathBuf },
    Inspect { operation_id: String },
    InternalPg,
}

pub(super) fn write_json_memfd<T: Serialize>(
    name: &str,
    max_bytes: usize,
    val: &T,
    err_status: DeployStatus,
) -> DRes<File> {
    let raw = serde_json::to_vec(val)
        .map_err(|_| DeployError::at(err_status, format!("{name}_serialize_failed")))?;
    if raw.len() > max_bytes {
        return Err(DeployError::at(err_status, format!("{name}_oversize")));
    }
    let fd = memfd_create(name, MemfdFlags::CLOEXEC)
        .map_err(|_| DeployError::at(err_status, format!("{name}_memfd_create_failed")))?;
    let mut file = File::from(fd);
    file.write_all(&raw)
        .and_then(|()| file.seek(SeekFrom::Start(0)))
        .map_err(|_| DeployError::at(err_status, format!("{name}_memfd_write_failed")))?;
    fchmod(&file, Mode::from_bits_truncate(0o400))
        .map_err(|_| DeployError::at(err_status, format!("{name}_memfd_chmod_failed")))?;
    Ok(file)
}

pub(super) fn validate_uuid_canonical(raw: &str, tag: &str) -> DRes<String> {
    let parsed = Uuid::parse_str(raw)
        .ok()
        .filter(|u| !u.is_nil())
        .ok_or_else(|| DeployError::refused(format!("{tag}_invalid")))?;
    if parsed.hyphenated().to_string() != raw {
        return Err(DeployError::refused(format!("{tag}_invalid")));
    }
    Ok(raw.to_owned())
}

pub(super) fn parse_dev_cli_args(args: &[&str]) -> DRes<DevCliCommand> {
    match args {
        ["__internal-dev-pg"] => Ok(DevCliCommand::InternalPg),
        ["--input", raw_path] => Ok(DevCliCommand::Deploy {
            input_path: validate_abs_path(raw_path, "input")?,
        }),
        ["--inspect", "--operation-id", raw_id] => Ok(DevCliCommand::Inspect {
            operation_id: validate_uuid_canonical(raw_id, "operation_id")?,
        }),
        _ => Err(DeployError::refused("dev_deploy_invalid_args")),
    }
}

fn validate_binary_spec(name: &str, spec: &DevArtifactBinarySpec) -> DRes<()> {
    if spec.size == 0 || spec.size > MAX_MEMBER_BYTES {
        return Err(DeployError::refused(format!("binary_size_invalid:{name}")));
    }
    if !is_hex_lower(&spec.sha256, 64) {
        return Err(DeployError::refused(format!(
            "binary_sha256_invalid:{name}"
        )));
    }
    Ok(())
}

pub(super) fn split_parent_and_leaf<'a>(raw_path: &'a str, tag: &str) -> DRes<(&'a Path, &'a str)> {
    let path = Path::new(raw_path);
    let parent = path
        .parent()
        .ok_or_else(|| DeployError::refused(format!("{tag}_missing_parent")))?;
    let leaf = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| DeployError::refused(format!("{tag}_invalid_leaf")))?;
    Ok((parent, leaf))
}

fn validate_source_pins(req: &DevDeployRequest) -> DRes<()> {
    validate_abs_path(&req.source_root, "source_root")?;
    if !is_hex_lower(&req.source_commit, 40) || !is_hex_lower(&req.source_tree, 40) {
        return Err(DeployError::refused("source_git_pin_invalid"));
    }
    if req.source_commit == req.source_tree {
        return Err(DeployError::refused("source_commit_tree_swap"));
    }
    if !is_hex_lower(&req.operator_sha256, 64) {
        return Err(DeployError::refused("operator_sha256_invalid"));
    }
    Ok(())
}

fn validate_artifact_and_window(req: &DevDeployRequest, now_ms: i64) -> DRes<()> {
    validate_image_digest(&req.image_digest)?;
    validate_abs_path(&req.native_test_exe, "native_test_exe")?;
    if !is_hex_lower(&req.native_test_sha256, 64) {
        return Err(DeployError::refused("native_test_sha256_invalid"));
    }
    if !resolver_binding(RUN_PROFILE, &req.resolver_ipv4) {
        return Err(DeployError::refused("resolver_ipv4_not_global"));
    }
    validate_window_bounds(req.valid_from_ms, req.valid_until_ms, now_ms)
}

pub(super) fn validate_dev_request(req: &DevDeployRequest, now_ms: i64) -> DRes<()> {
    if req.version != DEV_REQUEST_VERSION {
        return Err(DeployError::refused("dev_request_version_invalid"));
    }
    validate_uuid_canonical(&req.operation_id, "operation_id")?;
    validate_source_pins(req)?;
    validate_abs_path(&req.artifact_dir, "artifact_dir")?;
    for (name, spec) in [
        ("duskweave", &req.binaries.duskweave),
        ("dw-boundary-launcher", &req.binaries.dw_boundary_launcher),
        ("dw-dns-capture", &req.binaries.dw_dns_capture),
        ("dw-dns-exporter", &req.binaries.dw_dns_exporter),
    ] {
        validate_binary_spec(name, spec)?;
    }
    validate_artifact_and_window(req, now_ms)
}

fn parse_dev_request_bytes(raw: &[u8], now_ms: i64) -> DRes<(DevDeployRequest, String)> {
    let text =
        std::str::from_utf8(raw).map_err(|_| DeployError::refused("dev_request_non_utf8"))?;
    let req: DevDeployRequest =
        serde_json::from_str(text).map_err(|_| DeployError::refused("dev_request_malformed"))?;
    validate_dev_request(&req, now_ms)?;
    Ok((req, sha256_hex(raw)))
}

pub(super) fn read_protected_dev_request(
    env: &DeployEnv,
    input_path: &Path,
    now_ms: i64,
) -> DRes<(DevDeployRequest, String)> {
    let raw_str = input_path
        .to_str()
        .ok_or_else(|| DeployError::refused("input_invalid_leaf"))?;
    let (parent, leaf) = split_parent_and_leaf(raw_str, "input")?;
    let parent_fd = open_dir_nofollow(parent, &env.expected_uids, &env.stop_at)?;
    let ctx = CustodyCtx::new(&env.expected_uids, ErrorStatus::Refused);
    let raw = read_protected_file_bytes(
        &parent_fd,
        leaf,
        ctx,
        Some(&[0o400, 0o600]),
        MAX_INTENT_BYTES,
    )?;
    parse_dev_request_bytes(&raw, now_ms)
}
