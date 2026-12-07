//! Bounded helper stdout event framing, correlation checks, and draining child lifetimes.

use super::topology::{TARGET_IPV4, TARGET_PORT, TcpProbeConfig};
use duskweave::{Fail, Res};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::process::{Pid, Signal, kill_process_group};
use serde::{Deserialize, Serialize};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(super) const EVENT_PREFIX: &str = "DW_DEV_EVT:";
pub(super) const MAX_CHILD_STDOUT_BYTES: usize = 32_768;
const POLL_STEP: Duration = Duration::from_millis(5);
/// The single cleanup-only allowance of one owned helper.
const CLEANUP_ALLOWANCE: Duration = Duration::from_secs(1);
static UNCONFIRMED_HELPER: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct ProbeEvent {
    pub role: String,
    pub correlation: String,
    pub event: String,
}

pub(super) fn emit_event(role: &str, correlation: &str, event: &str) {
    let ev = ProbeEvent {
        role: role.to_owned(),
        correlation: correlation.to_owned(),
        event: event.to_owned(),
    };
    if let Ok(line) = serde_json::to_string(&ev) {
        println!("{EVENT_PREFIX}{line}");
        let _ = std::io::Write::flush(&mut std::io::stdout());
    }
}

pub(super) fn parse_event_line(
    raw_line: &str,
    expected_role: &str,
    expected_corr: &str,
) -> Res<Option<ProbeEvent>> {
    let line = raw_line.trim_end_matches('\r');
    let Some(json_part) = line.strip_prefix(EVENT_PREFIX) else {
        return Ok(None);
    };
    let ev: ProbeEvent =
        serde_json::from_str(json_part).map_err(|_| Fail::State("probe_event_malformed"))?;
    if ev.role != expected_role || ev.correlation != expected_corr {
        return Err(Fail::State("probe_event_correlation_mismatch"));
    }
    Ok(Some(ev))
}

/// Parsed stdout of one helper. The first fault is sticky; events parsed before it stay visible.
struct EventStream {
    role: String,
    correlation: String,
    pending: Vec<u8>,
    total: usize,
    events: Vec<ProbeEvent>,
    fault: Option<Fail>,
}

impl EventStream {
    fn line(&mut self, raw: &[u8]) -> Res<()> {
        let text = std::str::from_utf8(raw).map_err(|_| Fail::State("probe_stdout_non_utf8"))?;
        let Some(ev) = parse_event_line(text, &self.role, &self.correlation)? else {
            return Ok(());
        };
        if self.saw(&ev.event) {
            return Err(Fail::State("duplicate_probe_event"));
        }
        self.events.push(ev);
        Ok(())
    }

    fn complete_lines(&mut self) -> Res<()> {
        while let Some(pos) = self.pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=pos).collect();
            self.line(&line[..pos])?;
        }
        Ok(())
    }

    fn feed(&mut self, chunk: &[u8]) {
        self.total = self.total.saturating_add(chunk.len());
        if self.total > MAX_CHILD_STDOUT_BYTES {
            self.fault = Some(Fail::State("probe_stdout_overflow"));
            return;
        }
        self.pending.extend_from_slice(chunk);
        self.fault = self.complete_lines().err();
    }

    fn finish(&mut self) {
        let tail = std::mem::take(&mut self.pending);
        if !tail.is_empty() {
            self.fault = self.line(&tail).err();
        }
    }

    fn saw(&self, wanted: &str) -> bool {
        self.events.iter().any(|e| e.event == wanted)
    }
}

/// Owns one helper, its process group, and its nonblocking stdout. The leader is reaped only after
/// EOF, so the signalled group identity stays reserved while any holder of the pipe may remain.
pub(super) struct ProbeProcess {
    child: Option<Child>,
    stdout: Option<ChildStdout>,
    stream: EventStream,
    cleanup_end: Option<Instant>,
}

fn set_nonblocking(stdout: &ChildStdout) -> Res<()> {
    let flags = fcntl_getfl(stdout).map_err(|_| Fail::State("probe_stdout_setup_failed"))?;
    fcntl_setfl(stdout, flags | OFlags::NONBLOCK)
        .map_err(|_| Fail::State("probe_stdout_setup_failed"))
}

