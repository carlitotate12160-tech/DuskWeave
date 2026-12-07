//! Actual source, operator, binary artifact, native test-executable, and OCI image checks.

use super::super::super::custody::{
    CustodyCtx, open_dir_nofollow, open_protected_file_in, stream_hash_file,
};
use super::super::super::descriptor::{
    BINARY_MEMBERS, ErrorStatus, MAX_MEMBER_BYTES, MemberEntry, PURPOSE, RUN_PROFILE, sha256_hex,
};
use super::super::super::source::{OperatorPins, verify_operator_source};
use super::super::super::verify_elf64_aarch64;
use super::super::binding::QualificationManifest;
use super::super::host::HostSinks;
use super::super::image::{ImageArtifactSpec, verify_image_artifacts_via_inspection_container};
use super::super::input::{DRes, DeployEnv, DeployError, MAX_MANIFEST_BYTES, new_random_uuid_v4};
use super::super::process::OperationBudget;
use super::input::{DevDeployRequest, split_parent_and_leaf};
use rustix::fd::OwnedFd;
use std::collections::BTreeMap;
use std::path::Path;
#[cfg(not(test))]
use std::path::PathBuf;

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

pub(super) fn verify_artifact_dir_custody(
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

pub(super) fn verify_native_test_exe_custody(env: &DeployEnv, req: &DevDeployRequest) -> DRes<()> {
    let (parent, leaf) = split_parent_and_leaf(&req.native_test_exe, "native_test_exe")?;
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
    if sha != req.native_test_sha256 {
        return Err(DeployError::refused("native_test_exe_digest_mismatch"));
    }
    Ok(())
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

#[cfg(not(test))]
pub(super) fn verify_self_exe_custody(env: &DeployEnv) -> DRes<PathBuf> {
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

#[cfg(not(test))]
pub(super) fn extract_dev_pg_frame(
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
