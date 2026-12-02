//! Protected FD snapshot capture, bounded chunked reads, and completion custody checks.

use super::super::check_elf_header;
use super::super::descriptor::{ReleaseError, Res, format_hex};
use super::{CustodyCtx, open_beneath, open_sub_dir_in, validate_file_stat};
use rustix::fd::{AsFd, OwnedFd};
use rustix::fs::{OFlags, Stat, fstat};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{ErrorKind, Read};

const CHUNK_BYTES: usize = 65_536;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) struct FileSnapshot {
    pub dev: u64,
    pub ino: u64,
    pub uid: u32,
    pub mode: u32,
    pub nlink: u64,
    pub size: i64,
    pub mtime_sec: i64,
    pub mtime_nsec: i64,
    pub ctime_sec: i64,
    pub ctime_nsec: i64,
}

impl FileSnapshot {
    #[allow(clippy::unnecessary_cast)]
    pub(super) fn from_stat(st: &Stat) -> Self {
        Self {
            dev: st.st_dev as u64,
            ino: st.st_ino as u64,
            uid: st.st_uid,
            mode: st.st_mode,
            nlink: st.st_nlink as u64,
            size: st.st_size as i64,
            mtime_sec: st.st_mtime as i64,
            mtime_nsec: st.st_mtime_nsec as i64,
            ctime_sec: st.st_ctime as i64,
            ctime_nsec: st.st_ctime_nsec as i64,
        }
    }
}

pub(in super::super) struct ProtectedFile {
    pub file: File,
    pub snap: FileSnapshot,
    pub len: u64,
    pub allowed_modes: Option<&'static [u32]>,
    pub max_bytes: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum ReadSeamStage {
    OutputDirsCreated,
    ElfChecked,
    FirstChunkRead,
}

pub(in super::super) fn read_seam_hit(stage: ReadSeamStage, leaf: &str) {
    #[cfg(test)]
    {
        super::super::tests::read_seam_hit(stage, leaf);
    }
    #[cfg(not(test))]
    let _ = (stage, leaf);
}

pub(in super::super) fn open_protected_file_in(
    base: &OwnedFd,
    rel: &str,
    ctx: CustodyCtx<'_>,
    modes: Option<&'static [u32]>,
    max: u64,
) -> Res<ProtectedFile> {
    let (parent_rel, leaf) = rel.rsplit_once('/').unwrap_or(("", rel));
    let mut dir: Option<OwnedFd> = None;
    if !parent_rel.is_empty() {
        for seg in parent_rel.split('/') {
            let parent = dir.as_ref().unwrap_or(base);
            dir = Some(open_sub_dir_in(parent, seg.as_bytes(), ctx)?);
        }
    }
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let fd = open_beneath(dir.as_ref().unwrap_or(base), leaf.as_bytes(), flags, 0)
        .map_err(|_| ctx.tag("protected_open_failed", leaf))?;
    let st = fstat(&fd).map_err(|_| ctx.tag("protected_stat_failed", leaf))?;
    let len = validate_file_stat(&st, leaf, ctx, modes, max)?;
    Ok(ProtectedFile {
        file: File::from(fd),
        snap: FileSnapshot::from_stat(&st),
        len,
        allowed_modes: modes,
        max_bytes: max,
    })
}

pub(in super::super) fn require_snapshot_match(
    pf: &ProtectedFile,
    expected: FileSnapshot,
    name: &str,
    ctx: CustodyCtx<'_>,
) -> Res<()> {
    if pf.snap != expected {
        return Err(ctx.tag("file_changed_during_read", name));
    }
    Ok(())
}

pub(in super::super) fn confirm_unchanged(
    pf: &ProtectedFile,
    name: &str,
    ctx: CustodyCtx<'_>,
) -> Res<()> {
    let st = fstat(pf.file.as_fd()).map_err(|_| ctx.tag("protected_stat_failed", name))?;
    validate_file_stat(&st, name, ctx, pf.allowed_modes, pf.max_bytes)?;
    if FileSnapshot::from_stat(&st) != pf.snap {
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

struct ChunkGuard {
    expect_elf: bool,
    buf: [u8; 64],
    filled: usize,
    checked: bool,
    seam_fired: bool,
    total: u64,
}

impl ChunkGuard {
    fn new(expect_elf: bool) -> Self {
        Self {
            expect_elf,
            buf: [0u8; 64],
            filled: 0,
            checked: false,
            seam_fired: false,
            total: 0,
        }
    }

    fn on_bytes(&mut self, chunk: &[u8], max_len: u64, name: &str, ctx: CustodyCtx<'_>) -> Res<()> {
        self.total = self.total.saturating_add(chunk.len() as u64);
        if self.total > max_len {
            return Err(ctx.tag("file_grew_or_exceeds_limit", name));
        }
        if self.expect_elf && !self.checked {
            let take = (64 - self.filled).min(chunk.len());
            self.buf[self.filled..self.filled + take].copy_from_slice(&chunk[..take]);
            self.filled += take;
            if self.filled == 64 {
                self.checked = true;
                check_elf_header(&self.buf, name, ctx.status)?;
            }
        }
        Ok(())
    }

    fn after_chunk(&mut self, name: &str) {
        if !self.seam_fired {
            self.seam_fired = true;
            read_seam_hit(ReadSeamStage::FirstChunkRead, name);
        }
    }

    fn finish(&self, pf: &ProtectedFile, name: &str, ctx: CustodyCtx<'_>) -> Res<()> {
        if self.expect_elf && !self.checked {
            return Err(ReleaseError::at(
                ctx.status,
                format!("elf_header_read_or_truncated:{name}"),
            ));
        }
        if self.total != pf.len {
            return Err(ctx.tag("protected_short_read", name));
        }
        confirm_unchanged(pf, name, ctx)
    }
}

pub(super) fn read_chunks(
    pf: &mut ProtectedFile,
    name: &str,
    ctx: CustodyCtx<'_>,
    expect_elf: bool,
    mut on_chunk: impl FnMut(&[u8]) -> Res<()>,
) -> Res<()> {
    let mut buf = [0u8; CHUNK_BYTES];
    let mut guard = ChunkGuard::new(expect_elf);
    loop {
        let n = read_chunk_retry(&mut pf.file, &mut buf, name, ctx)?;
        if n == 0 {
            break;
        }
        guard.on_bytes(&buf[..n], pf.len, name, ctx)?;
        on_chunk(&buf[..n])?;
        guard.after_chunk(name);
    }
    guard.finish(pf, name, ctx)
}

pub(in super::super) fn stream_hash_file(
    pf: &mut ProtectedFile,
    name: &str,
    ctx: CustodyCtx<'_>,
    expect_elf: bool,
) -> Res<String> {
    let mut h = Sha256::new();
    read_chunks(pf, name, ctx, expect_elf, |c| {
        h.update(c);
        Ok(())
    })?;
    Ok(format_hex(h.finalize().as_slice()))
}

pub(in super::super) fn read_protected_file_bytes(
    base: &OwnedFd,
    rel: &str,
    ctx: CustodyCtx<'_>,
    modes: Option<&'static [u32]>,
    max: usize,
) -> Res<Vec<u8>> {
    let mut pf = open_protected_file_in(base, rel, ctx, modes, max as u64)?;
    let mut out = Vec::with_capacity(pf.len as usize);
    read_chunks(&mut pf, rel, ctx, false, |chunk| {
        out.extend_from_slice(chunk);
        Ok(())
    })?;
    Ok(out)
}
