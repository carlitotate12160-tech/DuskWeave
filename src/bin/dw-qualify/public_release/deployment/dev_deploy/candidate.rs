//! Actual source, operator, binary artifact, native test-executable, and OCI image checks.

use super::super::super::custody::{
    CustodyCtx, open_dir_nofollow, open_protected_file_in, stream_hash_file,
};
use super::super::super::descriptor::{
    BINARY_MEMBERS, ErrorStatus, MAX_MEMBER_BYTES, MemberEntry, PURPOSE, RUN_PROFILE, sha256_hex,
};
use super::super::super::source::{OperatorPins, verify_operator_source};
use super::super::super::verify_elf64_aarch64;
use super::super::binding::{CandidateSqlRow, QualificationManifest};
use super::super::files::PhaseJournal;
use super::super::host::HostSinks;
use super::super::image::{ImageArtifactSpec, verify_image_artifacts_via_inspection_container};
use super::super::input::{
    DRes, DeployEnv, DeployError, MAX_MANIFEST_BYTES, new_random_uuid_v4, os_random_hex,
};
use super::super::process::OperationBudget;
use super::input::{
    DEV_NATIVE_SELECTOR, DevDeployRequest, DevPgRequest, NativeVerifierFailure,
    NativeVerifierRequest, SqlStateCounts, split_parent_and_leaf,
};
use rustix::fd::OwnedFd;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use uuid::Uuid;

