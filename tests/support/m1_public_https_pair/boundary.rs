//! Test-only `HttpsBoundary` transport over one single-use network-disabled Go worker pair.
#![allow(dead_code)]

use super::{PairContainer, SingleUsePair};
use duskweave::m1_effect_control::https::{HttpsBoundary, HttpsEvent};
use duskweave::m1_https::codec::{decode_payload, encode_frame};
use duskweave::m1_https::ipc::{
    HTTPS_IPC_MAX_CONTROL, HTTPS_IPC_MAX_FRAME, HttpsAck, HttpsIpcRequest, HttpsPhase,
    HttpsPhaseReady, HttpsPhaseStart, HttpsSafeResult,
};
use duskweave::{Fail, Res};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::io::{Read, Write};
use std::process::ChildStdout;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub(crate) fn dec_res<T: DeserializeOwned>(raw: &[u8], limit: usize) -> Result<T, String> {
    decode_payload(raw, limit).map_err(|e| format!("{e:?}"))
}

pub(crate) fn write_frame_res<T: Serialize>(
    w: &mut impl Write,
    p: &T,
    limit: usize,
) -> Result<usize, String> {
    let f = encode_frame(p, limit).map_err(|e| format!("{e:?}"))?;
    w.write_all(&f)
        .and_then(|()| w.flush())
        .map_err(|e| e.to_string())?;
    Ok(f.len())
}

fn read_frame_exact(
    mut r: ChildStdout,
    cap: usize,
) -> Result<(ChildStdout, [u8; 4], Vec<u8>), String> {
    let mut hdr = [0u8; 4];
    r.read_exact(&mut hdr).map_err(|e| e.to_string())?;
    let n = u32::from_be_bytes(hdr) as usize;
    if n == 0 || n > cap || n > HTTPS_IPC_MAX_FRAME {
        return Err(format!("invalid frame length: {n}"));
    }
    let mut b = vec![0u8; n];
    r.read_exact(&mut b).map_err(|e| e.to_string())?;
    Ok((r, hdr, b))
}

pub(crate) fn read_frame_raw_res(
    r: ChildStdout,
    cap: usize,
) -> Result<(ChildStdout, [u8; 4], Vec<u8>), String> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(read_frame_exact(r, cap));
    });
    rx.recv_timeout(super::CLEAN_WAIT)
        .map_err(|_| "read_frame timed out".to_string())?
}

pub(crate) fn read_eof_res(mut r: ChildStdout, lbl: &str) -> Result<Vec<u8>, String> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut b = Vec::new();
        let res = (&mut r).take(64).read_to_end(&mut b).map(|_| b);
        let _ = tx.send(res.map_err(|e| e.to_string()));
    });
    rx.recv_timeout(super::CLEAN_WAIT)
        .map_err(|_| format!("{lbl} timed out"))?
}

enum CapEvt {
    Ready(HttpsPhaseReady),
    RawResult([u8; 4], Vec<u8>),
    Err,
}

#[derive(Deserialize)]
struct KindPeek {
    kind: String,
}

pub(crate) type AfterReadyHook = Box<dyn FnMut(&HttpsIpcRequest)>;
pub(crate) type BeforeStartHook = Box<dyn FnMut(&HttpsIpcRequest, HttpsPhase, i64, bool, bool)>;

pub(crate) struct PairBoundary {
    pair: Option<SingleUsePair>,
    request: Option<HttpsIpcRequest>,
    granted_phase: Option<HttpsPhase>,
    reader: Option<(JoinHandle<()>, Receiver<()>)>,
    rx: Option<Receiver<CapEvt>>,
    closed: bool,
    on_after_ready: Option<AfterReadyHook>,
    on_before_start: Option<BeforeStartHook>,
    fail_after_start: Option<&'static str>,
    pub req_payload_bytes: usize,
    pub req_frame_bytes: usize,
    pub max_ctrl_frame_bytes: usize,
    pub last_res_payload_bytes: usize,
    pub last_res_frame_bytes: usize,
    pub ready_calls: usize,
    pub start_calls: usize,
    pub poll_calls: usize,
    pub ack_calls: usize,
    pub stop_calls: usize,
}

