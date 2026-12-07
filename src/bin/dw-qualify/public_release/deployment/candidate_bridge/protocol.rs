//! Closed case/frame schema, size-bounded codec, correlation, and absolute-deadline handshake.

use super::super::super::descriptor::is_hex_lower;
use super::super::input::{DRes, DeployError as E};
use super::evidence::{BridgePins, ProbeCaseEvidence};
use super::namespace::validate_mnt_ns_id;
use serde::{Deserialize, Serialize};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(super) const BRIDGE_CONTROL_VERSION: &str = "dw_candidate_bridge_ctrl_v1";
pub(super) const MAX_CONTROL_FRAME_BYTES: usize = 8_192;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub(super) enum BridgeCase {
    #[serde(rename = "positive_candidate_view")]
    Positive,
    #[serde(rename = "negative_manifest_copy")]
    Negative,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct ControlFrame {
    pub version: String,
    pub operation_id: String,
    pub case: BridgeCase,
    pub payload: ControlPayload,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(
    tag = "phase",
    rename_all = "SCREAMING_SNAKE_CASE",
    deny_unknown_fields
)]
pub(super) enum ControlPayload {
    Run {
        prep_sha: String,
        bridge_pins: BridgePins,
        parent_ns: String,
    },
    NamespaceReady {
        child_ns: String,
    },
    NamespaceAck {
        child_ns: String,
    },
    ViewReady {
        child_ns: String,
        manifest_sha: String,
        ro: bool,
        private: bool,
    },
    Proceed {
        host_unchanged: bool,
    },
    Result {
        disposition: String,
        exit_code: i32,
        pid: u32,
        ticks: u64,
    },
}

impl ControlFrame {
    pub(super) fn new(op: &str, case: BridgeCase, payload: ControlPayload) -> Self {
        Self {
            version: BRIDGE_CONTROL_VERSION.into(),
            operation_id: op.into(),
            case,
            payload,
        }
    }

    pub(super) fn ok_for(&self, op: &str, c: BridgeCase) -> bool {
        (self.version.as_str(), self.operation_id.as_str(), self.case)
            == (BRIDGE_CONTROL_VERSION, op, c)
    }
}

pub(super) struct DeadlineSocket<'a> {
    stream: &'a mut UnixStream,
    deadline: Instant,
}

fn classify_sock_err(err: &std::io::Error, tag: &str) -> DRes<bool> {
    match err.kind() {
        ErrorKind::Interrupted => Ok(true),
        ErrorKind::WouldBlock | ErrorKind::TimedOut => Err(E::unknown("control_channel_timeout")),
        _ => Err(E::unknown(tag)),
    }
}

impl<'a> DeadlineSocket<'a> {
    pub(super) fn new(stream: &'a mut UnixStream, deadline: Instant) -> Self {
        Self { stream, deadline }
    }

