//! Safe no-symlink descriptor-relative filesystem custody and exclusive durable writes.

use super::descriptor::{ErrorStatus, ReleaseError, Res, format_hex, sha256_hex};
use rustix::fd::{AsFd, OwnedFd};
use rustix::fs::{
    AtFlags, CWD, Dir, DirEntry, FileType, Mode, OFlags, ResolveFlags, Stat, fchmod, fstat, fsync,
    mkdirat, openat2, statat,
};
use rustix::io::Errno;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::path::{Component, Path};

const CHUNK_BYTES: usize = 65_536;
const NO_SYM: ResolveFlags = ResolveFlags::BENEATH.union(ResolveFlags::NO_SYMLINKS);

#[derive(Clone, Copy)]
pub(super) struct CustodyCtx<'a> {
    pub uids: &'a [u32],
    pub status: ErrorStatus,
}

impl<'a> CustodyCtx<'a> {
    pub(super) fn new(uids: &'a [u32], status: ErrorStatus) -> Self {
        Self { uids, status }
    }
    fn inc(uids: &'a [u32]) -> Self {
        Self::new(uids, ErrorStatus::Incomplete)
    }
    fn err(self, r: &str) -> ReleaseError {
        ReleaseError::at(self.status, r)
    }
    fn tag(self, p: &str, n: &str) -> ReleaseError {
        ReleaseError::at(self.status, format!("{p}:{n}"))
    }
}

fn inc_err(r: &str) -> ReleaseError {
    ReleaseError::incomplete(r)
}

fn ref_err(r: &str) -> ReleaseError {
    ReleaseError::refused(r)
}

#[derive(Clone, Copy)]
pub(super) struct WriteTarget<'a> {
    pub dir: &'a OwnedFd,
    pub leaf: &'a str,
    pub mode: u32,
    pub uids: &'a [u32],
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FaultStage {
    ShortWrite,
    Fsync,
    DirFsync,
}

fn fault_hit(stage: FaultStage, leaf: &str) -> bool {
    #[cfg(test)]
    {
        if super::tests::fault_hit(stage, leaf) {
            return true;
        }
    }
    let _ = (stage, leaf);
    false
}

fn is_clean_abs(path: &Path) -> bool {
    path.is_absolute()
        && path
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
}

pub(super) fn validate_dir_stat(st: &Stat, ctx: CustodyCtx<'_>) -> Res<()> {
    if FileType::from_raw_mode(st.st_mode) != FileType::Directory {
        return Err(ctx.err("unsafe_ancestor_type"));
    }
    if !ctx.uids.contains(&st.st_uid) || (st.st_mode & 0o022) != 0 {
        return Err(ctx.err("unprotected_directory"));
    }
    Ok(())
}

pub(super) fn validate_file_stat(
    st: &Stat,
    n: &str,
    ctx: CustodyCtx<'_>,
    modes: Option<&[u32]>,
    max: u64,
) -> Res<u64> {
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile || st.st_nlink != 1 {
        return Err(ctx.tag("unsafe_regular_file", n));
    }
    if !ctx.uids.contains(&st.st_uid) || (st.st_mode & 0o022) != 0 {
        return Err(ctx.tag("unprotected_file_owner_or_mode", n));
    }
    if modes.is_some_and(|allowed| !allowed.contains(&(st.st_mode & 0o7777))) {
        return Err(ctx.tag("unexpected_file_mode", n));
    }
    u64::try_from(st.st_size)
        .ok()
        .filter(|&s| s <= max)
        .ok_or_else(|| ctx.tag("file_exceeds_limit", n))
}

fn open_dir_fd<Fd: AsFd, P: rustix::path::Arg>(
    dir: Fd,
    p: P,
    res: ResolveFlags,
    ctx: CustodyCtx<'_>,
) -> Res<OwnedFd> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let fd = openat2(dir, p, flags, Mode::empty(), res)
        .map_err(|_| ctx.err("protected_dir_open_failed"))?;
    let st = fstat(&fd).map_err(|_| ctx.err("protected_dir_stat_failed"))?;
    validate_dir_stat(&st, ctx)?;
    Ok(fd)
}

fn walk_dir_rel(mut cur: OwnedFd, rel: &Path, ctx: CustodyCtx<'_>) -> Res<OwnedFd> {
    for comp in rel.components() {
        let Component::Normal(seg) = comp else {
            return Err(ctx.err("unnormalized_or_relative_custody_path"));
        };
        cur = open_dir_fd(&cur, seg.as_encoded_bytes(), NO_SYM, ctx)?;
    }
    Ok(cur)
}

pub(super) fn open_dir_nofollow(p: &Path, uids: &[u32], stop: &Path) -> Res<OwnedFd> {
    if !is_clean_abs(p) || !is_clean_abs(stop) {
        return Err(ref_err("unnormalized_or_relative_custody_path"));
    }
    let rel = p
        .strip_prefix(stop)
        .map_err(|_| ref_err("custody_path_outside_root"))?;
    let ctx = CustodyCtx::new(uids, ErrorStatus::Refused);
    let root = open_dir_fd(CWD, stop, ResolveFlags::NO_SYMLINKS, ctx)?;
    walk_dir_rel(root, rel, ctx)
}