impl PairBoundary {
    pub(crate) fn new(pair: SingleUsePair) -> Self {
        Self {
            pair: Some(pair),
            request: None,
            granted_phase: None,
            reader: None,
            rx: None,
            closed: false,
            on_after_ready: None,
            on_before_start: None,
            fail_after_start: None,
            req_payload_bytes: 0,
            req_frame_bytes: 0,
            max_ctrl_frame_bytes: 0,
            last_res_payload_bytes: 0,
            last_res_frame_bytes: 0,
            ready_calls: 0,
            start_calls: 0,
            poll_calls: 0,
            ack_calls: 0,
            stop_calls: 0,
        }
    }

    pub(crate) fn with_after_ready(mut self, hook: impl FnMut(&HttpsIpcRequest) + 'static) -> Self {
        self.on_after_ready = Some(Box::new(hook));
        self
    }

    pub(crate) fn with_before_start(
        mut self,
        hook: impl FnMut(&HttpsIpcRequest, HttpsPhase, i64, bool, bool) + 'static,
    ) -> Self {
        self.on_before_start = Some(Box::new(hook));
        self
    }

    pub(crate) fn with_loss_after_start(mut self, tag: &'static str) -> Self {
        self.fail_after_start = Some(tag);
        self
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed
    }

    pub(crate) fn owned_pair_ids(&self) -> Option<(&str, &str)> {
        self.pair.as_ref().map(|p| {
            (
                p.capture.container_id.as_str(),
                p.exporter.container_id.as_str(),
            )
        })
    }

    fn pair_mut(&mut self) -> Res<&mut SingleUsePair> {
        self.pair.as_mut().ok_or(Fail::State("https_ipc_failure"))
    }

    fn record_ctrl(&mut self, bytes: usize) {
        self.max_ctrl_frame_bytes = self.max_ctrl_frame_bytes.max(bytes);
    }

    fn write_to_both<T: serde::Serialize>(&mut self, val: &T, limit: usize) -> Res<(usize, usize)> {
        let pair = self.pair_mut()?;
        let exp_in = pair
            .exporter
            .stdin
            .as_mut()
            .ok_or(Fail::State("https_ipc_failure"))?;
        let exp_len =
            write_frame_res(exp_in, val, limit).map_err(|_| Fail::State("https_ipc_failure"))?;
        let cap_in = pair
            .capture
            .stdin
            .as_mut()
            .ok_or(Fail::State("https_ipc_failure"))?;
        let cap_len =
            write_frame_res(cap_in, val, limit).map_err(|_| Fail::State("https_ipc_failure"))?;
        Ok((exp_len, cap_len))
    }

    fn take_pair_stdouts(&mut self) -> Res<(ChildStdout, ChildStdout)> {
        let pair = self.pair_mut()?;
        let exp = pair
            .exporter
            .stdout
            .take()
            .ok_or(Fail::State("https_ipc_failure"))?;
        let cap = pair
            .capture
            .stdout
            .take()
            .ok_or(Fail::State("https_ipc_failure"))?;
        Ok((exp, cap))
    }

    fn read_connect_ready(&mut self, q: &HttpsIpcRequest) -> Res<()> {
        let (exp_out, cap_out) = self.take_pair_stdouts()?;
        let (exp_out, exp_len, exp_rdy) = read_decode_ready(exp_out)?;
        let (cap_out, cap_len, cap_rdy) = read_decode_ready(cap_out)?;
        self.record_ctrl(exp_len.max(cap_len));
        if let Some(pair) = self.pair.as_mut() {
            pair.exporter.stdout = Some(exp_out);
            pair.capture.stdout = Some(cap_out);
        }
        if exp_rdy.matches(q, HttpsPhase::Connect) && cap_rdy.matches(q, HttpsPhase::Connect) {
            Ok(())
        } else {
            Err(Fail::State("https_ipc_failure"))
        }
    }

