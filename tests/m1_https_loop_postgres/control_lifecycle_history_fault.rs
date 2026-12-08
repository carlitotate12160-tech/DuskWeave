#[path = "../support/database_wait_proxy.rs"]
mod proxy;

use crate::{run_support, terrain::terrain_support};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Output, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(super) struct TempFile(pub(super) PathBuf);
impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(super) fn write_json(tag: &str, value: &Value) -> TempFile {
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let p = std::env::temp_dir().join(format!("dw-hl-ctrl-{tag}-{}-{ns}.json", std::process::id()));
    fs::write(&p, serde_json::to_vec(value).unwrap()).unwrap();
    TempFile(p)
}

pub(super) fn parse_receipt(out: &Output) -> (bool, Value) {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let rec = stdout
        .lines()
        .find(|l| l.starts_with('{'))
        .and_then(|l| serde_json::from_str::<Value>(l).ok())
        .unwrap_or_else(
            || json!({"stdout": stdout.trim(), "stderr": String::from_utf8_lossy(&out.stderr).trim()}),
        );
    (out.status.success(), rec)
}

pub(super) struct HistoryFaultWriter {
    relay: Option<proxy::Relay>,
    child: Option<Child>,
    _input: TempFile,
}

impl HistoryFaultWriter {
    pub(super) fn start_and_observe(root: &Path, req: &Value) -> Self {
        let input = write_json("hist-fault", req);
        let target = "127.0.0.1:5432".parse().unwrap();
        let needle = b"SELECT trajectory.record_terrain_history";
        let relay = proxy::Relay::start(target, needle);
        let routed = terrain_support::through_dsn("DW_TRAJECTORY_DATABASE_URL", relay.port());
        let p = input.0.to_str().unwrap();
        let child = run_support::command()
            .env("DW_M1_RUN_CONTROL_ROOT", root)
            .env("DW_TRAJECTORY_DATABASE_URL", &routed)
            .env_remove("DW_TRAJECTORY_DATABASE_URL_FILE")
            .args(["m1-terrain-record", "--input", p, "--operation", "new"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let writer = Self {
            relay: Some(relay),
            child: Some(child),
            _input: input,
        };
        let observed = writer
            .relay
            .as_ref()
            .is_some_and(|r| r.observed(Duration::from_secs(10)));
        assert!(
            observed,
            "trajectory relay did not observe record_terrain_history"
        );
        writer
    }

    pub(super) fn close_relay_and_finish(mut self) -> (bool, Value) {
        drop(self.relay.take());
        let out = self.child.take().unwrap().wait_with_output().unwrap();
        parse_receipt(&out)
    }
}

impl Drop for HistoryFaultWriter {
    fn drop(&mut self) {
        drop(self.relay.take());
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
