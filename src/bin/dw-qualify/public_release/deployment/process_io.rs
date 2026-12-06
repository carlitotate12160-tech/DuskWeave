//! Nonblocking pipe draining, bounded child collection, and process-group reaping.

use super::input::{DRes, DeployError};
use rustix::fs::OFlags;
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process_group};
use std::io::{ErrorKind, Read};
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStderr, ChildStdout, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

const MAX_CAPTURED_BYTES: usize = 65_536;
const POLL_STEP: Duration = Duration::from_millis(5);
pub(super) const OPERATION_CEILING: Duration = Duration::from_secs(1200);
pub(super) const CHILD_CEILING: Duration = Duration::from_secs(60);
pub(super) const REAP_GRACE: Duration = Duration::from_secs(1);

#[derive(Clone, Copy)]
pub(super) struct CommandWindow {
    work_end: Instant,
    reap_end: Instant,
}

impl CommandWindow {
    #[cfg(test)]
    pub(super) fn from_durations(timeout: Duration, reap_grace: Duration) -> DRes<Self> {
        if timeout.is_zero() {
            return Err(DeployError::unknown("operation_deadline_exceeded"));
        }
        let now = Instant::now();
        Ok(Self {
            work_end: now + timeout,
            reap_end: now + timeout + reap_grace,
        })
    }

    pub(super) fn remaining_work(self) -> Duration {
        self.work_end.saturating_duration_since(Instant::now())
    }

    #[cfg(test)]
    pub(super) fn work_end(self) -> Instant {
        self.work_end
    }

    pub(super) fn reap_end(self) -> Instant {
        self.reap_end
    }
}

#[derive(Clone, Copy)]
pub(super) struct OperationBudget {
    deadline: Instant,
    child_cap: Duration,
    reap_grace: Duration,
}

impl OperationBudget {
    pub(super) fn new() -> Self {
        Self {
            deadline: Instant::now() + OPERATION_CEILING,
            child_cap: CHILD_CEILING,
            reap_grace: REAP_GRACE,
        }
    }

    #[cfg(test)]
    pub(super) fn with_caps(total: Duration, child: Duration, reap: Duration) -> Self {
        Self {
            deadline: Instant::now() + total,
            child_cap: child,
            reap_grace: reap,
        }
    }

    pub(super) fn check_remaining(self) -> DRes<()> {
        if self
            .deadline
            .saturating_duration_since(Instant::now())
            .is_zero()
        {
            return Err(DeployError::unknown("operation_deadline_exceeded"));
        }
        Ok(())
    }

    pub(super) fn command_window(self) -> DRes<CommandWindow> {
        let now = Instant::now();
        let rem = self.deadline.saturating_duration_since(now);
        if rem <= self.reap_grace {
            return Err(DeployError::unknown("operation_deadline_exceeded"));
        }
        let work = (rem - self.reap_grace).min(self.child_cap);
        if work.is_zero() {
            return Err(DeployError::unknown("operation_deadline_exceeded"));
        }
        let work_end = now + work;
        Ok(CommandWindow {
            work_end,
            reap_end: work_end + self.reap_grace,
        })
    }

    pub(super) fn remaining_before_reap(self) -> DRes<Duration> {
        Ok(self.command_window()?.remaining_work())
    }

    pub(super) fn reap_grace(self) -> Duration {
        self.reap_grace
    }

    pub(super) fn split_cleanup_reserve(self, reserve: Duration) -> DRes<(Self, Self)> {
        let rem = self.deadline.saturating_duration_since(Instant::now());
        if reserve <= self.reap_grace || rem <= reserve + self.reap_grace {
            return Err(DeployError::unknown("operation_deadline_exceeded"));
        }
        let work = Self {
            deadline: self.deadline - reserve,
            child_cap: self.child_cap,
            reap_grace: self.reap_grace,
        };
        let cleanup = Self {
            deadline: self.deadline,
            child_cap: reserve.min(self.child_cap),
            reap_grace: self.reap_grace,
        };
        Ok((work, cleanup))
    }
}

