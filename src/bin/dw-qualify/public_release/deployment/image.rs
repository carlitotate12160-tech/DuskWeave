//! Never-started `--network none` OCI inspection orchestration, reserved cleanup, and owned stage disposal.

mod container;

use super::super::custody::{
    CustodyCtx, create_exclusive_dir_in, open_dir_nofollow, open_protected_file_in,
    stream_hash_file,
};
use super::super::descriptor::{
    ErrorStatus, MAX_MEMBER_BYTES, MemberEntry, PUBLIC_ROOT_MEMBER, PUBLIC_ROOT_SHA256,
    PUBLIC_ROOT_SIZE, PublicReleaseDescriptor,
};
use super::super::verify_elf64_aarch64;
use super::input::{DRes, DeployEnv, DeployError, os_random_hex};
use super::process::{OperationBudget, run_docker_status, run_docker_text};
use container::{
    acquire_inspection_container, dispose_acquired_container, ensure_inspection_name_absent,
    verify_never_started_container,
};
pub(super) use container::{derive_inspection_container_name, recover_ambiguous_container};
use rustix::fd::OwnedFd;
use rustix::fs::{AtFlags, statat};
use rustix::io::Errno;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(super) const IMAGE_CA_PATH: &str = "/etc/duskweave/public-roots-2026-11-05.pem";
const EXTRACTED_CA_LEAF: &str = "public-roots-2026-11-05.pem";
const WORKER_NAMES: [&str; 2] = ["dw-dns-capture", "dw-dns-exporter"];
pub(super) const IMAGE_CLEANUP_RESERVE: Duration = Duration::from_secs(10);

pub(super) struct ImageArtifactSpec<'a> {
    pub image_digest: &'a str,
    pub worker_members: &'a [MemberEntry],
    pub check_descriptor_public_root: bool,
}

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

fn check_descriptor_public_root_entry(members: &BTreeMap<&str, (u64, &str)>) -> DRes<()> {
    let &(ca_size, ca_sha) = members
        .get(PUBLIC_ROOT_MEMBER)
        .ok_or_else(|| DeployError::refused("descriptor_public_root_missing"))?;
    if (ca_size, ca_sha) != (PUBLIC_ROOT_SIZE, PUBLIC_ROOT_SHA256) {
        return Err(DeployError::refused("descriptor_public_root_refused"));
    }
    Ok(())
}

fn extract_and_verify_public_root(
    cid: &str,
    stage_fd: &OwnedFd,
    stage_path: &Path,
    members: &BTreeMap<&str, (u64, &str)>,
    check_descriptor_public_root: bool,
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
    if check_descriptor_public_root {
        check_descriptor_public_root_entry(members)?;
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
    spec: &ImageArtifactSpec<'_>,
    uids: &[u32],
    budget: OperationBudget,
) -> DRes<()> {
    let members: BTreeMap<&str, (u64, &str)> = spec
        .worker_members
        .iter()
        .map(|m| (m.path.as_str(), (m.size, m.sha256.as_str())))
        .collect();
    for worker in WORKER_NAMES {
        extract_and_verify_worker(cid, stage_fd, stage_path, worker, &members, uids, budget)?;
    }
    extract_and_verify_public_root(
        cid,
        stage_fd,
        stage_path,
        &members,
        spec.check_descriptor_public_root,
        uids,
        budget,
    )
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

struct OwnedInspectionStage {
    parent_fd: OwnedFd,
    leaf: String,
    stage_fd: OwnedFd,
    stage_path: PathBuf,
}

impl OwnedInspectionStage {
    fn create(env: &DeployEnv) -> DRes<Self> {
        let scratch_parent = env
            .lock_path
            .parent()
            .ok_or_else(|| DeployError::refused("lock_missing_parent"))?;
        let parent_fd = open_dir_nofollow(scratch_parent, &env.expected_uids, &env.stop_at)?;
        let leaf = format!("image-extract-{}", os_random_hex(4)?);
        let stage_fd = create_exclusive_dir_in(
            &parent_fd,
            &leaf,
            0o700,
            CustodyCtx::new(&env.expected_uids, ErrorStatus::Refused),
        )?;
        Ok(Self {
            parent_fd,
            stage_path: scratch_parent.join(&leaf),
            leaf,
            stage_fd,
        })
    }

    fn dispose_confirmed(self) -> DRes<()> {
        let rm_res = fs::remove_dir_all(&self.stage_path);
        match rm_res {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(_) => return Err(DeployError::unknown("image_stage_dir_disposal_unresolved")),
        }
        match statat(
            &self.parent_fd,
            self.leaf.as_bytes(),
            AtFlags::SYMLINK_NOFOLLOW,
        ) {
            Err(Errno::NOENT) => Ok(()),
            _ => Err(DeployError::unknown("image_stage_dir_disposal_unresolved")),
        }
    }
}

fn combine_verify_and_disposal(verify_res: DRes<()>, cleanup_res: DRes<()>) -> DRes<()> {
    match (verify_res, cleanup_res) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(v), Ok(())) => Err(v),
        (Ok(()), Err(c)) => Err(c),
        (Err(v), Err(c)) => {
            if c.reason.starts_with("image_container_ambiguous_") {
                Err(c)
            } else {
                Err(DeployError::unknown(format!(
                    "image_verify_and_disposal_unresolved:{}",
                    v.reason
                )))
            }
        }
    }
}