    pub(super) fn check_deadline(&self) -> DRes<Duration> {
        let rem = self.deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(E::unknown("control_channel_timeout"));
        }
        Ok(rem)
    }

    fn set_rd_to(&self) -> DRes<()> {
        let rem = self.check_deadline()?;
        self.stream
            .set_read_timeout(Some(rem))
            .map_err(|_| E::unknown("control_socket_timeout_failed"))
    }

    fn set_wr_to(&self) -> DRes<()> {
        let rem = self.check_deadline()?;
        self.stream
            .set_write_timeout(Some(rem))
            .map_err(|_| E::unknown("control_socket_timeout_failed"))
    }

    fn read_chunk(&mut self, buf: &mut [u8]) -> DRes<usize> {
        self.set_rd_to()?;
        match self.stream.read(buf) {
            Ok(0) => Err(E::unknown("control_channel_read_failed")),
            Ok(n) => Ok(n),
            Err(e) => {
                classify_sock_err(&e, "control_channel_read_failed")?;
                Ok(0)
            }
        }
    }

    fn read_exact_bounded(&mut self, buf: &mut [u8]) -> DRes<()> {
        let mut off = 0;
        while off < buf.len() {
            off += self.read_chunk(&mut buf[off..])?;
        }
        self.check_deadline()?;
        Ok(())
    }

    fn write_chunk(&mut self, buf: &[u8]) -> DRes<usize> {
        self.set_wr_to()?;
        match self.stream.write(buf) {
            Ok(0) => Err(E::unknown("control_channel_write_failed")),
            Ok(n) => Ok(n),
            Err(e) => {
                classify_sock_err(&e, "control_channel_write_failed")?;
                Ok(0)
            }
        }
    }

    fn flush_bounded(&mut self) -> DRes<()> {
        loop {
            self.set_wr_to()?;
            match self.stream.flush() {
                Ok(()) => {
                    self.check_deadline()?;
                    return Ok(());
                }
                Err(e) => {
                    classify_sock_err(&e, "control_channel_write_failed")?;
                }
            }
        }
    }

    fn write_all_bounded(&mut self, buf: &[u8]) -> DRes<()> {
        let mut off = 0;
        while off < buf.len() {
            off += self.write_chunk(&buf[off..])?;
        }
        self.flush_bounded()
    }

    fn poll_eof_once(&mut self) -> DRes<bool> {
        self.set_rd_to()?;
        match self.stream.read(&mut [0u8; 1]) {
            Ok(0) => Ok(true),
            Ok(_) => Err(E::refused("control_channel_extra_frame")),
            Err(e) => {
                classify_sock_err(&e, "control_channel_eof_read_failed")?;
                Ok(false)
            }
        }
    }

    pub(super) fn expect_eof(&mut self) -> DRes<()> {
        while !self.poll_eof_once()? {}
        self.check_deadline()?;
        Ok(())
    }
}

pub(super) fn encode_frame(f: &ControlFrame) -> DRes<Vec<u8>> {
    let b = serde_json::to_vec(f).map_err(|_| E::unknown("control_frame_serialize_failed"))?;
    let bad = b.is_empty() || b.len() > MAX_CONTROL_FRAME_BYTES || std::str::from_utf8(&b).is_err();
    if bad {
        return Err(E::refused("control_frame_exceeds_limit"));
    }
    let mut out = Vec::with_capacity(4 + b.len());
    out.extend_from_slice(&(b.len() as u32).to_be_bytes());
    out.extend_from_slice(&b);
    Ok(out)
}

pub(super) fn write_frame(io: &mut DeadlineSocket<'_>, f: &ControlFrame) -> DRes<()> {
    let b = encode_frame(f)?;
    io.write_all_bounded(&b)
}

pub(super) fn read_frame(io: &mut DeadlineSocket<'_>) -> DRes<ControlFrame> {
    let mut hdr = [0u8; 4];
    io.read_exact_bounded(&mut hdr)?;
    let len = u32::from_be_bytes(hdr) as usize;
    if !(1..=MAX_CONTROL_FRAME_BYTES).contains(&len) {
        return Err(E::refused("control_frame_length_invalid"));
    }
    let mut body = vec![0u8; len];
    io.read_exact_bounded(&mut body)?;
    let s = std::str::from_utf8(&body).map_err(|_| E::refused("control_frame_non_utf8"))?;
    serde_json::from_str(s).map_err(|_| E::refused("control_frame_malformed"))
}

pub(super) fn validate_child_run(f: ControlFrame) -> DRes<(String, BridgeCase, String, String)> {
    let ControlPayload::Run {
        prep_sha,
        bridge_pins: bp,
        parent_ns,
    } = f.payload
    else {
        return Err(E::refused("child_expected_run_frame"));
    };
    let op_ok = Uuid::parse_str(&f.operation_id)
        .ok()
        .is_some_and(|u| !u.is_nil() && u.to_string() == f.operation_id);
    let ok = [
        f.version == BRIDGE_CONTROL_VERSION,
        op_ok,
        is_hex_lower(&prep_sha, 64),
        is_hex_lower(&bp.commit, 40),
        is_hex_lower(&bp.tree, 40),
        is_hex_lower(&bp.sha256, 64),
        bp.commit != bp.tree,
    ]
    .into_iter()
    .all(|v| v);
    if !ok {
        return Err(E::refused("child_run_frame_invalid"));
    }
    Ok((
        f.operation_id,
        f.case,
        prep_sha,
        validate_mnt_ns_id(&parent_ns)?,
    ))
}

