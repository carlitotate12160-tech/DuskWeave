//! Never-started `--network none` OCI inspection container with reserved cleanup budget and ID-pinned disposal.

use super::super::custody::{
    CustodyCtx, create_exclusive_dir_in, open_dir_nofollow, open_protected_file_in,
    stream_hash_file,
};
use super::super::descriptor::{
    ErrorStatus, MAX_MEMBER_BYTES, PUBLIC_ROOT_MEMBER, PUBLIC_ROOT_SHA256, PUBLIC_ROOT_SIZE,
    PublicReleaseDescriptor, is_hex_lower,
};
use super::super::verify_elf64_aarch64;
use super::input::{DRes, DeployEnv, DeployError, os_random_hex};
use super::process::{OperationBudget, run_docker_status, run_docker_text};
use rustix::fd::OwnedFd;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

pub(super) const IMAGE_CA_PATH: &str = "/etc/duskweave/public-roots-2026-11-05.pem";
const EXTRACTED_CA_LEAF: &str = "public-roots-2026-11-05.pem";
const WORKER_NAMES: [&str; 2] = ["dw-dns-capture", "dw-dns-exporter"];
const OWNER_LABEL: &str = "public-https-deployment-r1";
pub(super) const IMAGE_CLEANUP_RESERVE: Duration = Duration::from_secs(10);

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

fn inspect_owned_container_identity(
    cid: &str,
    op_ref: &str,
    budget: OperationBudget,
) -> DRes<Option<String>> {
    let out = run_docker_status(
        &[
            "inspect",
            "--format",
            "{{.Id}}|{{index .Config.Labels \"org.duskweave.owner\"}}|{{index .Config.Labels \"org.duskweave.op\"}}",
            cid,
        ],
        budget,
    )
    .map_err(|_| DeployError::unknown("image_container_disposal_unresolved"))?;
    if out.code != Some(0) {
        return Ok(None);
    }
    let text = String::from_utf8(out.stdout)
        .map_err(|_| DeployError::unknown("image_container_disposal_unresolved"))?;
    let parts: Vec<&str> = text.trim().split('|').collect();
    if parts.as_slice() != [cid, OWNER_LABEL, op_ref] {
        return Err(DeployError::unknown("image_container_identity_mismatch"));
    }
    Ok(Some(cid.to_owned()))
}

fn force_rm_and_confirm(cid: &str, op_ref: &str, cleanup_budget: OperationBudget) -> DRes<()> {
    let out = run_docker_status(&["rm", "--force", cid], cleanup_budget)
        .map_err(|_| DeployError::unknown("image_container_disposal_unresolved"))?;
    if out.code != Some(0)
        || inspect_owned_container_identity(cid, op_ref, cleanup_budget)?.is_some()
    {
        return Err(DeployError::unknown("image_container_disposal_unresolved"));
    }
    Ok(())
}

fn remove_owned_inspection_container(
    cid: &str,
    op_ref: &str,
    cleanup_budget: OperationBudget,
) -> DRes<()> {
    if super::check_test_fail("image_cleanup").is_err() {
        let _ = run_docker_status(&["rm", "--force", cid], cleanup_budget);
        return Err(DeployError::unknown("image_container_disposal_unresolved"));
    }
    if inspect_owned_container_identity(cid, op_ref, cleanup_budget)?.is_none() {
        return Ok(());
    }
    force_rm_and_confirm(cid, op_ref, cleanup_budget)
}

fn verify_never_started_container(
    cid: &str,
    image_digest: &str,
    op_ref: &str,
    budget: OperationBudget,
) -> DRes<()> {
    let info = run_docker_text(
        &[
            "inspect",
            "--format",
            "{{.Id}}|{{.State.Running}}|{{.State.Status}}|{{.HostConfig.NetworkMode}}|{{.Image}}|{{index .Config.Labels \"org.duskweave.owner\"}}|{{index .Config.Labels \"org.duskweave.op\"}}",
            cid,
        ],
        budget,
    )?;
    let parts: Vec<&str> = info.trim().split('|').collect();
    if parts.as_slice()
        != [
            cid,
            "false",
            "created",
            "none",
            image_digest,
            OWNER_LABEL,
            op_ref,
        ]
    {
        return Err(DeployError::refused("inspection_container_state_invalid"));
    }
    Ok(())
}