pub(super) fn open_sub_dir_in(p: &OwnedFd, name: &[u8], uids: &[u32]) -> Res<OwnedFd> {
    open_dir_fd(p, name, NO_SYM, CustodyCtx::new(uids, ErrorStatus::Refused))
}

fn open_beneath(
    dir: &OwnedFd,
    name: &[u8],
    flags: OFlags,
    mode: u32,
) -> rustix::io::Result<OwnedFd> {
    openat2(dir, name, flags, Mode::from_bits_truncate(mode), NO_SYM)
}

pub(super) fn open_protected_file_in(
    base: &OwnedFd,
    rel: &str,
    ctx: CustodyCtx<'_>,
    modes: Option<&[u32]>,
    max: u64,
) -> Res<(File, u64)> {
    let (parent_rel, leaf) = rel.rsplit_once('/').unwrap_or(("", rel));
    let mut dir: Option<OwnedFd> = None;
    if !parent_rel.is_empty() {
        for seg in parent_rel.split('/') {
            let parent = dir.as_ref().unwrap_or(base);
            dir = Some(open_sub_dir_in(parent, seg.as_bytes(), ctx.uids)?);
        }
    }
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let fd = open_beneath(dir.as_ref().unwrap_or(base), leaf.as_bytes(), flags, 0)
        .map_err(|_| ctx.tag("protected_open_failed", leaf))?;
    let st = fstat(&fd).map_err(|_| ctx.tag("protected_stat_failed", leaf))?;
    Ok((
        File::from(fd),
        validate_file_stat(&st, leaf, ctx, modes, max)?,
    ))
}

fn confirm_unchanged(f: &File, exp_len: u64, name: &str, ctx: CustodyCtx<'_>) -> Res<()> {
    let st = fstat(f.as_fd()).map_err(|_| ctx.tag("protected_stat_failed", name))?;
    let len = u64::try_from(st.st_size).unwrap_or(u64::MAX);
    let ok_type = FileType::from_raw_mode(st.st_mode) == FileType::RegularFile;
    if !ok_type || st.st_nlink != 1 || len != exp_len {
        return Err(ctx.tag("file_changed_during_read", name));
    }
    Ok(())
}

fn read_chunk_retry(f: &mut File, buf: &mut [u8], name: &str, ctx: CustodyCtx<'_>) -> Res<usize> {
    loop {
        match f.read(buf) {
            Ok(n) => return Ok(n),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return Err(ctx.tag("protected_read_failed", name)),
        }
    }
}

fn read_chunks(
    f: &mut File,
    exp_len: u64,
    name: &str,
    ctx: CustodyCtx<'_>,
    mut on_chunk: impl FnMut(&[u8]) -> Res<()>,
) -> Res<()> {
    let mut buf = [0u8; CHUNK_BYTES];
    let mut total: u64 = 0;
    loop {
        let n = read_chunk_retry(f, &mut buf, name, ctx)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > exp_len {
            return Err(ctx.tag("file_grew_or_exceeds_limit", name));
        }
        on_chunk(&buf[..n])?;
    }
    if total != exp_len {
        return Err(ctx.tag("protected_short_read", name));
    }
    confirm_unchanged(f, exp_len, name, ctx)
}

pub(super) fn stream_hash_file(
    f: &mut File,
    len: u64,
    name: &str,
    ctx: CustodyCtx<'_>,
) -> Res<String> {
    let mut h = Sha256::new();
    read_chunks(f, len, name, ctx, |c| {
        h.update(c);
        Ok(())
    })?;
    Ok(format_hex(h.finalize().as_slice()))
}

pub(super) fn read_protected_file_bytes(
    base: &OwnedFd,
    rel: &str,
    ctx: CustodyCtx<'_>,
    modes: Option<&[u32]>,
    max: usize,
) -> Res<Vec<u8>> {
    let (mut file, len) = open_protected_file_in(base, rel, ctx, modes, max as u64)?;
    let mut out = Vec::with_capacity(len as usize);
    read_chunks(&mut file, len, rel, ctx, |chunk| {
        out.extend_from_slice(chunk);
        Ok(())
    })?;
    Ok(out)
}

fn excl_tag(err: Errno, collision: &'static str, failed: &'static str) -> &'static str {
    if err == Errno::EXIST {
        collision
    } else {
        failed
    }
}

pub(super) fn create_exclusive_dir_in(
    parent: &OwnedFd,
    name: &str,
    mode: u32,
    ctx: CustodyCtx<'_>,
) -> Res<OwnedFd> {
    let m = Mode::from_bits_truncate(mode);
    mkdirat(parent, name, m).map_err(|e| {
        ctx.tag(
            excl_tag(e, "directory_collision", "directory_create_failed"),
            name,
        )
    })?;
    let inc = CustodyCtx::inc(ctx.uids);
    let fd = open_dir_fd(parent, name.as_bytes(), NO_SYM, inc)?;
    fchmod(&fd, m).map_err(|_| inc.tag("directory_chmod_failed", name))?;
    let st = fstat(&fd).map_err(|_| inc.tag("directory_stat_failed", name))?;
    if (st.st_mode & 0o7777) != mode {
        return Err(inc.tag("directory_mode_mismatch", name));
    }
    fsync(parent).map_err(|_| inc_err("custody_dir_fsync_failed"))?;
    Ok(fd)
}