const NATIVE_REQ_VERSION: &str = "m1_dev_native_verifier_v1";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct ManifestObservation {
    pub present: bool,
    pub sha256: Option<String>,
    pub parsed: Option<QualificationManifest>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct DevDeployReceipt {
    pub status: String,
    pub operation_id: String,
    pub qualification_ref: String,
    pub ready_for_authorized_run: bool,
    pub public_effect_verified: bool,
    pub pilot_ready: bool,
    pub manifest_sha256: String,
    pub image_digest: String,
    pub database: String,
    pub admin_role: String,
    pub installed_hashes: BTreeMap<String, String>,
    pub native_witness_sha256: String,
    pub core_sentinel_disposition: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct DevFailureRecord {
    pub status: String,
    pub operation_id: String,
    pub reason: String,
    pub manifest_quarantined: bool,
    pub invalidation_confirmed: bool,
    pub possible_committed_sql: bool,
    pub runtime_refusal_guaranteed: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct DevInspectReport {
    pub status: String,
    pub operation_id: String,
    pub effective_disposition: String,
    pub request: Option<DevDeployRequest>,
    pub phase_journal: Option<PhaseJournal>,
    pub candidate_manifest: Option<QualificationManifest>,
    pub active_manifest: ManifestObservation,
    pub sql_row: Option<CandidateSqlRow>,
    pub sql_state: Option<SqlStateCounts>,
    pub installed_hashes_match: Option<bool>,
    pub failure_record: Option<DevFailureRecord>,
    pub native_verifier_failure: Option<NativeVerifierFailure>,
    pub receipt: Option<DevDeployReceipt>,
}

const EXECUTABLE_MODES: [u32; 6] = [0o400, 0o444, 0o500, 0o555, 0o700, 0o755];
const NATIVE_TEST_MODES: [u32; 4] = [0o500, 0o555, 0o700, 0o755];

fn verify_one_binary_artifact(art_dir: &OwnedFd, entry: &MemberEntry, uids: &[u32]) -> DRes<()> {
    let name = entry.path.as_str();
    let ctx = CustodyCtx::new(uids, ErrorStatus::Refused);
    let mut pf = open_protected_file_in(
        art_dir,
        name,
        ctx,
        Some(&EXECUTABLE_MODES),
        MAX_MEMBER_BYTES,
    )?;
    if pf.len != entry.size {
        return Err(DeployError::refused(format!(
            "artifact_size_mismatch:{name}"
        )));
    }
    verify_elf64_aarch64(&mut pf.file, name, ErrorStatus::Refused)?;
    let actual_sha = stream_hash_file(&mut pf, name, ctx, true)?;
    if actual_sha != entry.sha256 {
        return Err(DeployError::refused(format!(
            "artifact_digest_mismatch:{name}"
        )));
    }
    Ok(())
}

pub(in super::super) fn verify_artifact_dir_custody(
    env: &DeployEnv,
    req: &DevDeployRequest,
    members: &[MemberEntry; 4],
) -> DRes<OwnedFd> {
    let art_dir = open_dir_nofollow(
        Path::new(&req.artifact_dir),
        &env.expected_uids,
        &env.stop_at,
    )?;
    for name in BINARY_MEMBERS {
        let entry = members
            .iter()
            .find(|m| m.path == name)
            .ok_or_else(|| DeployError::refused(format!("artifact_entry_missing:{name}")))?;
        verify_one_binary_artifact(&art_dir, entry, &env.expected_uids)?;
    }
    Ok(art_dir)
}

fn verify_native_exe_digest(
    env: &DeployEnv,
    parent: &Path,
    leaf: &str,
    expected_sha: &str,
) -> DRes<()> {
    let parent_fd = open_dir_nofollow(parent, &env.expected_uids, &env.stop_at)?;
    let ctx = CustodyCtx::new(&env.expected_uids, ErrorStatus::Refused);
    let mut pf = open_protected_file_in(
        &parent_fd,
        leaf,
        ctx,
        Some(&NATIVE_TEST_MODES),
        MAX_MEMBER_BYTES,
    )?;
    verify_elf64_aarch64(&mut pf.file, leaf, ErrorStatus::Refused)?;
    let sha = stream_hash_file(&mut pf, leaf, ctx, true)?;
    if sha != expected_sha {
        return Err(DeployError::refused("native_test_exe_digest_mismatch"));
    }
    Ok(())
}

pub(in super::super) fn verify_native_test_exe_custody(
    env: &DeployEnv,
    req: &DevDeployRequest,
) -> DRes<()> {
    let path = Path::new(&req.native_test_exe);
    if path.starts_with(&env.install_bin_dir) {
        return Err(DeployError::refused("native_test_exe_inside_install_dir"));
    }
    let (parent, leaf) = split_parent_and_leaf(&req.native_test_exe, "native_test_exe")?;
    verify_native_exe_digest(env, parent, leaf, &req.native_test_sha256)
}

pub(super) fn verify_dev_candidate(
    env: &DeployEnv,
    req: &DevDeployRequest,
    members: &[MemberEntry; 4],
    budget: OperationBudget,
) -> DRes<OwnedFd> {
    let pins = OperatorPins {
        operator_commit: &req.source_commit,
        operator_tree: &req.source_tree,
        operator_sha256: &req.operator_sha256,
    };
    verify_operator_source(
        Path::new(&req.source_root),
        &pins,
        &env.expected_uids,
        &env.operator_exe_uids,
        &env.stop_at,
        None,
        env.operator_exe_override.as_deref(),
    )?;
    let art_dir = verify_artifact_dir_custody(env, req, members)?;
    verify_native_test_exe_custody(env, req)?;
    let image_spec = ImageArtifactSpec {
        image_digest: &req.image_digest,
        worker_members: &members[2..4],
        check_descriptor_public_root: false,
    };
    verify_image_artifacts_via_inspection_container(env, &image_spec, &req.operation_id, budget)?;
    Ok(art_dir)
}

pub(in super::super) fn verify_self_exe_custody(env: &DeployEnv) -> DRes<PathBuf> {
    let exe = match env.operator_exe_override.as_deref() {
        Some(p) => p.to_path_buf(),
        None => std::fs::read_link("/proc/self/exe")
            .map_err(|_| DeployError::unknown("dev_pg_self_exe_failed"))?,
    };
    let (Some(parent), Some(leaf)) = (exe.parent(), exe.file_name().and_then(|n| n.to_str()))
    else {
        return Err(DeployError::unknown("dev_pg_exe_invalid"));
    };
    let dir_fd = open_dir_nofollow(parent, &env.operator_exe_uids, &env.stop_at)
        .map_err(|e| DeployError::unknown(e.reason))?;
    let ctx = CustodyCtx::new(&env.operator_exe_uids, ErrorStatus::Incomplete);
    let _pf = open_protected_file_in(
        &dir_fd,
        leaf,
        ctx,
        Some(&[0o755, 0o555, 0o700, 0o500]),
        MAX_MEMBER_BYTES,
    )
    .map_err(|e| DeployError::unknown(e.reason))?;
    Ok(exe)
}

pub(in super::super) fn extract_dev_pg_frame(
    stdout: &[u8],
    prefix: &str,
) -> DRes<super::input::DevPgResponse> {
    let text =
        std::str::from_utf8(stdout).map_err(|_| DeployError::unknown("dev_pg_output_non_utf8"))?;
    let mut frames = text
        .lines()
        .filter_map(|l| Some(&l[l.find(prefix)? + prefix.len()..]));
    let json = frames
        .next()
        .ok_or_else(|| DeployError::unknown("dev_pg_frame_missing"))?;
    if frames.next().is_some() {
        return Err(DeployError::unknown("dev_pg_frame_duplicate"));
    }
    serde_json::from_str(json.trim()).map_err(|_| DeployError::unknown("dev_pg_frame_malformed"))
}

pub(super) fn installed_binary_hashes(installed: &BTreeMap<String, String>) -> DRes<[String; 4]> {
    let mut out = Vec::with_capacity(4);
    for k in BINARY_MEMBERS {
        out.push(
            installed
                .get(k)
                .cloned()
                .ok_or_else(|| DeployError::incomplete(format!("missing_installed_hash:{k}")))?,
        );
    }
    let exp = out.pop().unwrap_or_default();
    let cap = out.pop().unwrap_or_default();
    let laun = out.pop().unwrap_or_default();
    let rel = out.pop().unwrap_or_default();
    Ok([rel, laun, cap, exp])
}

pub(super) fn build_and_serialize_manifest(
    req: &DevDeployRequest,
    installed: &BTreeMap<String, String>,
    host: &HostSinks,
) -> DRes<(QualificationManifest, Vec<u8>, String)> {
    let [rel, laun, cap, exp] = installed_binary_hashes(installed)?;
    let manifest = QualificationManifest {
        qualification_ref: new_random_uuid_v4()?.to_string(),
        run_profile: RUN_PROFILE.to_owned(),
        purpose: PURPOSE.to_owned(),
        release_sha256: rel,
        launcher_sha256: laun,
        capture_sha256: cap,
        exporter_sha256: exp,
        image_digest: req.image_digest.clone(),
        boot_id: host.boot_id.to_string(),
        core_uid: host.core.uid,
        resolver_ipv4: req.resolver_ipv4.clone(),
        valid_from_ms: req.valid_from_ms,
        valid_until_ms: req.valid_until_ms,
    };
    let mut raw = serde_json::to_vec_pretty(&manifest)
        .map_err(|_| DeployError::incomplete("candidate_manifest_serialize_failed"))?;
    raw.push(b'\n');
    if raw.len() > MAX_MANIFEST_BYTES || std::str::from_utf8(&raw).is_err() {
        return Err(DeployError::incomplete("candidate_manifest_exceeds_limit"));
    }
    let sha = sha256_hex(&raw);
    Ok((manifest, raw, sha))
}

fn verify_dev_pg_fd_custody<F: rustix::fd::AsFd>(fd: &F) -> DRes<()> {
    let st =
        rustix::fs::fstat(fd).map_err(|_| DeployError::refused("dev_pg_stdin_fstat_failed"))?;
    if rustix::fs::FileType::from_raw_mode(st.st_mode) != rustix::fs::FileType::RegularFile
        || st.st_uid != rustix::process::geteuid().as_raw()
    {
        return Err(DeployError::refused("dev_pg_stdin_custody_refused"));
    }
    Ok(())
}

pub(in super::super) fn read_dev_pg_req_from_fd<F: rustix::fd::AsFd + std::io::Read>(
    fd: F,
    max_bytes: usize,
) -> DRes<DevPgRequest> {
    use std::io::Read as _;
    verify_dev_pg_fd_custody(&fd)?;
    let mut buf = Vec::new();
    fd.take((max_bytes + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|_| DeployError::unknown("dev_pg_stdin_read_failed"))?;
    if buf.is_empty() || buf.len() > max_bytes {
        return Err(DeployError::unknown("dev_pg_stdin_size_invalid"));
    }
    serde_json::from_slice(&buf).map_err(|_| DeployError::unknown("dev_pg_req_malformed"))
}

pub(super) fn read_dev_pg_stdin_req(max_bytes: usize) -> DRes<DevPgRequest> {
    read_dev_pg_req_from_fd(std::io::stdin(), max_bytes)
}

pub(in super::super) fn find_exact_selector(list_stdout: &[u8]) -> DRes<String> {
    let text = std::str::from_utf8(list_stdout)
        .map_err(|_| DeployError::refused("native_test_list_non_utf8"))?;
    let mut matches = text
        .lines()
        .filter_map(|line| line.strip_suffix(": test"))
        .filter(|name| {
            *name == DEV_NATIVE_SELECTOR || name.ends_with(&format!("::{DEV_NATIVE_SELECTOR}"))
        });
    let exact = matches
        .next()
        .ok_or_else(|| DeployError::refused("native_test_selector_missing"))?;
    if matches.next().is_some() {
        return Err(DeployError::refused("native_test_selector_ambiguous"));
    }
    Ok(exact.to_owned())
}

pub(in super::super) fn verify_libtest_summary(stdout: &[u8]) -> DRes<()> {
    let text = std::str::from_utf8(stdout)
        .map_err(|_| DeployError::incomplete("native_verifier_output_non_utf8"))?;
    let passed_one = text
        .lines()
        .any(|l| l.contains("test result: ok.") && l.contains("1 passed; 0 failed; 0 ignored"));
    if !passed_one || text.contains("0 passed;") {
        return Err(DeployError::refused("native_verifier_zero_or_failed_tests"));
    }
    Ok(())
}

pub(super) fn build_native_req(
    env: &DeployEnv,
    req: &DevDeployRequest,
    installed: &BTreeMap<String, String>,
    boot_id: Uuid,
    witness_leaf: &str,
) -> DRes<NativeVerifierRequest> {
    let hash = |k: &str| {
        installed
            .get(k)
            .cloned()
            .ok_or_else(|| DeployError::incomplete(format!("missing_installed_hash:{k}")))
    };
    Ok(NativeVerifierRequest {
        version: NATIVE_REQ_VERSION.to_owned(),
        operation_id: req.operation_id.clone(),
        nonce: os_random_hex(16)?,
        source_commit: req.source_commit.clone(),
        source_tree: req.source_tree.clone(),
        native_test_exe: req.native_test_exe.clone(),
        native_test_sha256: req.native_test_sha256.clone(),
        image_digest: req.image_digest.clone(),
        boot_id: boot_id.to_string(),
        launcher_sha256: hash("dw-boundary-launcher")?,
        capture_sha256: hash("dw-dns-capture")?,
        exporter_sha256: hash("dw-dns-exporter")?,
        witness_path: env
            .report_root
            .join(&req.operation_id)
            .join(witness_leaf)
            .to_string_lossy()
            .into_owned(),
        resolver_ipv4: req.resolver_ipv4.clone(),
    })
}
