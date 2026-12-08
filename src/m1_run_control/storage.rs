//! Bounded local-control file storage and permanent campaign lock handling.
use super::super::control_domain::Res;
use super::UNAVAILABLE;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Read, Write};
use std::path::{Component, Path};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(super) const MAX_RECORD_BYTES: usize = 512;
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[allow(dead_code)]
pub(crate) struct CampaignLock {
    _file: File,
}

pub(super) fn safe_root(root: &Path) -> Res<()> {
    if !local_absolute(root) || root.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(UNAVAILABLE);
    }
    for ancestor in root.ancestors() {
        let meta = fs::symlink_metadata(ancestor).map_err(|_| UNAVAILABLE)?;
        if !meta.is_dir() || redirected(&meta) {
            return Err(UNAVAILABLE);
        }
    }
    Ok(())
}

#[cfg(windows)]
fn local_absolute(root: &Path) -> bool {
    use std::path::Prefix;
    root.is_absolute()
        && matches!(root.components().next(), Some(Component::Prefix(p))
        if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
}

#[cfg(not(windows))]
fn local_absolute(root: &Path) -> bool {
    root.is_absolute()
}

#[cfg(windows)]
pub(super) fn redirected(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
pub(super) fn redirected(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

#[cfg(unix)]
fn root_owner_uid(root: &Path) -> Res<u32> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let meta = fs::symlink_metadata(root).map_err(|_| UNAVAILABLE)?;
    if !meta.is_dir() || redirected(&meta) || meta.permissions().mode() & 0o077 != 0 {
        return Err(UNAVAILABLE);
    }
    Ok(meta.uid())
}

#[cfg(not(unix))]
fn root_owner_uid(_root: &Path) -> Res<u32> {
    Ok(0)
}

#[cfg(unix)]
fn check_private_meta(meta: &fs::Metadata, owner_uid: u32, expect_dir: bool) -> Res<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let type_ok = if expect_dir {
        meta.is_dir()
    } else {
        meta.is_file() && meta.nlink() == 1
    };
    let ok = [
        type_ok,
        !redirected(meta),
        meta.uid() == owner_uid,
        meta.permissions().mode() & 0o077 == 0,
    ];
    ok.into_iter().all(|v| v).then_some(()).ok_or(UNAVAILABLE)
}

#[cfg(not(unix))]
fn check_private_meta(meta: &fs::Metadata, _owner_uid: u32, expect_dir: bool) -> Res<()> {
    let type_ok = if expect_dir {
        meta.is_dir()
    } else {
        meta.is_file()
    };
    (type_ok && !redirected(meta))
        .then_some(())
        .ok_or(UNAVAILABLE)
}

#[cfg(unix)]
fn same_file_identity(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}

#[cfg(not(unix))]
fn same_file_identity(_a: &fs::Metadata, _b: &fs::Metadata) -> bool {
    true
}

pub(super) fn dir_exists(dir: &Path) -> Res<bool> {
    match fs::symlink_metadata(dir) {
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Ok(_) => Ok(true),
        Err(_) => Err(UNAVAILABLE),
    }
}

pub(super) fn verify_private_dir(root: &Path, dir: &Path) -> Res<()> {
    safe_root(root)?;
    let owner_uid = root_owner_uid(root)?;
    let meta = fs::symlink_metadata(dir).map_err(|_| UNAVAILABLE)?;
    check_private_meta(&meta, owner_uid, true)
}

pub(super) fn create_private_dir(root: &Path, dir: &Path) -> Res<()> {
    safe_root(root)?;
    let owner_uid = root_owner_uid(root)?;
    #[allow(unused_mut)]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir).map_err(|_| UNAVAILABLE)?;
    let meta = fs::symlink_metadata(dir).map_err(|_| UNAVAILABLE)?;
    check_private_meta(&meta, owner_uid, true)
}

#[allow(dead_code)]
fn ensure_lock_file(lock_path: &Path, owner_uid: u32) -> Res<()> {
    match fs::symlink_metadata(lock_path) {
        Ok(meta) => check_private_meta(&meta, owner_uid, false),
        Err(err) if err.kind() == ErrorKind::NotFound => {
            let mut opts = OpenOptions::new();
            opts.read(true).write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(lock_path) {
                Ok(_) => Ok(()),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                    let meta = fs::symlink_metadata(lock_path).map_err(|_| UNAVAILABLE)?;
                    check_private_meta(&meta, owner_uid, false)
                }
                Err(_) => Err(UNAVAILABLE),
            }
        }
        Err(_) => Err(UNAVAILABLE),
    }
}

