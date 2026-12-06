//! Mountinfo private/readonly checks, mount-namespace identity, PID start identity, and disposal.

use super::super::host::{MAX_PROC_HOST_BYTES, read_bounded_utf8_with_limit};
use super::super::input::{DRes, DeployError as E};
use rustix::fs::{CWD, FileType, Mode, OFlags, ResolveFlags, fstat, openat2};
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process};
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::Path;
use std::time::{Duration, Instant};

pub(super) const MAX_MNT_NS_BYTES: usize = 64;
const POLL_STEP: Duration = Duration::from_millis(10);

fn has_prop(line: &str) -> bool {
    let Some((h, _)) = line.split_once(" - ") else {
        return true;
    };
    const TAGS: [&str; 3] = ["shared:", "master:", "propagate_from:"];
    h.split(' ')
        .skip(6)
        .any(|o| TAGS.iter().any(|p| o.starts_with(p)))
}

pub(super) fn verify_all_private_propagation(mi: &str) -> DRes<()> {
    let mut root = false;
    for l in mi.lines().filter(|l| !l.trim().is_empty()) {
        if has_prop(l) {
            return Err(E::refused("mount_propagation_not_private"));
        }
        root |= l.split(' ').nth(4) == Some("/");
    }
    root.then_some(())
        .ok_or_else(|| E::refused("mountinfo_missing_root"))
}

pub(super) fn verify_readonly_private_bind(mi: &str, tgt: &str) -> DRes<()> {
    for l in mi.lines().filter(|l| !l.trim().is_empty()) {
        let mut c = l.split(' ');
        if c.nth(4) == Some(tgt) {
            let ro = c.next().is_some_and(|o| o.split(',').any(|t| t == "ro"));
            return (ro && !has_prop(l))
                .then_some(())
                .ok_or_else(|| E::refused("bind_mount_not_readonly_private"));
        }
    }
    Err(E::refused("bind_mount_entry_missing"))
}

pub(super) fn verify_no_mount_at_target(mi: &str, tgt: &str) -> DRes<()> {
    let hit = mi.lines().any(|l| l.split(' ').nth(4) == Some(tgt));
    (!hit)
        .then_some(())
        .ok_or_else(|| E::unknown("host_mount_table_unexpected_bind"))
}

pub(super) fn validate_mnt_ns_id(raw: &str) -> DRes<String> {
    let d = raw.strip_prefix("mnt:[").and_then(|s| s.strip_suffix(']'));
    let ok = raw.len() <= MAX_MNT_NS_BYTES
        && d.is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
    ok.then(|| raw.to_owned())
        .ok_or_else(|| E::refused("mnt_ns_id_invalid"))
}

pub(super) fn read_mnt_ns_id(proc_root: &Path, pid: Option<u32>) -> DRes<String> {
    let sub = pid.map_or_else(|| "self/ns/mnt".into(), |p| format!("{p}/ns/mnt"));
    let link =
        fs::read_link(proc_root.join(sub)).map_err(|_| E::unknown("mnt_ns_readlink_failed"))?;
    validate_mnt_ns_id(link.to_str().ok_or_else(|| E::unknown("mnt_ns_non_utf8"))?)
}

pub(super) fn parse_proc_stat_start_ticks(raw: &str) -> DRes<u64> {
    raw.rfind(')')
        .and_then(|i| raw.get(i + 1..))
        .and_then(|r| r.split_whitespace().nth(19))
        .and_then(|t| t.parse().ok())
        .ok_or_else(|| E::unknown("proc_stat_start_ticks_invalid"))
}

pub(super) fn read_pid_start_ticks(proc_root: &Path, pid: u32) -> DRes<u64> {
    let p = proc_root.join(format!("{pid}/stat"));
    let raw = read_bounded_utf8_with_limit(&p, "proc_stat", MAX_PROC_HOST_BYTES)
        .map_err(|_| E::unknown("proc_stat_read_failed"))?;
    parse_proc_stat_start_ticks(&raw)
}

fn pid_dir_vanished(proc_root: &Path, pid: u32) -> bool {
    matches!(
        fs::symlink_metadata(proc_root.join(pid.to_string())),
        Err(e) if e.kind() == ErrorKind::NotFound
    )
}

fn is_vanished_pid_io(proc_root: &Path, pid: u32, err: &std::io::Error) -> bool {
    (err.kind() == ErrorKind::NotFound || err.raw_os_error() == Some(3))
        && pid_dir_vanished(proc_root, pid)
}