impl ProbeProcess {
    /// Process-group custody is established here, at the owned spawn.
    pub(super) fn spawn(
        mut cmd: Command,
        expected_role: &str,
        expected_corr: &str,
        spawn_err: Fail,
    ) -> Res<Self> {
        let mut child = cmd
            .process_group(0)
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|_| spawn_err)?;
        let stdout = child.stdout.take();
        let mut proc = Self {
            child: Some(child),
            stdout,
            stream: EventStream {
                role: expected_role.to_owned(),
                correlation: expected_corr.to_owned(),
                pending: Vec::new(),
                total: 0,
                events: Vec::new(),
                fault: None,
            },
            cleanup_end: None,
        };
        let missing = Err(Fail::State("probe_stdout_missing"));
        match proc.stdout.as_ref().map_or(missing, set_nonblocking) {
            Ok(()) => Ok(proc),
            Err(e) => Err(proc.dispose_after(e)),
        }
    }

    pub(super) fn send_stdin(&mut self, bytes: &[u8]) -> Res<()> {
        let stdin = self.child.as_mut().and_then(|c| c.stdin.take());
        stdin
            .ok_or(Fail::State("probe_stdin_missing"))?
            .write_all(bytes)
            .map_err(|_| Fail::State("probe_stdin_write_failed"))
    }

    /// Drains whatever is available without blocking; never waits for the writer.
    fn pump(&mut self) {
        let mut chunk = [0u8; 512];
        while self.stream.fault.is_none() {
            let Some(out) = self.stdout.as_mut() else {
                return;
            };
            match out.read(&mut chunk) {
                Ok(0) => {
                    self.stdout = None;
                    self.stream.finish();
                }
                Ok(n) => self.stream.feed(&chunk[..n]),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => return,
                Err(_) => self.stream.fault = Some(Fail::State("probe_stdout_read_failed")),
            }
        }
    }

    /// Cleanup-only drain: discards bytes until EOF, would-block, or the cleanup deadline.
    fn discard_stdout(&mut self, end: Instant) {
        let mut chunk = [0u8; 512];
        while Instant::now() < end {
            let Some(out) = self.stdout.as_mut() else {
                return;
            };
            match out.read(&mut chunk) {
                Ok(0) => self.stdout = None,
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return,
            }
        }
    }

    fn try_reap(&mut self) -> Res<Option<ExitStatus>> {
        let child = self
            .child
            .as_mut()
            .ok_or(Fail::State("probe_child_missing"))?;
        let status = child
            .try_wait()
            .map_err(|_| Fail::Unresolved("probe_disposal_unconfirmed"))?;
        if status.is_some() {
            self.child = None;
        }
        Ok(status)
    }

    /// Signals only the unreaped leader and the group created for it at spawn.
    fn signal_owned(&mut self) {
        let Some(child) = self.child.as_mut() else {
            return;
        };
        if let Some(pid) = i32::try_from(child.id()).ok().and_then(Pid::from_raw) {
            let _ = kill_process_group(pid, Signal::KILL);
        }
        let _ = child.kill();
    }

    fn dispose_after(&mut self, original: Fail) -> Fail {
        match self.kill_and_reap() {
            Ok(()) => original,
            Err(unresolved) => unresolved,
        }
    }

    pub(super) fn wait_for_event(&mut self, wanted: &str, deadline: Instant) -> Res<()> {
        loop {
            if self.stream.saw(wanted) {
                return Ok(());
            }
            self.pump();
            if self.stream.saw(wanted) {
                return Ok(());
            }
            if let Some(fault) = self.stream.fault {
                return Err(self.dispose_after(fault));
            }
            if self.stdout.is_none() {
                return Err(self.dispose_after(Fail::State("probe_eof_before_event")));
            }
            if Instant::now() >= deadline {
                return Err(self.dispose_after(Fail::State("probe_event_timeout")));
            }
            std::thread::sleep(POLL_STEP);
        }
    }

    /// EOF and reap both consume the caller's absolute deadline.
    pub(super) fn wait_exit_with_events(
        mut self,
        deadline: Instant,
        required_events: &[&str],
    ) -> Res<(ExitStatus, Vec<ProbeEvent>)> {
        let status = loop {
            self.pump();
            if let Some(fault) = self.stream.fault {
                return Err(self.dispose_after(fault));
            }
            if self.stdout.is_none()
                && let Some(status) = self.try_reap()?
            {
                break status;
            }
            if Instant::now() >= deadline {
                return Err(self.dispose_after(Fail::State("probe_wait_timeout")));
            }
            std::thread::sleep(POLL_STEP);
        };
        let events = std::mem::take(&mut self.stream.events);
        verify_required_event_order(&events, required_events)?;
        Ok((status, events))
    }

    /// Bounded by one allowance per helper, however often it is retried.
    pub(super) fn kill_and_reap(&mut self) -> Res<()> {
        if self.child.is_none() {
            return Ok(());
        }
        self.signal_owned();
        let end = *self
            .cleanup_end
            .get_or_insert_with(|| Instant::now() + CLEANUP_ALLOWANCE);
        loop {
            self.discard_stdout(end);
            if self.stdout.is_none() && self.try_reap()?.is_some() {
                return Ok(());
            }
            if Instant::now() >= end {
                self.record_unconfirmed();
                return Err(Fail::Unresolved("probe_disposal_unconfirmed"));
            }
            std::thread::sleep(POLL_STEP);
        }
    }

    fn record_unconfirmed(&self) {
        UNCONFIRMED_HELPER.store(true, Ordering::SeqCst);
        if let Some(child) = self.child.as_ref() {
            eprintln!(
                "DW_DEV_PROBE_UNRESOLVED:pgid={}:role={}:correlation={}",
                child.id(),
                self.stream.role,
                self.stream.correlation
            );
        }
    }
}