#[allow(dead_code)]
pub(crate) fn lock_campaign(root: &Path, lock_path: &Path, deadline: Instant) -> Res<CampaignLock> {
    if Instant::now() >= deadline {
        return Err(UNAVAILABLE);
    }
    safe_root(root)?;
    let owner_uid = root_owner_uid(root)?;
    ensure_lock_file(lock_path, owner_uid)?;
    let path_meta = fs::symlink_metadata(lock_path).map_err(|_| UNAVAILABLE)?;
    check_private_meta(&path_meta, owner_uid, false)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(lock_path)
        .map_err(|_| UNAVAILABLE)?;
    let handle_meta = file.metadata().map_err(|_| UNAVAILABLE)?;
    check_private_meta(&handle_meta, owner_uid, false)?;
    if !same_file_identity(&path_meta, &handle_meta) {
        return Err(UNAVAILABLE);
    }
    acquire_lock_bounded(file, deadline)
}

#[allow(dead_code)]
fn acquire_lock_bounded(file: File, deadline: Instant) -> Res<CampaignLock> {
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(CampaignLock { _file: file }),
            Err(TryLockError::WouldBlock) => {
                let remain = deadline.saturating_duration_since(Instant::now());
                if remain.is_zero() {
                    return Err(UNAVAILABLE);
                }
                std::thread::sleep(remain.min(Duration::from_millis(5)));
            }
            Err(TryLockError::Error(_)) => return Err(UNAVAILABLE),
        }
    }
}

#[cfg(windows)]
fn open_for_read(path: &Path) -> Res<File> {
    for attempt in 0..8 {
        match File::open(path) {
            Ok(file) => return Ok(file),
            Err(err) if err.kind() == ErrorKind::PermissionDenied && attempt < 7 => {
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(_) => return Err(UNAVAILABLE),
        }
    }
    Err(UNAVAILABLE)
}

#[cfg(not(windows))]
fn open_for_read(path: &Path) -> Res<File> {
    File::open(path).map_err(|_| UNAVAILABLE)
}

pub(super) fn read_bounded_file(root: &Path, dir: &Path, path: &Path) -> Res<Vec<u8>> {
    verify_private_dir(root, dir)?;
    let owner_uid = root_owner_uid(root)?;
    let path_meta = fs::symlink_metadata(path).map_err(|_| UNAVAILABLE)?;
    check_private_meta(&path_meta, owner_uid, false)?;
    let file = open_for_read(path)?;
    let handle_meta = file.metadata().map_err(|_| UNAVAILABLE)?;
    check_private_meta(&handle_meta, owner_uid, false)?;
    if !same_file_identity(&path_meta, &handle_meta) {
        return Err(UNAVAILABLE);
    }
    let mut bytes = Vec::with_capacity(MAX_RECORD_BYTES);
    file.take((MAX_RECORD_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| UNAVAILABLE)?;
    if bytes.is_empty() || bytes.len() > MAX_RECORD_BYTES {
        return Err(UNAVAILABLE);
    }
    Ok(bytes)
}

fn open_temp_file(dir: &Path) -> Res<(std::path::PathBuf, File)> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| UNAVAILABLE)?
        .as_nanos();
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp = dir.join(format!(".tmp-{}-{seq}-{stamp}", std::process::id()));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(&temp).map_err(|_| UNAVAILABLE)?;
    Ok((temp, file))
}

#[cfg(windows)]
fn rename_bounded(temp: &Path, target: &Path, deadline: Instant) -> Res<()> {
    loop {
        match fs::rename(temp, target) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == ErrorKind::PermissionDenied => {
                let remain = deadline.saturating_duration_since(Instant::now());
                if remain.is_zero() {
                    return Err(UNAVAILABLE);
                }
                std::thread::sleep(remain.min(Duration::from_millis(2)));
            }
            Err(_) => return Err(UNAVAILABLE),
        }
    }
}

#[cfg(not(windows))]
fn rename_bounded(temp: &Path, target: &Path, _deadline: Instant) -> Res<()> {
    fs::rename(temp, target).map_err(|_| UNAVAILABLE)
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> Res<()> {
    File::open(dir)
        .and_then(|d| d.sync_all())
        .map_err(|_| UNAVAILABLE)
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> Res<()> {
    Ok(())
}

fn write_temp_and_rename(dir: &Path, target: &Path, bytes: &[u8], deadline: Instant) -> Res<()> {
    let (temp, mut file) = open_temp_file(dir)?;
    let write_res = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if write_res.is_err() || rename_bounded(&temp, target, deadline).is_err() {
        let _ = fs::remove_file(&temp);
        return Err(UNAVAILABLE);
    }
    sync_dir(dir)
}

pub(super) fn publish_atomic(
    root: &Path,
    dir: &Path,
    target: &Path,
    bytes: &[u8],
    deadline: Instant,
) -> Res<()> {
    let valid_input =
        !bytes.is_empty() && bytes.len() <= MAX_RECORD_BYTES && Instant::now() < deadline;
    if !valid_input {
        return Err(UNAVAILABLE);
    }
    verify_private_dir(root, dir)?;
    let owner_uid = root_owner_uid(root)?;
    if let Ok(meta) = fs::symlink_metadata(target) {
        check_private_meta(&meta, owner_uid, false)?;
    }
    write_temp_and_rename(dir, target, bytes, deadline)
}
