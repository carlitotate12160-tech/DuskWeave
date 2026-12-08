//! Bounded local-control file storage and permanent campaign lock handling.
use super::super::control_domain::{Fail, Res};
use super::{UNAVAILABLE, redirected, safe_root};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(super) const MAX_RECORD_BYTES: usize = 512;
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// A publication whose rename is known to be visible. An `Err` from publishing
/// claims neither visibility nor rollback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Publication {
    /// Acknowledged under this platform's storage contract.
    Confirmed,
    /// Visible to later readers; crash durability is not confirmed.
    DurabilityUnconfirmed,
}
impl Publication {
    pub(super) fn require_confirmed(self) -> Res<()> {
        (self == Self::Confirmed)
            .then_some(())
            .ok_or(Fail::Unresolved("run_control_durability_unconfirmed"))
    }
}

#[allow(dead_code)]
pub(crate) struct CampaignLock {
    _file: File,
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

fn check_private_path(path: &Path, owner_uid: u32) -> Res<fs::Metadata> {
    let meta = fs::symlink_metadata(path).map_err(|_| UNAVAILABLE)?;
    check_private_meta(&meta, owner_uid, false)?;
    Ok(meta)
}

fn open_verified_file(
    path: &Path,
    owner_uid: u32,
    opener: impl FnOnce(&Path) -> Res<File>,
) -> Res<File> {
    let path_meta = check_private_path(path, owner_uid)?;
    let file = opener(path)?;
    let handle_meta = file.metadata().map_err(|_| UNAVAILABLE)?;
    check_private_meta(&handle_meta, owner_uid, false)?;
    same_file_identity(&path_meta, &handle_meta)
        .then_some(file)
        .ok_or(UNAVAILABLE)
}

#[allow(dead_code)]
fn open_new_lock_file(lock_path: &Path) -> std::io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(lock_path)
}

#[allow(dead_code)]
fn create_lock_file(lock_path: &Path, owner_uid: u32) -> Res<()> {
    match open_new_lock_file(lock_path) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            check_private_path(lock_path, owner_uid).map(|_| ())
        }
        Err(_) => Err(UNAVAILABLE),
    }
}

#[allow(dead_code)]
fn ensure_lock_file(lock_path: &Path, owner_uid: u32) -> Res<()> {
    match fs::symlink_metadata(lock_path) {
        Ok(meta) => check_private_meta(&meta, owner_uid, false),
        Err(err) if err.kind() == ErrorKind::NotFound => create_lock_file(lock_path, owner_uid),
        Err(_) => Err(UNAVAILABLE),
    }
}

#[allow(dead_code)]
fn open_for_read_write(path: &Path) -> Res<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|_| UNAVAILABLE)
}

