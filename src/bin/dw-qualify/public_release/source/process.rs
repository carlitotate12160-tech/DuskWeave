//! Bounded Git subprocess execution with single monotonic deadline and process-group cleanup.

use super::super::descriptor::ReleaseError;
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process_group};
use std::io::{ErrorKind, Read};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

const GIT_BIN: &str = "/usr/bin/git";
pub(super) const GIT_TIMEOUT: Duration = Duration::from_secs(20);
pub(in super::super::super) const MAX_GIT_OUTPUT_BYTES: usize = 1_048_576;
const CLEANUP_GRACE: Duration = Duration::from_secs(1);
const POLL_STEP: Duration = Duration::from_millis(2);

#[derive(Debug)]
pub(in super::super::super) struct GitOutput {
    pub status_code: Option<i32>,
    pub stdout: Vec<u8>,
}

fn set_nonblocking(stdout: &ChildStdout) -> Result<(), ReleaseError> {
    let flags = fcntl_getfl(stdout)
        .map_err(|_| ReleaseError::refused("git_provenance_invocation_failed"))?;
    fcntl_setfl(stdout, flags | OFlags::NONBLOCK)
        .map_err(|_| ReleaseError::refused("git_provenance_invocation_failed"))
}

fn read_nonblocking_chunk(
    stdout: &mut ChildStdout,
    buf: &mut [u8],
) -> Result<Option<usize>, ReleaseError> {
    loop {
        match stdout.read(buf) {
            Ok(n) => return Ok(Some(n)),
            Err(e) => match e.kind() {
                ErrorKind::Interrupted => continue,
                ErrorKind::WouldBlock => return Ok(None),
                _ => return Err(ReleaseError::refused("git_provenance_read_failed")),
            },
        }
    }
}

fn drain_stdout(
    stdout: &mut ChildStdout,
    out: &mut Vec<u8>,
    eof: &mut bool,
) -> Result<(), ReleaseError> {
    let mut buf = [0u8; 8192];
    while !*eof {
        let Some(n) = read_nonblocking_chunk(stdout, &mut buf)? else {
            break;
        };
        if n == 0 {
            *eof = true;
            break;
        }
        if out.len().saturating_add(n) > MAX_GIT_OUTPUT_BYTES {
            return Err(ReleaseError::refused("git_provenance_output_exceeded"));
        }
        out.extend_from_slice(&buf[..n]);
    }
    Ok(())
}

fn signal_group_kill(child: &mut Child, pgid: u32) {
    if let Ok(raw) = i32::try_from(pgid)
        && let Some(pid) = Pid::from_raw(raw)
    {
        match kill_process_group(pid, Signal::KILL) {
            Ok(()) | Err(Errno::SRCH) => {}
            Err(_) => {}
        }
    }
    let _ = child.kill();
}

fn cleanup_process_group(
    child: &mut Child,
    pgid: u32,
    grace: Duration,
) -> Result<(), ReleaseError> {
    signal_group_kill(child, pgid);
    let cleanup_end = Instant::now() + grace;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return Ok(()),
            Err(_) => return Err(ReleaseError::refused("git_provenance_cleanup_unresolved")),
            Ok(None) => {}
        }
        let left = cleanup_end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ReleaseError::refused("git_provenance_cleanup_unresolved"));
        }
        std::thread::sleep(left.min(POLL_STEP));
    }
}

fn step_wait_child(
    child: &mut Child,
    stdout: &mut ChildStdout,
    out: &mut Vec<u8>,
    eof: &mut bool,
    deadline: Instant,
) -> Result<Option<ExitStatus>, ReleaseError> {
    drain_stdout(stdout, out, eof)?;
    let status = child
        .try_wait()
        .map_err(|_| ReleaseError::refused("git_provenance_wait_failed"))?;
    if status.is_some() {
        drain_stdout(stdout, out, eof)?;
        if *eof {
            return Ok(status);
        }
    }
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(ReleaseError::refused("git_provenance_timeout"));
    }
    std::thread::sleep(left.min(POLL_STEP));
    Ok(None)
}

fn collect_bounded(
    child: &mut Child,
    stdout: &mut ChildStdout,
    deadline: Instant,
) -> Result<GitOutput, ReleaseError> {
    let mut out = Vec::new();
    let mut eof = false;
    loop {
        if let Some(status) = step_wait_child(child, stdout, &mut out, &mut eof, deadline)? {
            return Ok(GitOutput {
                status_code: status.code(),
                stdout: out,
            });
        }
    }
}

fn run_spawned_child(child: &mut Child, deadline: Instant) -> Result<GitOutput, ReleaseError> {
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| ReleaseError::refused("git_provenance_invocation_failed"))?;
    set_nonblocking(&stdout)?;
    collect_bounded(child, &mut stdout, deadline)
}

pub(in super::super::super) fn run_command_with_timeout(
    mut cmd: Command,
    timeout: Duration,
) -> Result<GitOutput, ReleaseError> {
    cmd.process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|_| ReleaseError::refused("git_provenance_invocation_failed"))?;
    let pgid = child.id();
    let res = run_spawned_child(&mut child, Instant::now() + timeout);
    if res.is_err() {
        cleanup_process_group(&mut child, pgid, CLEANUP_GRACE)?;
    }
    res
}

pub(super) fn run_git_status_with_timeout(
    source_root: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<GitOutput, ReleaseError> {
    let mut cmd = Command::new(GIT_BIN);
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.ignorestat=false",
        ])
        .arg("-C")
        .arg(source_root)
        .args(args);
    run_command_with_timeout(cmd, timeout)
}

pub(super) fn run_git_bytes(source_root: &Path, args: &[&str]) -> Result<Vec<u8>, ReleaseError> {
    let out = run_git_status_with_timeout(source_root, args, GIT_TIMEOUT)?;
    if out.status_code != Some(0) {
        return Err(ReleaseError::refused("git_provenance_command_failed"));
    }
    Ok(out.stdout)
}

pub(super) fn run_git_text(source_root: &Path, args: &[&str]) -> Result<String, ReleaseError> {
    let raw = run_git_bytes(source_root, args)?;
    String::from_utf8(raw).map_err(|_| ReleaseError::refused("git_provenance_non_utf8"))
}