pub(super) struct SubprocessOut {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr_bytes: usize,
}

fn set_nonblocking_fd<Fd: rustix::fd::AsFd>(fd: &Fd) -> DRes<()> {
    let flags = rustix::fs::fcntl_getfl(fd)
        .map_err(|_| DeployError::unknown("subprocess_pipe_setup_failed"))?;
    rustix::fs::fcntl_setfl(fd, flags | OFlags::NONBLOCK)
        .map_err(|_| DeployError::unknown("subprocess_pipe_setup_failed"))
}

fn append_pipe_chunk(
    buf_out: Option<&mut Vec<u8>>,
    chunk: &[u8],
    count: &mut usize,
    tag: &str,
) -> DRes<()> {
    *count = count.saturating_add(chunk.len());
    if *count > MAX_CAPTURED_BYTES {
        return Err(DeployError::unknown(format!("{tag}_output_exceeded")));
    }
    if let Some(v) = buf_out {
        v.extend_from_slice(chunk);
    }
    Ok(())
}

fn classify_pipe_err(err: &std::io::Error, tag: &str) -> DRes<bool> {
    if err.kind() == ErrorKind::Interrupted {
        Ok(true)
    } else if err.kind() == ErrorKind::WouldBlock {
        Ok(false)
    } else {
        Err(DeployError::unknown(format!("{tag}_pipe_read_failed")))
    }
}

fn read_pipe_once<R: Read>(
    pipe: &mut R,
    buf_out: Option<&mut Vec<u8>>,
    count: &mut usize,
    eof: &mut bool,
    tag: &str,
) -> DRes<bool> {
    let mut chunk = [0u8; 8192];
    match pipe.read(&mut chunk) {
        Ok(0) => {
            *eof = true;
            Ok(false)
        }
        Ok(n) => {
            append_pipe_chunk(buf_out, &chunk[..n], count, tag)?;
            Ok(true)
        }
        Err(e) => classify_pipe_err(&e, tag),
    }
}

fn drain_pipe<R: Read>(
    pipe: &mut R,
    mut buf_out: Option<&mut Vec<u8>>,
    count: &mut usize,
    eof: &mut bool,
    work_end: Instant,
    tag: &str,
) -> DRes<()> {
    while !*eof {
        if Instant::now() >= work_end {
            return Err(DeployError::unknown(format!("{tag}_timeout")));
        }
        if !read_pipe_once(pipe, buf_out.as_deref_mut(), count, eof, tag)? {
            break;
        }
    }
    Ok(())
}

fn send_pgid_kill(pgid: u32) {
    if let Ok(raw) = i32::try_from(pgid)
        && let Some(pid) = Pid::from_raw(raw)
    {
        let _: Result<(), Errno> = kill_process_group(pid, Signal::KILL);
    }
}

fn poll_reap_once(child: &mut Child, end: Instant, tag: &str) -> DRes<bool> {
    match child.try_wait() {
        Ok(Some(_)) => return Ok(true),
        Err(_) => return Err(DeployError::unknown(format!("{tag}_reap_unresolved"))),
        Ok(None) => {}
    }
    let left = end.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(DeployError::unknown(format!("{tag}_reap_unresolved")));
    }
    std::thread::sleep(left.min(POLL_STEP));
    Ok(false)
}

pub(super) fn kill_and_reap(
    child: &mut Child,
    pgid: u32,
    reap_end: Instant,
    tag: &str,
) -> DRes<()> {
    send_pgid_kill(pgid);
    let _ = child.kill();
    loop {
        if poll_reap_once(child, reap_end, tag)? {
            return Ok(());
        }
    }
}

struct PipeState<O, E> {
    stdout: O,
    stderr: E,
    out: Vec<u8>,
    err_bytes: usize,
    out_eof: bool,
    err_eof: bool,
}

