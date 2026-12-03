//! Never-started `--network none` OCI inspection container and CA/worker byte verification.

use super::super::custody::{
    CustodyCtx, create_exclusive_dir_in, open_dir_nofollow, open_protected_file_in,
    stream_hash_file,
};
use super::super::descriptor::{
    ErrorStatus, MAX_MEMBER_BYTES, PUBLIC_ROOT_MEMBER, PUBLIC_ROOT_SHA256, PUBLIC_ROOT_SIZE,
    PublicReleaseDescriptor,
};
use super::super::verify_elf64_aarch64;
use super::input::{DRes, DeployEnv, DeployError, os_random_hex};
use super::process::{OperationBudget, run_docker_status, run_docker_text};
use rustix::fd::OwnedFd;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

pub(super) const IMAGE_CA_PATH: &str = "/etc/duskweave/public-roots-2026-11-05.pem";
const EXTRACTED_CA_LEAF: &str = "public-roots-2026-11-05.pem";
const WORKER_NAMES: [&str; 2] = ["dw-dns-capture", "dw-dns-exporter"];

#[derive(Deserialize)]
struct ImageInspectDoc {
    #[serde(rename = "Id")]
    id: String,
    #[serde(rename = "Os")]
    os: String,
    #[serde(rename = "Architecture")]
    architecture: String,
    #[serde(rename = "RootFS")]
    root_fs: Option<ImageRootFs>,
}

#[derive(Deserialize)]
struct ImageRootFs {
    #[serde(rename = "Type")]
    kind: String,
    #[serde(rename = "Layers")]
    layers: Option<Vec<String>>,
}

pub(super) fn inspect_image_metadata(image_digest: &str, budget: OperationBudget) -> DRes<()> {
    let raw = run_docker_text(
        &["image", "inspect", "--format", "{{json .}}", image_digest],
        budget,
    )?;
    let doc: ImageInspectDoc = serde_json::from_str(raw.trim())
        .map_err(|_| DeployError::unknown("image_inspect_malformed"))?;
    if doc.id != image_digest {
        return Err(DeployError::refused("image_identity_mismatch"));
    }
    if (doc.os.as_str(), doc.architecture.as_str()) != ("linux", "arm64") {
        return Err(DeployError::refused("image_platform_mismatch"));
    }
    let Some(rfs) = doc.root_fs else {
        return Err(DeployError::refused("image_rootfs_invalid"));
    };
    let has_layers = rfs.layers.as_ref().is_some_and(|l| !l.is_empty());
    if (rfs.kind.as_str(), has_layers) != ("layers", true) {
        return Err(DeployError::refused("image_rootfs_invalid"));
    }
    Ok(())
}

fn container_present(cname: &str, budget: OperationBudget) -> DRes<bool> {
    let filter = format!("name=^/{cname}$");
    let listed = run_docker_text(
        &["ps", "-a", "--filter", &filter, "--format", "{{.ID}}"],
        budget,
    )
    .map_err(|_| DeployError::unknown("image_container_disposal_unresolved"))?;
    Ok(!listed.trim().is_empty())
}

fn remove_inspection_container(cname: &str, budget: OperationBudget) -> DRes<()> {
    if !container_present(cname, budget)? {
        return Ok(());
    }
    let out = run_docker_status(&["rm", "--force", cname], budget)
        .map_err(|_| DeployError::unknown("image_container_disposal_unresolved"))?;
    if out.code != Some(0) || container_present(cname, budget)? {
        return Err(DeployError::unknown("image_container_disposal_unresolved"));
    }
    Ok(())
}

fn verify_never_started_container(
    cname: &str,
    image_digest: &str,
    op_ref: &str,
    budget: OperationBudget,
) -> DRes<()> {
    let info = run_docker_text(
        &[
            "inspect",
            "--format",
            "{{.State.Running}}|{{.State.Status}}|{{.HostConfig.NetworkMode}}|{{.Image}}|{{index .Config.Labels \"org.duskweave.owner\"}}|{{index .Config.Labels \"org.duskweave.op\"}}",
            cname,
        ],
        budget,
    )?;
    let parts: Vec<&str> = info.trim().split('|').collect();
    if parts.as_slice()
        != [
            "false",
            "created",
            "none",
            image_digest,
            "public-https-deployment-r1",
            op_ref,
        ]
    {
        return Err(DeployError::refused("inspection_container_state_invalid"));
    }
    Ok(())
}

fn extract_and_verify_worker(
    cname: &str,
    stage_fd: &OwnedFd,
    stage_path: &Path,
    worker: &str,
    members: &BTreeMap<&str, (u64, &str)>,
    uids: &[u32],
    budget: OperationBudget,
) -> DRes<()> {
    let src = format!("{cname}:/{worker}");
    let dst = stage_path.join(worker);
    let dst_s = dst.to_string_lossy();
    let out = run_docker_status(&["cp", &src, &dst_s], budget)?;
    if out.code != Some(0) {
        return Err(DeployError::refused(format!(
            "image_worker_extract_failed:{worker}"
        )));
    }
    let &(exp_size, exp_sha) = members
        .get(worker)
        .ok_or_else(|| DeployError::refused("descriptor_member_missing"))?;
    verify_extracted_file(stage_fd, worker, exp_size, exp_sha, true, uids)
}