fn is_vanished_pid_errno(proc_root: &Path, pid: u32, err: Errno) -> bool {
    (err == Errno::NOENT || err == Errno::SRCH) && pid_dir_vanished(proc_root, pid)
}

fn open_proc_stat_or_vanished(proc_root: &Path, pid: u32) -> DRes<Option<File>> {
    let path = proc_root.join(format!("{pid}/stat"));
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    match openat2(CWD, &path, flags, Mode::empty(), ResolveFlags::empty()) {
        Ok(fd) => {
            let st = fstat(&fd).map_err(|_| E::unknown("proc_stat_read_failed"))?;
            if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
                return Err(E::unknown("proc_stat_not_regular"));
            }
            Ok(Some(File::from(fd)))
        }
        Err(e) if is_vanished_pid_errno(proc_root, pid, e) => Ok(None),
        Err(_) => Err(E::unknown("proc_stat_read_failed")),
    }
}

fn parse_proc_stat_bytes(buf: &[u8]) -> DRes<u64> {
    if buf.len() > MAX_PROC_HOST_BYTES {
        return Err(E::unknown("proc_stat_oversize"));
    }
    let text = std::str::from_utf8(buf).map_err(|_| E::unknown("proc_stat_non_utf8"))?;
    parse_proc_stat_start_ticks(text)
}

fn classify_vanished_proc_io<T>(
    proc_root: &Path,
    pid: u32,
    err: &std::io::Error,
    reason: &str,
) -> DRes<Option<T>> {
    if is_vanished_pid_io(proc_root, pid, err) {
        Ok(None)
    } else {
        Err(E::unknown(reason))
    }
}

fn read_pid_start_ticks_or_vanished(proc_root: &Path, pid: u32) -> DRes<Option<u64>> {
    let Some(file) = open_proc_stat_or_vanished(proc_root, pid)? else {
        return Ok(None);
    };
    let mut buf = Vec::new();
    match file
        .take((MAX_PROC_HOST_BYTES + 1) as u64)
        .read_to_end(&mut buf)
    {
        Ok(_) => parse_proc_stat_bytes(&buf).map(Some),
        Err(e) => classify_vanished_proc_io(proc_root, pid, &e, "proc_stat_read_failed"),
    }
}

pub(super) fn pid_ns_match(proc_root: &Path, pid: u32, ns: &str) -> DRes<Option<(u32, u64)>> {
    let link = match fs::read_link(proc_root.join(format!("{pid}/ns/mnt"))) {
        Ok(l) => l,
        Err(e) => return classify_vanished_proc_io(proc_root, pid, &e, "proc_ns_inspect_failed"),
    };
    if link.to_str() != Some(ns) {
        return Ok(None);
    }
    Ok(read_pid_start_ticks_or_vanished(proc_root, pid)?.map(|t| (pid, t)))
}

pub(super) fn find_pids_in_mnt_ns(
    proc_root: &Path,
    ns: &str,
    skip: Option<u32>,
) -> DRes<Vec<(u32, u64)>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(proc_root).map_err(|_| E::unknown("proc_scan_read_failed"))? {
        let ent = entry.map_err(|_| E::unknown("proc_scan_entry_failed"))?;
        let Some(pid) = ent.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if skip != Some(pid)
            && let Some(item) = pid_ns_match(proc_root, pid, ns)?
        {
            out.push(item);
        }
    }
    Ok(out)
}

fn kill_verified_ns_pid(proc_root: &Path, ns: &str, pid: u32, ticks: u64) -> DRes<()> {
    if pid_ns_match(proc_root, pid, ns)? != Some((pid, ticks)) {
        return Ok(());
    }
    let raw = i32::try_from(pid).map_err(|_| E::unknown("context_pid_out_of_range"))?;
    let p = Pid::from_raw(raw).ok_or_else(|| E::unknown("context_pid_invalid"))?;
    match kill_process(p, Signal::KILL) {
        Ok(()) | Err(Errno::SRCH) => Ok(()),
        Err(_) => Err(E::unknown("context_pid_kill_failed")),
    }
}

pub(super) fn dispose_namespace_processes(
    proc_root: &Path,
    ns: &str,
    skip: Option<u32>,
    deadline: Instant,
) -> DRes<()> {
    loop {
        let pids = find_pids_in_mnt_ns(proc_root, ns, skip)?;
        if pids.is_empty() {
            return Ok(());
        }
        for (pid, ticks) in pids {
            kill_verified_ns_pid(proc_root, ns, pid, ticks)?;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(E::unknown("context_namespace_disposal_unresolved"));
        }
        std::thread::sleep(left.min(POLL_STEP));
    }
}