fn write_chunk_checked(dest: &mut File, slice: &[u8], leaf: &str) -> Res<()> {
    if fault_hit(FaultStage::ShortWrite, leaf) {
        let _ = dest.write(&slice[..slice.len() / 2]);
        return Err(inc_err("custody_short_write_zero_progress"));
    }
    dest.write_all(slice).map_err(|e| {
        if e.kind() == ErrorKind::WriteZero {
            inc_err("custody_short_write_zero_progress")
        } else {
            inc_err("custody_write_failed")
        }
    })
}

fn open_exclusive_dest(dir_fd: &OwnedFd, leaf: &str) -> Res<File> {
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
    let fd = open_beneath(dir_fd, leaf.as_bytes(), flags, 0o400).map_err(|e| {
        let tag = excl_tag(e, "destination_collision", "exclusive_create_failed");
        inc_err(&format!("{tag}:{leaf}"))
    })?;
    Ok(File::from(fd))
}

fn sync_fd<Fd: AsFd>(fd: Fd, st: FaultStage, leaf: &str) -> Res<()> {
    let reason = if st == FaultStage::Fsync {
        "custody_fsync_failed"
    } else {
        "custody_dir_fsync_failed"
    };
    if fault_hit(st, leaf) {
        return Err(inc_err(reason));
    }
    fsync(fd).map_err(|_| inc_err(reason))
}

fn verify_readback_digest(tgt: WriteTarget<'_>, len: u64, sha: &str, c: CustodyCtx<'_>) -> Res<()> {
    let (mut f, rb_len) = open_protected_file_in(tgt.dir, tgt.leaf, c, Some(&[tgt.mode]), len)?;
    let rb_sha = stream_hash_file(&mut f, len, tgt.leaf, c)?;
    if rb_len != len || rb_sha != sha {
        return Err(c.tag("written_digest_mismatch", tgt.leaf));
    }
    Ok(())
}

fn finalize_dest(tgt: WriteTarget<'_>, dest: File, len: u64, sha: String) -> Res<String> {
    let inc = CustodyCtx::inc(tgt.uids);
    fchmod(dest.as_fd(), Mode::from_bits_truncate(tgt.mode))
        .map_err(|_| inc.tag("custody_chmod_failed", tgt.leaf))?;
    sync_fd(&dest, FaultStage::Fsync, tgt.leaf)?;
    drop(dest);
    verify_readback_digest(tgt, len, &sha, inc)?;
    sync_fd(tgt.dir, FaultStage::DirFsync, tgt.leaf)?;
    Ok(sha)
}

pub(super) fn write_exclusive_stream_in(
    tgt: WriteTarget<'_>,
    src: &mut File,
    len: u64,
) -> Res<String> {
    let mut dest = open_exclusive_dest(tgt.dir, tgt.leaf)?;
    let mut h = Sha256::new();
    let inc = CustodyCtx::inc(tgt.uids);
    read_chunks(src, len, tgt.leaf, inc, |c| {
        write_chunk_checked(&mut dest, c, tgt.leaf)?;
        h.update(c);
        Ok(())
    })?;
    finalize_dest(tgt, dest, len, format_hex(h.finalize().as_slice()))
}

pub(super) fn write_exclusive_bytes_in(tgt: WriteTarget<'_>, data: &[u8]) -> Res<String> {
    let mut dest = open_exclusive_dest(tgt.dir, tgt.leaf)?;
    write_chunk_checked(&mut dest, data, tgt.leaf)?;
    finalize_dest(tgt, dest, data.len() as u64, sha256_hex(data))
}

fn read_one_dir_entry(
    dir: &OwnedFd,
    res: rustix::io::Result<DirEntry>,
) -> Res<Option<(String, Stat)>> {
    let ent = res.map_err(|_| ref_err("package_dir_read_failed"))?;
    let name = ent
        .file_name()
        .to_str()
        .map_err(|_| ref_err("package_entry_non_utf8"))?;
    if name == "." || name == ".." {
        return Ok(None);
    }
    if name.starts_with('.') {
        return Err(ref_err(&format!("hidden_package_entry:{name}")));
    }
    let st = statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)
        .map_err(|_| ref_err(&format!("unsafe_package_entry:{name}")))?;
    Ok(Some((name.to_owned(), st)))
}

pub(super) fn list_dir_entries(dir_fd: &OwnedFd) -> Res<Vec<(String, Stat)>> {
    let mut dir = Dir::read_from(dir_fd).map_err(|_| ref_err("package_dir_read_failed"))?;
    let mut out = Vec::new();
    for entry_res in &mut dir {
        if let Some(item) = read_one_dir_entry(dir_fd, entry_res)? {
            out.push(item);
        }
    }
    Ok(out)
}