    fn spawn_capture_reader(&mut self) -> Res<()> {
        let cap_out = self
            .pair_mut()?
            .capture
            .stdout
            .take()
            .ok_or(Fail::State("https_ipc_failure"))?;
        let (tx, rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            read_capture_loop(cap_out, tx);
            let _ = done_tx.send(());
        });
        self.rx = Some(rx);
        self.reader = Some((handle, done_rx));
        Ok(())
    }

    fn join_reader_bounded(&mut self, wait: Duration) {
        self.rx = None;
        let Some((handle, done_rx)) = self.reader.take() else {
            return;
        };
        if done_rx.recv_timeout(wait).is_ok() || handle.is_finished() {
            let _ = handle.join();
        } else {
            self.reader = Some((handle, done_rx));
        }
    }

    fn forward_and_read_safe(&mut self, prefix: [u8; 4], payload: Vec<u8>) -> Res<HttpsSafeResult> {
        let (exp_out, _, exp_bytes) = {
            let pair = self.pair_mut()?;
            let exp_in = pair
                .exporter
                .stdin
                .as_mut()
                .ok_or(Fail::State("https_ipc_failure"))?;
            exp_in
                .write_all(&prefix)
                .and_then(|_| exp_in.write_all(&payload))
                .and_then(|_| exp_in.flush())
                .map_err(|_| Fail::State("https_ipc_failure"))?;
            let exp_out = pair
                .exporter
                .stdout
                .take()
                .ok_or(Fail::State("https_ipc_failure"))?;
            read_frame_raw_res(exp_out, HTTPS_IPC_MAX_FRAME)
                .map_err(|_| Fail::State("https_ipc_failure"))?
        };
        if let Some(pair) = self.pair.as_mut() {
            pair.exporter.stdout = Some(exp_out);
        }
        self.last_res_payload_bytes = exp_bytes.len();
        self.last_res_frame_bytes = 4 + exp_bytes.len();
        dec_res(&exp_bytes, HTTPS_IPC_MAX_FRAME).map_err(|_| Fail::State("https_ipc_failure"))
    }
}

fn read_decode_ready(out: ChildStdout) -> Res<(ChildStdout, usize, HttpsPhaseReady)> {
    let (next_out, _, raw) = read_frame_raw_res(out, HTTPS_IPC_MAX_CONTROL)
        .map_err(|_| Fail::State("https_ipc_failure"))?;
    let rdy = dec_res(&raw, HTTPS_IPC_MAX_CONTROL).map_err(|_| Fail::State("https_ipc_failure"))?;
    Ok((next_out, 4 + raw.len(), rdy))
}

fn read_capture_loop(mut cap_out: ChildStdout, tx: mpsc::Sender<CapEvt>) {
    loop {
        let Ok((next_out, pfx, raw)) = read_frame_raw_res(cap_out, HTTPS_IPC_MAX_FRAME) else {
            let _ = tx.send(CapEvt::Err);
            return;
        };
        cap_out = next_out;
        let Ok(peek) = decode_payload::<KindPeek>(&raw, HTTPS_IPC_MAX_FRAME) else {
            let _ = tx.send(CapEvt::Err);
            return;
        };
        if peek.kind == "READY" {
            let Ok(rdy) = decode_payload::<HttpsPhaseReady>(&raw, HTTPS_IPC_MAX_CONTROL) else {
                let _ = tx.send(CapEvt::Err);
                return;
            };
            if tx.send(CapEvt::Ready(rdy)).is_err() {
                return;
            }
        } else if peek.kind == "RESULT" {
            let eof_ok = read_eof_res(cap_out, "cap eof").is_ok_and(|extra| extra.is_empty());
            let evt = if eof_ok {
                CapEvt::RawResult(pfx, raw)
            } else {
                CapEvt::Err
            };
            let _ = tx.send(evt);
            return;
        } else {
            let _ = tx.send(CapEvt::Err);
            return;
        }
    }
}

impl PairBoundary {
    fn after_connect_start(&mut self) -> Res<()> {
        if self.fail_after_start.is_some() {
            if let Some(pair) = self.pair.as_mut() {
                let _ = stop_pair(pair);
            }
            return Ok(());
        }
        self.spawn_capture_reader()
    }

    fn handle_cap_event(&mut self, evt: CapEvt) -> Res<Option<HttpsEvent>> {
        match evt {
            CapEvt::Ready(rdy) => Ok(Some(HttpsEvent::Ready(rdy.phase))),
            CapEvt::RawResult(pfx, raw) => {
                let safe = self.forward_and_read_safe(pfx, raw)?;
                Ok(Some(HttpsEvent::Result(safe)))
            }
            CapEvt::Err => Err(Fail::State("https_ipc_failure")),
        }
    }

    fn write_ack(&mut self, q: &HttpsIpcRequest) -> Res<usize> {
        let pair = self.pair_mut()?;
        let exp_in = pair
            .exporter
            .stdin
            .as_mut()
            .ok_or(Fail::State("https_ipc_failure"))?;
        write_frame_res(exp_in, &HttpsAck::new(q), HTTPS_IPC_MAX_CONTROL)
            .map_err(|_| Fail::State("https_ipc_failure"))
    }
}

