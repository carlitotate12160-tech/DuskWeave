//! Bounded helper stdout event framing, correlation checks, and draining child lifetimes.

use super::topology::{TARGET_IPV4, TARGET_PORT, TcpProbeConfig};
use duskweave::{Fail, Res};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(super) const EVENT_PREFIX: &str = "DW_DEV_EVT:";
pub(super) const MAX_CHILD_STDOUT_BYTES: usize = 32_768;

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

fn process_line_bytes(
    raw: &[u8],
    expected_role: &str,
    expected_corr: &str,
    seen: &mut Vec<ProbeEvent>,
    tx: &mpsc::SyncSender<Res<ProbeEvent>>,
) -> Res<()> {
    let text = std::str::from_utf8(raw).map_err(|_| Fail::State("probe_stdout_non_utf8"))?;
    let Some(ev) = parse_event_line(text, expected_role, expected_corr)? else {
        return Ok(());
    };
    if seen.iter().any(|prior| prior.event == ev.event) {
        return Err(Fail::State("duplicate_probe_event"));
    }
    seen.push(ev.clone());
    let _ = tx.send(Ok(ev));
    Ok(())
}

fn drain_lines(
    buf: &mut Vec<u8>,
    flush_trailing: bool,
    expected_role: &str,
    expected_corr: &str,
    seen: &mut Vec<ProbeEvent>,
    tx: &mpsc::SyncSender<Res<ProbeEvent>>,
) -> Res<()> {
    while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
        let line: Vec<u8> = buf.drain(..=pos).collect();
        let trimmed = &line[..line.len().saturating_sub(1)];
        process_line_bytes(trimmed, expected_role, expected_corr, seen, tx)?;
    }
    if flush_trailing && !buf.is_empty() {
        let tail = std::mem::take(buf);
        process_line_bytes(&tail, expected_role, expected_corr, seen, tx)?;
    }
    Ok(())
}

fn read_stdout_loop(
    mut stdout: ChildStdout,
    expected_role: &str,
    expected_corr: &str,
    tx: &mpsc::SyncSender<Res<ProbeEvent>>,
) -> Res<Vec<ProbeEvent>> {
    let mut chunk = [0u8; 512];
    let mut acc = Vec::new();
    let mut seen = Vec::new();
    let mut total = 0usize;
    loop {
        let n = stdout
            .read(&mut chunk)
            .map_err(|_| Fail::State("probe_stdout_read_failed"))?;
        if n == 0 {
            drain_lines(&mut acc, true, expected_role, expected_corr, &mut seen, tx)?;
            return Ok(seen);
        }
        total = total.saturating_add(n);
        if total > MAX_CHILD_STDOUT_BYTES {
            return Err(Fail::State("probe_stdout_overflow"));
        }
        acc.extend_from_slice(&chunk[..n]);
        drain_lines(&mut acc, false, expected_role, expected_corr, &mut seen, tx)?;
    }
}

pub(super) struct ProbeProcess {
    child: Option<Child>,
    rx: mpsc::Receiver<Res<ProbeEvent>>,
    reader: Option<JoinHandle<Res<Vec<ProbeEvent>>>>,
    received: Vec<ProbeEvent>,
}

impl ProbeProcess {
    pub(super) fn attach(mut child: Child, expected_role: &str, expected_corr: &str) -> Res<Self> {
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Fail::State("probe_stdout_missing"));
        };
        let (tx, rx) = mpsc::sync_channel(32);
        let role = expected_role.to_owned();
        let corr = expected_corr.to_owned();
        let reader = std::thread::spawn(move || {
            let res = read_stdout_loop(stdout, &role, &corr, &tx);
            if let Err(err) = res {
                let _ = tx.send(Err(err));
                return Err(err);
            }
            res
        });
        Ok(Self {
            child: Some(child),
            rx,
            reader: Some(reader),
            received: Vec::new(),
        })
    }

    fn poll_one_event(&mut self, wanted: &str, rem: Duration) -> Res<Option<()>> {
        match self.rx.recv_timeout(rem) {
            Ok(Ok(ev)) => {
                let matched = ev.event == wanted;
                self.received.push(ev);
                Ok(matched.then_some(()))
            }
            Ok(Err(e)) => Err(e),
            Err(RecvTimeoutError::Timeout) => Err(Fail::State("probe_event_timeout")),
            Err(RecvTimeoutError::Disconnected) => Err(self.handle_premature_eof()),
        }
    }

    pub(super) fn wait_for_event(&mut self, wanted: &str, deadline: Instant) -> Res<()> {
        if self.received.iter().any(|e| e.event == wanted) {
            return Ok(());
        }
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                let _ = self.kill_and_reap();
                return Err(Fail::State("probe_event_timeout"));
            }
            match self.poll_one_event(wanted, rem) {
                Ok(Some(())) => return Ok(()),
                Ok(None) => {}
                Err(e) => {
                    let _ = self.kill_and_reap();
                    return Err(e);
                }
            }
        }
    }

    fn handle_premature_eof(&mut self) -> Fail {
        let _ = self.kill_and_reap_child_only();
        if let Some(h) = self.reader.take() {
            match h.join() {
                Ok(Err(e)) => return e,
                Err(_) => return Fail::State("probe_reader_panicked"),
                Ok(Ok(_)) => {}
            }
        }
        Fail::State("probe_eof_before_event")
    }

    pub(super) fn wait_exit_with_events(
        mut self,
        deadline: Instant,
        required_events: &[&str],
    ) -> Res<(ExitStatus, Vec<ProbeEvent>)> {
        let status = loop {
            let Some(ref mut ch) = self.child else {
                return Err(Fail::State("probe_child_missing"));
            };
            if let Some(st) = ch
                .try_wait()
                .map_err(|_| Fail::State("probe_wait_failed"))?
            {
                self.child = None;
                break st;
            }
            if Instant::now() >= deadline {
                let _ = self.kill_and_reap();
                return Err(Fail::State("probe_wait_timeout"));
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let events = self.finish_reader()?;
        verify_required_event_order(&events, required_events)?;
        Ok((status, events))
    }

    fn finish_reader(&mut self) -> Res<Vec<ProbeEvent>> {
        while let Ok(msg) = self.rx.try_recv() {
            msg?;
        }
        let Some(h) = self.reader.take() else {
            return Ok(Vec::new());
        };
        h.join().map_err(|_| Fail::State("probe_reader_panicked"))?
    }

    fn kill_and_reap_child_only(&mut self) -> Res<()> {
        if let Some(mut ch) = self.child.take() {
            let _ = ch.kill();
            ch.wait().map_err(|_| Fail::State("probe_reap_failed"))?;
        }
        Ok(())
    }

    pub(super) fn kill_and_reap(&mut self) -> Res<()> {
        let reap_res = self.kill_and_reap_child_only();
        if let Some(h) = self.reader.take() {
            let _ = h.join();
        }
        reap_res
    }
}

impl Drop for ProbeProcess {
    fn drop(&mut self) {
        let _ = self.kill_and_reap();
    }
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
    let mut child = Command::new("/usr/sbin/ip")
        .env_clear()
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
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| Fail::State("probe_spawn_failed"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&payload);
    }
    ProbeProcess::attach(child, "tcp_probe", &correlation)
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
    drop_action()?;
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