fn extract_and_verify_public_root(
    cname: &str,
    stage_fd: &OwnedFd,
    stage_path: &Path,
    members: &BTreeMap<&str, (u64, &str)>,
    uids: &[u32],
    budget: OperationBudget,
) -> DRes<()> {
    let ca_src = format!("{cname}:{IMAGE_CA_PATH}");
    let ca_dst = stage_path.join(EXTRACTED_CA_LEAF);
    let ca_dst_s = ca_dst.to_string_lossy();
    let out = run_docker_status(&["cp", &ca_src, &ca_dst_s], budget)?;
    if out.code != Some(0) {
        return Err(DeployError::refused("image_public_root_extract_failed"));
    }
    let &(ca_size, ca_sha) = members
        .get(PUBLIC_ROOT_MEMBER)
        .ok_or_else(|| DeployError::refused("descriptor_public_root_missing"))?;
    if (ca_size, ca_sha) != (PUBLIC_ROOT_SIZE, PUBLIC_ROOT_SHA256) {
        return Err(DeployError::refused("descriptor_public_root_refused"));
    }
    verify_extracted_file(
        stage_fd,
        EXTRACTED_CA_LEAF,
        PUBLIC_ROOT_SIZE,
        PUBLIC_ROOT_SHA256,
        false,
        uids,
    )
}

fn extract_and_verify_files(
    cname: &str,
    stage_fd: &OwnedFd,
    stage_path: &Path,
    desc: &PublicReleaseDescriptor,
    uids: &[u32],
    budget: OperationBudget,
) -> DRes<()> {
    let members: BTreeMap<&str, (u64, &str)> = desc
        .members
        .iter()
        .map(|m| (m.path.as_str(), (m.size, m.sha256.as_str())))
        .collect();
    for worker in WORKER_NAMES {
        extract_and_verify_worker(cname, stage_fd, stage_path, worker, &members, uids, budget)?;
    }
    extract_and_verify_public_root(cname, stage_fd, stage_path, &members, uids, budget)
}

fn verify_extracted_file(
    dir_fd: &OwnedFd,
    leaf: &str,
    exp_size: u64,
    exp_sha: &str,
    is_elf: bool,
    uids: &[u32],
) -> DRes<()> {
    const ALLOWED: [u32; 4] = [0o400, 0o444, 0o500, 0o555];
    let ctx = CustodyCtx::new(uids, ErrorStatus::Refused);
    let mut pf = open_protected_file_in(dir_fd, leaf, ctx, Some(&ALLOWED), MAX_MEMBER_BYTES)?;
    if pf.len != exp_size {
        return Err(DeployError::refused(format!(
            "image_member_size_mismatch:{leaf}"
        )));
    }
    if is_elf {
        verify_elf64_aarch64(&mut pf.file, leaf, ErrorStatus::Refused)?;
    }
    let sha = stream_hash_file(&mut pf, leaf, ctx, is_elf)?;
    if sha != exp_sha {
        return Err(DeployError::refused(format!(
            "image_member_digest_mismatch:{leaf}"
        )));
    }
    Ok(())
}

fn create_inspection_stage_dir(env: &DeployEnv) -> DRes<(OwnedFd, std::path::PathBuf)> {
    let scratch_parent = env
        .lock_path
        .parent()
        .ok_or_else(|| DeployError::refused("lock_missing_parent"))?;
    let report_fd = open_dir_nofollow(scratch_parent, &env.expected_uids, &env.stop_at)?;
    let stage_leaf = format!("image-extract-{}", os_random_hex(4)?);
    let stage_fd = create_exclusive_dir_in(
        &report_fd,
        &stage_leaf,
        0o700,
        CustodyCtx::new(&env.expected_uids, ErrorStatus::Refused),
    )?;
    Ok((stage_fd, scratch_parent.join(&stage_leaf)))
}

fn create_and_verify_inspection_container(
    cname: &str,
    stage_fd: &OwnedFd,
    stage_path: &Path,
    desc: &PublicReleaseDescriptor,
    op_ref: &str,
    uids: &[u32],
    budget: OperationBudget,
) -> DRes<()> {
    let op_lbl = format!("org.duskweave.op={op_ref}");
    let create_out = run_docker_status(
        &[
            "create",
            "--name",
            cname,
            "--label",
            "org.duskweave.owner=public-https-deployment-r1",
            "--label",
            &op_lbl,
            "--network",
            "none",
            "--read-only",
            "--log-driver",
            "none",
            "--entrypoint",
            "/dw-dns-exporter",
            &desc.image_digest,
        ],
        budget,
    )?;
    if create_out.code != Some(0) {
        return Err(DeployError::refused("inspection_container_create_failed"));
    }
    verify_never_started_container(cname, &desc.image_digest, op_ref, budget)?;
    extract_and_verify_files(cname, stage_fd, stage_path, desc, uids, budget)
}

pub(super) fn verify_image_via_inspection_container(
    env: &DeployEnv,
    desc: &PublicReleaseDescriptor,
    op_ref: &str,
    budget: OperationBudget,
) -> DRes<()> {
    inspect_image_metadata(&desc.image_digest, budget)?;
    let (stage_fd, stage_path) = create_inspection_stage_dir(env)?;
    let cname = format!("dw-pdc-inspect-{}", os_random_hex(6)?);
    let verify_res = create_and_verify_inspection_container(
        &cname,
        &stage_fd,
        &stage_path,
        desc,
        op_ref,
        &env.expected_uids,
        budget,
    );
    let cleanup_res = remove_inspection_container(&cname, budget);
    let _ = fs::remove_dir_all(&stage_path);
    cleanup_res?;
    verify_res
}