struct PairFinish {
    disposed: bool,
    protocol_ok: Res<()>,
}

fn finish_pair_containers(pair: &mut SingleUsePair) -> PairFinish {
    let cap = pair.capture.finish_and_remove();
    let exp = pair.exporter.finish_and_remove();
    let disposed = pair.capture.is_cleaned() && pair.exporter.is_cleaned();
    let protocol_ok = match (cap, exp) {
        (Ok(c), Ok(e)) if c.exit.success() && e.exit.success() => Ok(()),
        _ => Err(Fail::State("https_ipc_failure")),
    };
    PairFinish {
        disposed,
        protocol_ok,
    }
}

impl HttpsBoundary for PairBoundary {
    fn ready_connect(&mut self, q: &HttpsIpcRequest) -> Res<()> {
        self.ready_calls += 1;
        if self.request.is_some() || self.closed {
            return Err(Fail::State("live_effect_already_charged"));
        }
        let (exp_len, cap_len) = self.write_to_both(q, HTTPS_IPC_MAX_FRAME)?;
        assert_eq!(exp_len, cap_len);
        self.req_frame_bytes = exp_len;
        self.req_payload_bytes = exp_len - 4;
        self.read_connect_ready(q)?;
        self.request = Some(q.clone());
        if let Some(hook) = self.on_after_ready.as_mut() {
            hook(q);
        }
        Ok(())
    }

    fn start_phase(
        &mut self,
        q: &HttpsIpcRequest,
        phase: HttpsPhase,
        deadline_at_ms: i64,
    ) -> Res<()> {
        self.start_calls += 1;
        let (cap_alive, exp_alive) = {
            let pair = self.pair_mut()?;
            (pair.capture.is_running(), pair.exporter.is_running())
        };
        if let Some(hook) = self.on_before_start.as_mut() {
            hook(q, phase, deadline_at_ms, cap_alive, exp_alive);
        }
        let start = HttpsPhaseStart::new(q, phase, deadline_at_ms);
        let (exp_len, _) = self.write_to_both(&start, HTTPS_IPC_MAX_CONTROL)?;
        self.record_ctrl(exp_len);
        self.granted_phase = Some(phase);
        if phase == HttpsPhase::Connect {
            self.after_connect_start()?;
        }
        Ok(())
    }

    fn poll(&mut self) -> Res<Option<HttpsEvent>> {
        self.poll_calls += 1;
        if let Some(tag) = self.fail_after_start {
            return Err(Fail::State(tag));
        }
        let rx = self.rx.as_ref().ok_or(Fail::State("https_ipc_failure"))?;
        match rx.try_recv() {
            Ok(evt) => self.handle_cap_event(evt),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(Fail::State("https_ipc_failure")),
        }
    }

    fn renew(&mut self, _q: &HttpsIpcRequest, _deadline_at_ms: i64) -> Res<()> {
        Ok(())
    }

    fn acknowledge(&mut self, q: &HttpsIpcRequest) -> Res<bool> {
        self.ack_calls += 1;
        let ack_len = self.write_ack(q)?;
        self.record_ctrl(ack_len);
        self.rx = None;
        let pair = self.pair_mut()?;
        let outcome = finish_pair_containers(pair);
        if outcome.disposed {
            self.pair = None;
            self.closed = true;
            self.join_reader_bounded(super::CLEAN_WAIT);
        } else {
            self.join_reader_bounded(Duration::ZERO);
        }
        outcome.protocol_ok?;
        Ok(outcome.disposed)
    }

    fn stop(&mut self) -> Res<bool> {
        self.stop_calls += 1;
        self.rx = None;
        let disposed = match self.pair.as_mut() {
            Some(pair) => stop_pair(pair),
            None => self.closed,
        };
        if disposed {
            self.pair = None;
            self.closed = true;
            self.join_reader_bounded(super::CLEAN_WAIT);
        } else {
            self.join_reader_bounded(Duration::ZERO);
        }
        Ok(disposed)
    }
}

fn stop_pair(pair: &mut SingleUsePair) -> bool {
    let c = PairContainer::kill_and_remove(&mut pair.capture);
    let e = PairContainer::kill_and_remove(&mut pair.exporter);
    c && e
}

impl Drop for PairBoundary {
    fn drop(&mut self) {
        if !self.closed {
            let _ = self.stop();
        }
        self.join_reader_bounded(Duration::from_millis(50));
    }
}