impl Drop for ProbeProcess {
    /// Signals without waiting; dropping never certifies disposal.
    fn drop(&mut self) {
        self.signal_owned();
        if self.child.is_some() && !matches!(self.try_reap(), Ok(Some(_))) {
            self.record_unconfirmed();
        }
    }
}

/// True once any helper in this process could not be confirmed disposed.
pub(super) fn helper_disposal_unconfirmed() -> bool {
    UNCONFIRMED_HELPER.load(Ordering::SeqCst)
}

pub(super) fn verify_required_event_order(events: &[ProbeEvent], required: &[&str]) -> Res<()> {
    let mut idx = 0usize;
    for req in required {
        let Some(offset) = events[idx..].iter().position(|e| e.event == *req) else {
            return Err(Fail::State("probe_required_event_missing"));
        };
        idx += offset + 1;
    }
    Ok(())
}

pub(super) fn spawn_tcp_probe(
    attempt: Uuid,
    case: &str,
    dst_ip: &str,
    port: u16,
    timeout_ms: u64,
    hold_ms: u64,
) -> Res<ProbeProcess> {
    let exe = std::env::current_exe().map_err(|_| Fail::State("probe_exe_failed"))?;
    let netns = crate::network::netns_path(attempt);
    let ns_name = netns
        .rsplit('/')
        .next()
        .ok_or(Fail::State("probe_ns_invalid"))?;
    let correlation = format!("{attempt}:{case}");
    let payload = serde_json::to_vec(&TcpProbeConfig {
        correlation: correlation.clone(),
        dst_ipv4: dst_ip.to_owned(),
        dst_port: port,
        timeout_ms,
        hold_ms,
    })
    .map_err(|_| Fail::State("probe_req_ser_failed"))?;
    let mut cmd = Command::new("/usr/sbin/ip");
    cmd.env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("DW_DEV_NATIVE_ROLE", "tcp_probe")
        .args(["netns", "exec", ns_name])
        .arg(&exe)
        .args([
            "--exact",
            "dev_host_native::dev_tcp_probe_child",
            "--ignored",
            "--nocapture",
        ])
        .stdin(Stdio::piped())
        .stderr(Stdio::null());
    let mut proc = ProbeProcess::spawn(
        cmd,
        "tcp_probe",
        &correlation,
        Fail::State("probe_spawn_failed"),
    )?;
    // A helper that never received its request fails its own required-event checks.
    let _ = proc.send_stdin(&payload);
    Ok(proc)
}

