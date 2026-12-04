//! Observation of previous installed binaries, optional expired legacy manifest, and backup structs.

use super::super::custody::{
    CustodyCtx, open_dir_nofollow, open_protected_file_in, read_protected_file_bytes,
    stream_hash_file,
};
use super::super::descriptor::{BINARY_MEMBERS, ErrorStatus, MAX_MEMBER_BYTES, sha256_hex};
use super::input::{DRes, DeployEnv, DeployError, DeployStatus, MAX_MANIFEST_BYTES};
use rustix::fd::OwnedFd;
use rustix::fs::{AtFlags, statat};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};
use std::path::Path;

const LEGACY_DNS_RUN_PROFILE: &str = "autonomous-dns-genai-live-v1";
const EXISTING_BIN_MODES: [u32; 4] = [0o755, 0o555, 0o700, 0o500];
const MANIFEST_MODES: [u32; 2] = [0o400, 0o444];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct PreviousBinaryRecord {
    pub name: String,
    pub present: bool,
    pub sha256: Option<String>,
    pub size: Option<u64>,
    pub mode: Option<u32>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub backup_leaf: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct ActiveManifestRecord {
    pub present: bool,
    pub sha256: Option<String>,
    pub size: Option<u64>,
    pub backup_leaf: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct BackupManifest {
    pub qualification_ref: String,
    pub binaries: Vec<PreviousBinaryRecord>,
    pub active_manifest: ActiveManifestRecord,
}

#[derive(Debug, Clone)]
pub(super) struct ActiveManifestObs {
    pub record: ActiveManifestRecord,
    pub raw_bytes: Option<Vec<u8>>,
}

fn split_parent_leaf<'a>(path: &'a Path, tag: &str) -> DRes<(&'a Path, &'a str)> {
    let parent = path
        .parent()
        .ok_or_else(|| DeployError::refused(format!("{tag}_missing_parent")))?;
    let leaf = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| DeployError::refused(format!("{tag}_invalid_leaf")))?;
    Ok((parent, leaf))
}

fn status_to_deploy(status: ErrorStatus) -> DeployStatus {
    match status {
        ErrorStatus::Refused => DeployStatus::Refused,
        ErrorStatus::Incomplete => DeployStatus::Incomplete,
    }
}

pub(super) fn open_bin_dir(
    env: &DeployEnv,
    status: ErrorStatus,
) -> DRes<(OwnedFd, CustodyCtx<'_>)> {
    let dir = open_dir_nofollow(&env.install_bin_dir, &env.expected_uids, &env.stop_at)
        .map_err(|e| DeployError::at(status_to_deploy(status), e.reason))?;
    Ok((dir, CustodyCtx::new(&env.expected_uids, status)))
}

fn read_present_previous_binary(
    bin_dir: &OwnedFd,
    name: &str,
    st: rustix::fs::Stat,
    ctx: CustodyCtx,
) -> DRes<PreviousBinaryRecord> {
    let mut pf = open_protected_file_in(
        bin_dir,
        name,
        ctx,
        Some(&EXISTING_BIN_MODES),
        MAX_MEMBER_BYTES,
    )?;
    let len = pf.len;
    let sha = stream_hash_file(&mut pf, name, ctx, false)?;
    Ok(PreviousBinaryRecord {
        name: name.to_owned(),
        present: true,
        sha256: Some(sha),
        size: Some(len),
        mode: Some(st.st_mode & 0o7777),
        uid: Some(st.st_uid),
        gid: Some(st.st_gid),
        backup_leaf: Some(format!("{name}.bak")),
    })
}

fn observe_one_previous_binary(
    bin_dir: &OwnedFd,
    name: &str,
    ctx: CustodyCtx,
) -> DRes<PreviousBinaryRecord> {
    match statat(bin_dir, name.as_bytes(), AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => Ok(PreviousBinaryRecord {
            name: name.to_owned(),
            present: false,
            sha256: None,
            size: None,
            mode: None,
            uid: None,
            gid: None,
            backup_leaf: None,
        }),
        Err(_) => Err(DeployError::refused(format!(
            "old_binary_stat_failed:{name}"
        ))),
        Ok(st) => read_present_previous_binary(bin_dir, name, st, ctx),
    }
}

pub(super) fn observe_previous_binaries(env: &DeployEnv) -> DRes<Vec<PreviousBinaryRecord>> {
    let (bin_dir, ctx) = open_bin_dir(env, ErrorStatus::Refused)?;
    let mut out = Vec::with_capacity(BINARY_MEMBERS.len());
    for name in BINARY_MEMBERS {
        out.push(observe_one_previous_binary(&bin_dir, name, ctx)?);
    }
    Ok(out)
}