fn verify_and_extract_acquired(
    cid: &str,
    cname: &str,
    stage: &OwnedInspectionStage,
    env: &DeployEnv,
    spec: &ImageArtifactSpec<'_>,
    op_ref: &str,
    work_budget: OperationBudget,
) -> DRes<()> {
    verify_never_started_container(cid, cname, spec.image_digest, op_ref, work_budget)?;
    super::check_test_fail("image_verify_after_create")?;
    extract_and_verify_files(
        cid,
        &stage.stage_fd,
        &stage.stage_path,
        spec,
        &env.expected_uids,
        work_budget,
    )
}

fn run_container_inspection(
    env: &DeployEnv,
    spec: &ImageArtifactSpec<'_>,
    cname: &str,
    op_ref: &str,
    stage: &OwnedInspectionStage,
    work_budget: OperationBudget,
    cleanup_budget: OperationBudget,
) -> (DRes<()>, DRes<()>) {
    match acquire_inspection_container(cname, spec.image_digest, op_ref, work_budget) {
        Ok(cid) => {
            let res =
                verify_and_extract_acquired(&cid, cname, stage, env, spec, op_ref, work_budget);
            let clean =
                dispose_acquired_container(&cid, cname, spec.image_digest, op_ref, cleanup_budget);
            (res, clean)
        }
        Err(create_err) => {
            let clean =
                recover_ambiguous_container(cname, spec.image_digest, op_ref, cleanup_budget);
            (Err(create_err), clean)
        }
    }
}

pub(super) fn verify_image_artifacts_via_inspection_container(
    env: &DeployEnv,
    spec: &ImageArtifactSpec<'_>,
    op_ref: &str,
    budget: OperationBudget,
) -> DRes<()> {
    let rem_work = budget.remaining_before_reap()?;
    let min_cleanup = budget.reap_grace() + Duration::from_millis(50);
    let reserve = IMAGE_CLEANUP_RESERVE.min((rem_work / 2).max(min_cleanup));
    let (work_budget, cleanup_budget) = budget.split_cleanup_reserve(reserve)?;
    let cname = derive_inspection_container_name(op_ref)?;
    inspect_image_metadata(spec.image_digest, work_budget)?;
    let stage = OwnedInspectionStage::create(env)?;
    if let Err(pre_err) = ensure_inspection_name_absent(&cname, work_budget) {
        return combine_verify_and_disposal(Err(pre_err), stage.dispose_confirmed());
    }
    let (verify_res, ctr_clean) = run_container_inspection(
        env,
        spec,
        &cname,
        op_ref,
        &stage,
        work_budget,
        cleanup_budget,
    );
    let dir_clean = stage.dispose_confirmed();
    combine_verify_and_disposal(verify_res, ctr_clean.and(dir_clean))
}

pub(super) fn verify_image_via_inspection_container(
    env: &DeployEnv,
    desc: &PublicReleaseDescriptor,
    op_ref: &str,
    budget: OperationBudget,
) -> DRes<()> {
    let spec = ImageArtifactSpec {
        image_digest: &desc.image_digest,
        worker_members: &desc.members,
        check_descriptor_public_root: true,
    };
    verify_image_artifacts_via_inspection_container(env, &spec, op_ref, budget)
}