pub(super) fn run_tcp_probe_once(
    attempt: Uuid,
    case: &str,
    ip: &str,
    port: u16,
    timeout_ms: u64,
    expect_allow: bool,
) -> Res<()> {
    let proc = spawn_tcp_probe(attempt, case, ip, port, timeout_ms, 0)?;
    let deadline = Instant::now() + Duration::from_millis(timeout_ms + 2_000);
    let required: &[&str] = if expect_allow {
        &["CONNECTED", "PING_OK"]
    } else {
        &["ONCE_CONNECT_BLOCKED"]
    };
    let (status, _) = proc.wait_exit_with_events(deadline, required)?;
    let want_code = if expect_allow { 0 } else { 1 };
    if status.code() != Some(want_code) {
        return Err(Fail::State("unexpected_probe_exit_code"));
    }
    Ok(())
}

pub(super) fn validate_persistent_drop_result(
    status: ExitStatus,
    events: &[ProbeEvent],
) -> Res<()> {
    verify_required_event_order(events, &["CONNECTED", "PING_OK", "NET_LOST"])?;
    if status.code() != Some(3) {
        return Err(Fail::State("persistent_probe_unexpected_exit"));
    }
    Ok(())
}

pub(super) fn test_persistent_drop(
    attempt: Uuid,
    case: &str,
    drop_action: impl FnOnce() -> Res<()>,
    max_after_drop: Duration,
) -> Res<Duration> {
    let mut proc = spawn_tcp_probe(attempt, case, TARGET_IPV4, TARGET_PORT, 500, 5_000)?;
    let ready_end = Instant::now() + Duration::from_secs(2);
    proc.wait_for_event("CONNECTED", ready_end)?;
    proc.wait_for_event("PING_OK", ready_end)?;
    let t_drop = Instant::now();
    if let Err(e) = drop_action() {
        return Err(proc.dispose_after(e));
    }
    let (status, events) = proc.wait_exit_with_events(t_drop + max_after_drop, &[])?;
    validate_persistent_drop_result(status, &events)?;
    Ok(t_drop.elapsed())
}

fn exchange_ping_pong(stream: &mut std::net::TcpStream) -> bool {
    let mut buf = [0u8; 4];
    stream.write_all(b"ping").is_ok() && stream.read_exact(&mut buf).is_ok() && &buf == b"ping"
}

fn ping_echo_loop(stream: &mut std::net::TcpStream, corr: &str, hold_ms: u64) -> i32 {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
    emit_event("tcp_probe", corr, "CONNECTED");
    if !exchange_ping_pong(stream) {
        emit_event("tcp_probe", corr, "INITIAL_PING_FAILED");
        return 4;
    }
    emit_event("tcp_probe", corr, "PING_OK");
    if hold_ms == 0 {
        return 0;
    }
    let end = Instant::now() + Duration::from_millis(hold_ms);
    while Instant::now() < end {
        std::thread::sleep(Duration::from_millis(40));
        if !exchange_ping_pong(stream) {
            emit_event("tcp_probe", corr, "NET_LOST");
            return 3;
        }
    }
    emit_event("tcp_probe", corr, "HELD_TO_END");
    0
}

pub(super) fn run_tcp_probe_from_stdin() -> i32 {
    let mut raw = Vec::new();
    if std::io::stdin().take(2048).read_to_end(&mut raw).is_err() {
        return 2;
    }
    let Ok(cfg) = serde_json::from_slice::<TcpProbeConfig>(&raw) else {
        return 2;
    };
    let Ok(addr) = format!("{}:{}", cfg.dst_ipv4, cfg.dst_port).parse() else {
        return 2;
    };
    let Ok(mut stream) =
        std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(cfg.timeout_ms))
    else {
        if cfg.hold_ms == 0 {
            emit_event("tcp_probe", &cfg.correlation, "ONCE_CONNECT_BLOCKED");
            return 1;
        }
        emit_event("tcp_probe", &cfg.correlation, "PERSIST_CONNECT_FAILED");
        return 4;
    };
    ping_echo_loop(&mut stream, &cfg.correlation, cfg.hold_ms)
}