fn validate_existing_active_manifest(raw: &[u8], now_ms: i64) -> DRes<()> {
    let text =
        std::str::from_utf8(raw).map_err(|_| DeployError::refused("active_manifest_non_utf8"))?;
    let val: serde_json::Value = serde_json::from_str(text)
        .map_err(|_| DeployError::refused("active_manifest_malformed_json"))?;
    let obj = val
        .as_object()
        .ok_or_else(|| DeployError::refused("active_manifest_not_object"))?;
    let rp = obj.get("run_profile").and_then(|v| v.as_str());
    let until = obj.get("valid_until_ms").and_then(|v| v.as_i64());
    if rp != Some(LEGACY_DNS_RUN_PROFILE) {
        return Err(DeployError::refused("active_manifest_not_legacy_dns"));
    }
    let Some(until_ms) = until else {
        return Err(DeployError::refused("active_manifest_missing_expiry"));
    };
    if now_ms < until_ms {
        return Err(DeployError::refused("active_manifest_still_unexpired"));
    }
    Ok(())
}

fn load_present_active_manifest(
    dir: &OwnedFd,
    leaf: &str,
    env: &DeployEnv,
    now_ms: i64,
) -> DRes<ActiveManifestObs> {
    let ctx = CustodyCtx::new(&env.expected_uids, ErrorStatus::Refused);
    let raw = read_protected_file_bytes(dir, leaf, ctx, Some(&MANIFEST_MODES), MAX_MANIFEST_BYTES)?;
    validate_existing_active_manifest(&raw, now_ms)?;
    Ok(ActiveManifestObs {
        record: ActiveManifestRecord {
            present: true,
            sha256: Some(sha256_hex(&raw)),
            size: Some(raw.len() as u64),
            backup_leaf: Some("deployment.json.bak".to_owned()),
        },
        raw_bytes: Some(raw),
    })
}

pub(super) fn observe_active_manifest(env: &DeployEnv, now_ms: i64) -> DRes<ActiveManifestObs> {
    let (parent, leaf) = split_parent_leaf(&env.active_manifest_path, "active_manifest")?;
    let dir = open_dir_nofollow(parent, &env.expected_uids, &env.stop_at)?;
    match statat(&dir, leaf.as_bytes(), AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => Ok(ActiveManifestObs {
            record: ActiveManifestRecord {
                present: false,
                sha256: None,
                size: None,
                backup_leaf: None,
            },
            raw_bytes: None,
        }),
        Err(_) => Err(DeployError::refused("active_manifest_stat_failed")),
        Ok(_) => load_present_active_manifest(&dir, leaf, env, now_ms),
    }
}

fn check_absent_manifest_expected(present: bool, err_status: DeployStatus) -> DRes<()> {
    if present {
        return Err(DeployError::at(err_status, "active_manifest_vanished"));
    }
    Ok(())
}

fn check_present_active_manifest(
    dir: &OwnedFd,
    leaf: &str,
    expected: &ActiveManifestRecord,
    env: &DeployEnv,
    err_status: DeployStatus,
) -> DRes<()> {
    if !expected.present {
        return Err(DeployError::at(err_status, "active_manifest_appeared"));
    }
    let e_stat = match err_status {
        DeployStatus::Incomplete => ErrorStatus::Incomplete,
        _ => ErrorStatus::Refused,
    };
    let ctx = CustodyCtx::new(&env.expected_uids, e_stat);
    let raw = read_protected_file_bytes(dir, leaf, ctx, Some(&MANIFEST_MODES), MAX_MANIFEST_BYTES)
        .map_err(|e| DeployError::at(err_status, e.reason))?;
    if (expected.sha256.as_deref(), expected.size)
        != (Some(sha256_hex(&raw).as_str()), Some(raw.len() as u64))
    {
        return Err(DeployError::at(err_status, "active_manifest_modified"));
    }
    Ok(())
}

pub(super) fn verify_active_manifest_unchanged(
    env: &DeployEnv,
    expected: &ActiveManifestRecord,
    err_status: DeployStatus,
) -> DRes<()> {
    let (parent, leaf) = split_parent_leaf(&env.active_manifest_path, "active_manifest")
        .map_err(|e| DeployError::at(err_status, e.reason))?;
    let dir = open_dir_nofollow(parent, &env.expected_uids, &env.stop_at)
        .map_err(|e| DeployError::at(err_status, e.reason))?;
    match statat(&dir, leaf.as_bytes(), AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => check_absent_manifest_expected(expected.present, err_status),
        Err(_) => Err(DeployError::at(err_status, "active_manifest_stat_failed")),
        Ok(_) => check_present_active_manifest(&dir, leaf, expected, env, err_status),
    }
}