fn await_namespace_ready(
    io: &mut DeadlineSocket<'_>,
    run: &ControlFrame,
    parent_ns: &str,
) -> DRes<String> {
    write_frame(io, run)?;
    let nr = read_frame(io)?;
    let hdr_ok = nr.ok_for(&run.operation_id, run.case);
    let ControlPayload::NamespaceReady { child_ns } = nr.payload else {
        return Err(E::refused("control_namespace_ready_invalid"));
    };
    validate_mnt_ns_id(&child_ns)?;
    let ok = [hdr_ok, child_ns != parent_ns].into_iter().all(|v| v);
    ok.then_some(child_ns)
        .ok_or_else(|| E::refused("control_namespace_ready_invalid"))
}

fn send_ack_and_await_view_ready(
    io: &mut DeadlineSocket<'_>,
    run: &ControlFrame,
    ack_ns: &str,
    exp_sha: &str,
) -> DRes<String> {
    io.check_deadline()?;
    let ack = ControlFrame::new(
        &run.operation_id,
        run.case,
        ControlPayload::NamespaceAck {
            child_ns: ack_ns.to_owned(),
        },
    );
    write_frame(io, &ack)?;
    let vr = read_frame(io)?;
    let vr_hdr = vr.ok_for(&run.operation_id, run.case);
    let ControlPayload::ViewReady {
        child_ns,
        manifest_sha,
        ro: true,
        private: true,
    } = vr.payload
    else {
        return Err(E::refused("control_view_ready_invalid"));
    };
    let vr_ok = [vr_hdr, child_ns == ack_ns, manifest_sha == exp_sha]
        .into_iter()
        .all(|v| v);
    vr_ok
        .then_some(manifest_sha)
        .ok_or_else(|| E::refused("control_view_ready_invalid"))
}

fn send_proceed_and_await_result(
    io: &mut DeadlineSocket<'_>,
    op: &str,
    case: BridgeCase,
) -> DRes<(String, i32)> {
    io.check_deadline()?;
    let go = ControlFrame::new(
        op,
        case,
        ControlPayload::Proceed {
            host_unchanged: true,
        },
    );
    write_frame(io, &go)?;
    let res = read_frame(io)?;
    let res_hdr = res.ok_for(op, case);
    let ControlPayload::Result {
        disposition,
        exit_code,
        ..
    } = res.payload
    else {
        return Err(E::refused("control_expected_result"));
    };
    if !res_hdr {
        return Err(E::refused("control_result_correlation_mismatch"));
    }
    io.expect_eof()?;
    Ok((disposition, exit_code))
}

pub(super) fn drive_parent_handshake(
    io: &mut DeadlineSocket<'_>,
    run: &ControlFrame,
    exp_sha: &str,
    req_bytes: usize,
    mut on_ns_ready: impl FnMut(&str) -> DRes<()>,
    mut on_view_ready: impl FnMut(&str) -> DRes<()>,
) -> DRes<ProbeCaseEvidence> {
    let ControlPayload::Run { parent_ns, .. } = &run.payload else {
        return Err(E::refused("control_run_frame_expected"));
    };
    let child_ns = await_namespace_ready(io, run, parent_ns)?;
    on_ns_ready(&child_ns)?;
    let manifest_sha = send_ack_and_await_view_ready(io, run, &child_ns, exp_sha)?;
    on_view_ready(&child_ns)?;
    let (disposition, exit_code) = send_proceed_and_await_result(io, &run.operation_id, run.case)?;
    Ok(ProbeCaseEvidence {
        disposition,
        exit_code,
        child_mnt_ns: Some(child_ns),
        viewed_manifest_sha256: manifest_sha,
        request_bytes: req_bytes,
        isolated_private_ro_verified: true,
    })
}

#[cfg(test)]
#[path = "../../../../../../tests/dw_qualify/candidate_bridge/protocol.rs"]
mod tests;