fn extract_and_verify_worker(
    cid: &str,
    stage_fd: &OwnedFd,
    stage_path: &Path,
    worker: &str,
    members: &BTreeMap<&str, (u64, &str)>,
    uids: &[u32],
    budget: OperationBudget,
) -> DRes<()> {
    let src = format!("{cid}:/{worker}");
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
    cid: &str,
    stage_fd: &OwnedFd,
    stage_path: &Path,
    members: &BTreeMap<&str, (u64, &str)>,
    uids: &[u32],
    budget: OperationBudget,
) -> DRes<()> {
    let ca_src = format!("{cid}:{IMAGE_CA_PATH}");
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
    cid: &str,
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
        extract_and_verify_worker(cid, stage_fd, stage_path, worker, &members, uids, budget)?;
    }
    extract_and_verify_public_root(cid, stage_fd, stage_path, &members, uids, budget)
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

fn create_inspection_container(
    cname: &str,
    image_digest: &str,
    op_ref: &str,
    work_budget: OperationBudget,
) -> DRes<String> {
    let op_lbl = format!("org.duskweave.op={op_ref}");
    let owner_lbl = format!("org.duskweave.owner={OWNER_LABEL}");
    let create_out = run_docker_status(
        &[
            "create",
            "--name",
            cname,
            "--label",
            &owner_lbl,
            "--label",
            &op_lbl,
            "--network",
            "none",
            "--read-only",
            "--log-driver",
            "none",
            "--entrypoint",
            "/dw-dns-exporter",
            image_digest,
        ],
        work_budget,
    )?;
    if create_out.code != Some(0) {
        return Err(DeployError::refused("inspection_container_create_failed"));
    }
    let cid = String::from_utf8(create_out.stdout)
        .map_err(|_| DeployError::unknown("inspection_container_id_invalid"))?
        .trim()
        .to_owned();
    if !is_hex_lower(&cid, 64) {
        return Err(DeployError::unknown("inspection_container_id_invalid"));
    }
    Ok(cid)
}

fn combine_verify_and_disposal(verify_res: DRes<()>, cleanup_res: DRes<()>) -> DRes<()> {
    match (verify_res, cleanup_res) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(v), Ok(())) => Err(v),
        (Ok(()), Err(c)) => Err(c),
        (Err(v), Err(_)) => Err(DeployError::unknown(format!(
            "image_verify_and_disposal_unresolved:{}",
            v.reason
        ))),
    }
}

fn cleanup_stage_dir(stage_path: &Path) -> DRes<()> {
    if fs::remove_dir_all(stage_path).is_err() && stage_path.exists() {
        return Err(DeployError::unknown("image_stage_dir_disposal_unresolved"));
    }
    Ok(())
}

pub(super) fn verify_image_via_inspection_container(
    env: &DeployEnv,
    desc: &PublicReleaseDescriptor,
    op_ref: &str,
    budget: OperationBudget,
) -> DRes<()> {
    let reserve =
        IMAGE_CLEANUP_RESERVE.min((budget.child_timeout()? / 2).max(Duration::from_millis(100)));
    let (work_budget, cleanup_budget) = budget.split_cleanup_reserve(reserve)?;
    inspect_image_metadata(&desc.image_digest, work_budget)?;
    let (stage_fd, stage_path) = create_inspection_stage_dir(env)?;
    let cname = format!("dw-pdc-inspect-{}", os_random_hex(6)?);
    let cid = match create_inspection_container(&cname, &desc.image_digest, op_ref, work_budget) {
        Ok(id) => id,
        Err(e) => {
            let _ = cleanup_stage_dir(&stage_path);
            return Err(e);
        }
    };
    let verify_res = verify_never_started_container(&cid, &desc.image_digest, op_ref, work_budget)
        .and_then(|()| {
            super::check_test_fail("image_verify_after_create")?;
            extract_and_verify_files(
                &cid,
                &stage_fd,
                &stage_path,
                desc,
                &env.expected_uids,
                work_budget,
            )
        });
    let ctr_clean = remove_owned_inspection_container(&cid, op_ref, cleanup_budget);
    let dir_clean = cleanup_stage_dir(&stage_path);
    let cleanup_res = ctr_clean.and(dir_clean);
    combine_verify_and_disposal(verify_res, cleanup_res)
}
