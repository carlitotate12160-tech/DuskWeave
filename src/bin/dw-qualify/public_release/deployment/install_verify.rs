//! Verified streaming file copy and installed-binary integrity checks.

use super::super::custody::{
    CustodyCtx, ProtectedFile, confirm_unchanged, open_protected_file_in, stream_hash_file,
};
use super::super::descriptor::{
    BINARY_MEMBERS, ErrorStatus, MAX_MEMBER_BYTES, PublicReleaseDescriptor, format_hex,
};
use super::super::verify_elf64_aarch64;
use super::input::{DRes, DeployEnv, DeployError, DeployStatus};
use super::install_observe::open_bin_dir;
use rustix::fd::{AsFd, OwnedFd};
use rustix::fs::{Dir, Mode, OFlags, ResolveFlags, fchmod, fchown, fsync, openat2};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Write};

const NO_SYM: ResolveFlags = ResolveFlags::BENEATH.union(ResolveFlags::NO_SYMLINKS);
const INSTALLED_MODES: [u32; 1] = [0o555];

pub(super) struct CopySpec<'a> {
    pub src_leaf: &'a str,
    pub dst_leaf: &'a str,
    pub expected_sha: &'a str,
    pub expected_len: u64,
    pub mode: u32,
    pub verify_elf: bool,
    pub err_status: ErrorStatus,
}

fn verify_copy_source(
    src_dir: &OwnedFd,
    spec: &CopySpec<'_>,
    ctx: CustodyCtx,
) -> DRes<ProtectedFile> {
    let mut pf = open_protected_file_in(src_dir, spec.src_leaf, ctx, None, MAX_MEMBER_BYTES)?;
    if pf.len != spec.expected_len {
        let st = match spec.err_status {
            ErrorStatus::Refused => DeployStatus::Refused,
            ErrorStatus::Incomplete => DeployStatus::Incomplete,
        };
        return Err(DeployError::at(
            st,
            format!("copy_source_len_mismatch:{}", spec.src_leaf),
        ));
    }
    if spec.verify_elf {
        verify_elf64_aarch64(&mut pf.file, spec.src_leaf, spec.err_status)?;
    }
    Ok(pf)
}

fn open_stage_dest(dst_dir: &OwnedFd, dst_leaf: &str) -> DRes<File> {
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
    let out_fd = openat2(
        dst_dir,
        dst_leaf.as_bytes(),
        flags,
        Mode::from_bits_truncate(0o400),
        NO_SYM,
    )
    .map_err(|_| DeployError::incomplete(format!("stage_create_failed:{dst_leaf}")))?;
    Ok(File::from(out_fd))
}

fn copy_verified_chunks(
    pf: &mut ProtectedFile,
    out: &mut File,
    src_leaf: &str,
    dst_leaf: &str,
    expected_len: u64,
) -> DRes<(u64, String)> {
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65_536];
    let mut total = 0u64;
    loop {
        let n = pf
            .file
            .read(&mut buf)
            .map_err(|_| DeployError::incomplete(format!("copy_read_failed:{src_leaf}")))?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > expected_len {
            return Err(DeployError::incomplete(format!("copy_grew:{src_leaf}")));
        }
        hasher.update(&buf[..n]);
        out.write_all(&buf[..n])
            .map_err(|_| DeployError::incomplete(format!("copy_write_failed:{dst_leaf}")))?;
    }
    Ok((total, format_hex(&hasher.finalize())))
}

fn finalize_copied_fd(out: &File, dst_leaf: &str, mode: u32) -> DRes<()> {
    let uid = rustix::process::geteuid();
    let gid = rustix::process::getegid();
    fchown(out.as_fd(), Some(uid), Some(gid))
        .map_err(|_| DeployError::incomplete(format!("stage_chown_failed:{dst_leaf}")))?;
    fchmod(out.as_fd(), Mode::from_bits_truncate(mode))
        .map_err(|_| DeployError::incomplete(format!("stage_chmod_failed:{dst_leaf}")))?;
    fsync(out.as_fd())
        .map_err(|_| DeployError::incomplete(format!("stage_fsync_failed:{dst_leaf}")))
}

pub(super) fn stream_copy_verified(
    src_dir: &OwnedFd,
    dst_dir: &OwnedFd,
    spec: CopySpec<'_>,
    uids: &[u32],
) -> DRes<()> {
    let ctx = CustodyCtx::new(uids, spec.err_status);
    let mut pf = verify_copy_source(src_dir, &spec, ctx)?;
    let mut out = open_stage_dest(dst_dir, spec.dst_leaf)?;
    let (total, digest) = copy_verified_chunks(
        &mut pf,
        &mut out,
        spec.src_leaf,
        spec.dst_leaf,
        spec.expected_len,
    )?;
    confirm_unchanged(&pf, spec.src_leaf, ctx)?;
    if (total, digest.as_str()) != (spec.expected_len, spec.expected_sha) {
        return Err(DeployError::incomplete(format!(
            "copy_digest_mismatch:{}",
            spec.src_leaf
        )));
    }
    finalize_copied_fd(&out, spec.dst_leaf, spec.mode)
}

pub(super) fn ensure_no_stale_stage(bin_dir: &OwnedFd, err_status: DeployStatus) -> DRes<()> {
    let mut dir = Dir::read_from(bin_dir)
        .map_err(|_| DeployError::at(err_status, "install_dir_read_failed"))?;
    for entry_res in &mut dir {
        let ent = entry_res.map_err(|_| DeployError::at(err_status, "install_dir_read_failed"))?;
        let name = ent.file_name().to_bytes();
        if name == b"." || name == b".." {
            continue;
        }
        if name.starts_with(b".dw_stage_") {
            return Err(DeployError::at(err_status, "stale_stage_file_present"));
        }
    }
    Ok(())
}

fn verify_one_installed_binary(
    bin_dir: &OwnedFd,
    desc: &PublicReleaseDescriptor,
    name: &str,
    ctx: CustodyCtx,
    err_status: DeployStatus,
) -> DRes<String> {
    let m = desc
        .members
        .iter()
        .find(|m| m.path == name)
        .ok_or_else(|| DeployError::at(err_status, format!("descriptor_missing_binary:{name}")))?;
    let mut pf = open_protected_file_in(bin_dir, name, ctx, Some(&INSTALLED_MODES), m.size)
        .map_err(|e| DeployError::at(err_status, e.reason))?;
    if pf.len != m.size {
        return Err(DeployError::at(
            err_status,
            format!("installed_size_mismatch:{name}"),
        ));
    }
    let sha = stream_hash_file(&mut pf, name, ctx, true)
        .map_err(|e| DeployError::at(err_status, e.reason))?;
    if sha != m.sha256 {
        return Err(DeployError::at(
            err_status,
            format!("installed_digest_mismatch:{name}"),
        ));
    }
    Ok(sha)
}

pub(super) fn verify_installed_binaries(
    env: &DeployEnv,
    desc: &PublicReleaseDescriptor,
    err_status: DeployStatus,
) -> DRes<BTreeMap<String, String>> {
    let e_stat = match err_status {
        DeployStatus::Incomplete => ErrorStatus::Incomplete,
        _ => ErrorStatus::Refused,
    };
    let (bin_dir, ctx) = open_bin_dir(env, e_stat)?;
    ensure_no_stale_stage(&bin_dir, err_status)?;
    let mut out = BTreeMap::new();
    for name in BINARY_MEMBERS {
        let sha = verify_one_installed_binary(&bin_dir, desc, name, ctx, err_status)?;
        out.insert((*name).to_owned(), sha);
    }
    Ok(out)
}