#[allow(dead_code)]
pub(crate) fn lock_campaign(root: &Path, lock_path: &Path, deadline: Instant) -> Res<CampaignLock> {
    if Instant::now() >= deadline {
        return Err(UNAVAILABLE);
    }
    safe_root(root)?;
    let owner_uid = root_owner_uid(root)?;
    ensure_lock_file(lock_path, owner_uid)?;
    let file = open_verified_file(lock_path, owner_uid, open_for_read_write)?;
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

fn read_limited_bytes(file: File) -> Res<Vec<u8>> {
    let mut bytes = Vec::with_capacity(MAX_RECORD_BYTES);
    file.take((MAX_RECORD_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| UNAVAILABLE)?;
    if bytes.is_empty() || bytes.len() > MAX_RECORD_BYTES {
        return Err(UNAVAILABLE);
    }
    Ok(bytes)
}

pub(super) fn read_bounded_file(root: &Path, dir: &Path, path: &Path) -> Res<Vec<u8>> {
    verify_private_dir(root, dir)?;
    let owner_uid = root_owner_uid(root)?;
    let file = open_verified_file(path, owner_uid, open_for_read)?;
    read_limited_bytes(file)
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

/// The publication deadline gates every rename attempt, including the first.
fn before_rename(deadline: Instant) -> Res<()> {
    let now = Instant::now();
    #[cfg(test)]
    {
        if fault::take(fault::Fault::BeforeRename) {
            return Err(UNAVAILABLE);
        }
    }
    #[cfg(test)]
    let now = if fault::take(fault::Fault::DeadlinePassed) {
        deadline
    } else {
        now
    };
    (now < deadline).then_some(()).ok_or(UNAVAILABLE)
}

#[cfg(windows)]
fn rename_bounded(temp: &Path, target: &Path, deadline: Instant) -> Res<()> {
    loop {
        before_rename(deadline)?;
        match fs::rename(temp, target) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == ErrorKind::PermissionDenied => {
                let remain = deadline.saturating_duration_since(Instant::now());
                std::thread::sleep(remain.min(Duration::from_millis(2)));
            }
            Err(_) => return Err(UNAVAILABLE),
        }
    }
}

#[cfg(not(windows))]
fn rename_bounded(temp: &Path, target: &Path, deadline: Instant) -> Res<()> {
    before_rename(deadline)?;
    fs::rename(temp, target).map_err(|_| UNAVAILABLE)
}

#[cfg(unix)]
pub(super) fn sync_dir(dir: &Path) -> Res<()> {
    File::open(dir)
        .and_then(|d| d.sync_all())
        .map_err(|_| UNAVAILABLE)
}

#[cfg(not(unix))]
pub(super) fn sync_dir(_dir: &Path) -> Res<()> {
    Ok(())
}

fn acknowledge_rename(dir: &Path) -> Publication {
    #[cfg(test)]
    {
        if fault::take(fault::Fault::DirectorySync) {
            return Publication::DurabilityUnconfirmed;
        }
    }
    match sync_dir(dir) {
        Ok(()) => Publication::Confirmed,
        Err(_) => Publication::DurabilityUnconfirmed,
    }
}

fn write_temp_and_rename(
    dir: &Path,
    target: &Path,
    bytes: &[u8],
    deadline: Instant,
) -> Res<Publication> {
    let (temp, mut file) = open_temp_file(dir)?;
    let write_res = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if write_res.is_err() || rename_bounded(&temp, target, deadline).is_err() {
        let _ = fs::remove_file(&temp);
        return Err(UNAVAILABLE);
    }
    Ok(acknowledge_rename(dir))
}

fn check_optional_private_target(target: &Path, owner_uid: u32) -> Res<()> {
    if let Ok(meta) = fs::symlink_metadata(target) {
        check_private_meta(&meta, owner_uid, false)?;
    }
    Ok(())
}

fn check_publish_bounds(bytes: &[u8], deadline: Instant) -> Res<()> {
    let ok = !bytes.is_empty() && bytes.len() <= MAX_RECORD_BYTES && Instant::now() < deadline;
    ok.then_some(()).ok_or(UNAVAILABLE)
}

pub(super) fn publish_atomic(
    root: &Path,
    dir: &Path,
    target: &Path,
    bytes: &[u8],
    deadline: Instant,
) -> Res<Publication> {
    check_publish_bounds(bytes, deadline)?;
    verify_private_dir(root, dir)?;
    let owner_uid = root_owner_uid(root)?;
    check_optional_private_target(target, owner_uid)?;
    write_temp_and_rename(dir, target, bytes, deadline)
}

/// One-shot, calling-thread storage faults for owner-local tests only.
#[cfg(test)]
pub(crate) mod fault {
    use std::cell::Cell;
    #[derive(Clone, Copy, PartialEq, Eq)]
    #[allow(dead_code)]
    pub(crate) enum Fault {
        BeforeRename,
        DeadlinePassed,
        DirectorySync,
    }
    thread_local! {
        static ARMED: Cell<Option<Fault>> = const { Cell::new(None) };
    }
    #[allow(dead_code)]
    pub(crate) fn arm(fault: Fault) {
        ARMED.set(Some(fault));
    }
    pub(super) fn take(fault: Fault) -> bool {
        let hit = ARMED.get() == Some(fault);
        if hit {
            ARMED.set(None);
        }
        hit
    }
}