fn drain_both_pipes<O: Read, E: Read>(
    ps: &mut PipeState<O, E>,
    work_end: Instant,
    tag: &str,
) -> DRes<()> {
    let mut out_len = ps.out.len();
    drain_pipe(
        &mut ps.stdout,
        Some(&mut ps.out),
        &mut out_len,
        &mut ps.out_eof,
        work_end,
        tag,
    )?;
    drain_pipe(
        &mut ps.stderr,
        None,
        &mut ps.err_bytes,
        &mut ps.err_eof,
        work_end,
        tag,
    )
}

fn finish_exited_child<O: Read, E: Read>(
    ps: &mut PipeState<O, E>,
    status: ExitStatus,
    work_end: Instant,
    tag: &str,
) -> DRes<Option<ExitStatus>> {
    drain_both_pipes(ps, work_end, tag)?;
    if ps.out_eof && ps.err_eof {
        if Instant::now() >= work_end {
            return Err(DeployError::unknown(format!("{tag}_timeout")));
        }
        return Ok(Some(status));
    }
    Ok(None)
}

fn step_child<O: Read, E: Read>(
    child: &mut Child,
    ps: &mut PipeState<O, E>,
    work_end: Instant,
    tag: &str,
) -> DRes<Option<ExitStatus>> {
    drain_both_pipes(ps, work_end, tag)?;
    let status = child
        .try_wait()
        .map_err(|_| DeployError::unknown(format!("{tag}_wait_failed")))?;
    if let Some(st) = status
        && let Some(done) = finish_exited_child(ps, st, work_end, tag)?
    {
        return Ok(Some(done));
    }
    let left = work_end.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(DeployError::unknown(format!("{tag}_timeout")));
    }
    std::thread::sleep(left.min(POLL_STEP));
    Ok(None)
}

fn take_child_pipes(child: &mut Child, tag: &str) -> DRes<PipeState<ChildStdout, ChildStderr>> {
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| DeployError::unknown(format!("{tag}_pipe_missing")))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| DeployError::unknown(format!("{tag}_pipe_missing")))?;
    set_nonblocking_fd(&stdout)?;
    set_nonblocking_fd(&stderr)?;
    Ok(PipeState {
        stdout,
        stderr,
        out: Vec::new(),
        err_bytes: 0,
        out_eof: false,
        err_eof: false,
    })
}

fn collect_child(child: &mut Child, work_end: Instant, tag: &str) -> DRes<SubprocessOut> {
    let mut ps = take_child_pipes(child, tag)?;
    loop {
        if let Some(status) = step_child(child, &mut ps, work_end, tag)? {
            return Ok(SubprocessOut {
                code: status.code(),
                stdout: ps.out,
                stderr_bytes: ps.err_bytes,
            });
        }
    }
}

pub(super) fn run_command_window(
    mut cmd: Command,
    stdin: Stdio,
    window: CommandWindow,
    tag: &str,
) -> DRes<SubprocessOut> {
    if Instant::now() >= window.work_end {
        return Err(DeployError::unknown(format!("{tag}_timeout")));
    }
    cmd.process_group(0)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|_| DeployError::unknown(format!("{tag}_spawn_failed")))?;
    drop(cmd);
    let pgid = child.id();
    let res = collect_child(&mut child, window.work_end, tag);
    if res.is_err() {
        kill_and_reap(&mut child, pgid, window.reap_end, tag)?;
    }
    res
}

#[cfg(test)]
pub(super) fn run_bounded_cmd(
    cmd: Command,
    stdin: Stdio,
    timeout: Duration,
    reap_grace: Duration,
    tag: &str,
) -> DRes<SubprocessOut> {
    let window = CommandWindow::from_durations(timeout, reap_grace)?;
    run_command_window(cmd, stdin, window, tag)
}
