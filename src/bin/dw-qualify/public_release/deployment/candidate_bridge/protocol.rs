//! Closed case/frame schema, size-bounded codec, correlation, and four-phase handshake transitions.

use super::super::super::descriptor::is_hex_lower;
use super::super::input::{DRes, DeployError as E};
use super::evidence::{BridgePins, ProbeCaseEvidence};
use super::namespace::validate_mnt_ns_id;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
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

pub(super) fn write_frame<W: Write>(io: &mut W, f: &ControlFrame) -> DRes<()> {
    let b = encode_frame(f)?;
    io.write_all(&b)
        .and_then(|()| io.flush())
        .map_err(|_| E::unknown("control_channel_write_failed"))
}

pub(super) fn read_frame<R: Read>(io: &mut R) -> DRes<ControlFrame> {
    let mut hdr = [0u8; 4];
    io.read_exact(&mut hdr)
        .map_err(|_| E::unknown("control_channel_read_failed"))?;
    let len = u32::from_be_bytes(hdr) as usize;
    if !(1..=MAX_CONTROL_FRAME_BYTES).contains(&len) {
        return Err(E::refused("control_frame_length_invalid"));
    }
    let mut body = vec![0u8; len];
    io.read_exact(&mut body)
        .map_err(|_| E::unknown("control_channel_read_failed"))?;
    let s = std::str::from_utf8(&body).map_err(|_| E::refused("control_frame_non_utf8"))?;
    serde_json::from_str(s).map_err(|_| E::refused("control_frame_malformed"))
}

pub(super) fn expect_channel_eof<R: Read>(io: &mut R) -> DRes<()> {
    match io.read(&mut [0u8; 1]) {
        Ok(0) => Ok(()),
        Ok(_) => Err(E::refused("control_channel_extra_frame")),
        Err(_) => Err(E::unknown("control_channel_eof_read_failed")),
    }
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

fn await_view_ready<T: Read + Write>(
    io: &mut T,
    run: &ControlFrame,
    parent_ns: &str,
    exp_sha: &str,
) -> DRes<(String, String)> {
    write_frame(io, run)?;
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
    validate_mnt_ns_id(&child_ns)?;
    let vr_ok = [vr_hdr, child_ns != parent_ns, manifest_sha == exp_sha]
        .into_iter()
        .all(|v| v);
    if !vr_ok {
        return Err(E::refused("control_view_ready_invalid"));
    }
    Ok((child_ns, manifest_sha))
}

fn send_proceed_and_await_result<T: Read + Write>(
    io: &mut T,
    op: &str,
    case: BridgeCase,
) -> DRes<(String, i32)> {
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
    expect_channel_eof(io)?;
    Ok((disposition, exit_code))
}

pub(super) fn drive_parent_handshake<T: Read + Write, F: FnMut(&str) -> DRes<()>>(
    io: &mut T,
    run: &ControlFrame,
    exp_sha: &str,
    req_bytes: usize,
    mut verify_host: F,
) -> DRes<ProbeCaseEvidence> {
    let ControlPayload::Run { parent_ns, .. } = &run.payload else {
        return Err(E::refused("control_run_frame_expected"));
    };
    let (child_ns, manifest_sha) = await_view_ready(io, run, parent_ns, exp_sha)?;
    verify_host(&child_ns)?;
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
