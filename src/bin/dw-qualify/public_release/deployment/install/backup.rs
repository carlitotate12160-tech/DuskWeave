//! Existing binary and active-manifest backup routines for deployment installation.

use super::super::super::custody::{
    CustodyCtx, create_exclusive_dir_in, fsync_dirs, open_protected_file_in, stream_hash_file,
};
use super::super::super::descriptor::{BINARY_MEMBERS, ErrorStatus, MemberEntry};
use super::super::files::{write_exclusive_owned_bytes_in, write_root_json_exclusive};
use super::super::input::{DRes, DeployError, DeployStatus};
use super::super::install_observe::{ActiveManifestObs, BackupManifest, PreviousBinaryRecord};
use super::super::install_verify::{CopySpec, stream_copy_verified};
use rustix::fd::OwnedFd;
use std::collections::BTreeMap;

pub(super) fn verify_all_installed_binaries(
    bin_dir: &OwnedFd,
    ctx: CustodyCtx<'_>,
    artifacts: &[MemberEntry],
    modes: &'static [u32],
    err_status: DeployStatus,
) -> DRes<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for name in BINARY_MEMBERS {
        let entry = artifacts
            .iter()
            .find(|m| m.path == name)
            .ok_or_else(|| DeployError::at(err_status, format!("artifact_missing:{name}")))?;
        let mut pf = open_protected_file_in(bin_dir, &entry.path, ctx, Some(modes), entry.size)
            .map_err(|e| DeployError::at(err_status, e.reason))?;
        let sha = stream_hash_file(&mut pf, &entry.path, ctx, true)
            .map_err(|e| DeployError::at(err_status, e.reason))?;
        if pf.len != entry.size || sha != entry.sha256 {
            return Err(DeployError::at(
                err_status,
                format!("installed_digest_mismatch:{}", entry.path),
            ));
        }
        out.insert(entry.path.clone(), sha);
    }
    Ok(out)
}

fn backup_one_binary(
    bin_dir: &OwnedFd,
    bak_dir: &OwnedFd,
    rec: &PreviousBinaryRecord,
    uids: &[u32],
) -> DRes<()> {
    if !rec.present {
        return Ok(());
    }
    let (Some(sha), Some(len), Some(leaf)) =
        (rec.sha256.as_deref(), rec.size, rec.backup_leaf.as_deref())
    else {
        return Err(DeployError::incomplete("backup_binary_metadata_incomplete"));
    };
    stream_copy_verified(
        bin_dir,
        bak_dir,
        CopySpec {
            src_leaf: &rec.name,
            dst_leaf: leaf,
            expected_sha: sha,
            expected_len: len,
            mode: 0o400,
            verify_elf: false,
            err_status: ErrorStatus::Incomplete,
        },
        uids,
    )
}

fn backup_active_manifest_blob(
    bak_dir: &OwnedFd,
    old_manifest: &ActiveManifestObs,
    uids: &[u32],
) -> DRes<()> {
    if !old_manifest.record.present {
        return Ok(());
    }
    let (Some(raw), Some(leaf)) = (
        old_manifest.raw_bytes.as_deref(),
        old_manifest.record.backup_leaf.as_deref(),
    ) else {
        return Err(DeployError::incomplete(
            "backup_manifest_metadata_incomplete",
        ));
    };
    let owner = (
        rustix::process::geteuid().as_raw(),
        rustix::process::getegid().as_raw(),
    );
    write_exclusive_owned_bytes_in(bak_dir, leaf, raw, 0o400, owner, uids)?;
    Ok(())
}

pub(super) fn create_backup_dir(
    report_dir: &OwnedFd,
    bin_dir: &OwnedFd,
    qref: &str,
    old_bins: &[PreviousBinaryRecord],
    old_manifest: &ActiveManifestObs,
    uids: &[u32],
) -> DRes<(OwnedFd, String)> {
    let ctx = CustodyCtx::new(uids, ErrorStatus::Refused);
    let bak_dir = create_exclusive_dir_in(report_dir, "install-backup", 0o700, ctx)?;
    for rec in old_bins {
        backup_one_binary(bin_dir, &bak_dir, rec, uids)?;
    }
    backup_active_manifest_blob(&bak_dir, old_manifest, uids)?;
    let manifest = BackupManifest {
        qualification_ref: qref.to_owned(),
        binaries: old_bins.to_vec(),
        active_manifest: old_manifest.record.clone(),
    };
    let (sha, _) =
        write_root_json_exclusive(&bak_dir, "backup-manifest.json", &manifest, 0o400, uids)?;
    fsync_dirs(&[&bak_dir, report_dir])?;
    Ok((bak_dir, sha))
}
