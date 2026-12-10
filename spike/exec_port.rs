//! Bounded TCP port-reachability check against the one authorized target.
//! Allowlist only, same spirit as the hardcoded host scope gate: this spike
//! is not a general-purpose port scanner and refuses any other port.

use crate::exec::now_iso;
use crate::state::Observation;
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

/// Common service ports only. One step probes exactly one port.
pub const ALLOWED_PORTS: &[u16] = &[
    21, 22, 25, 53, 80, 110, 143, 443, 465, 587, 993, 995, 3306, 3389, 8080, 8443,
];

pub fn port_allowed(port: u16) -> bool {
    ALLOWED_PORTS.contains(&port)
}

pub fn run_port_probe(iteration: usize, target: &str, port: u16) -> Observation {
    let raw_request = format!("tcp_connect({target}:{port})");
    let addr = match (target, port)
        .to_socket_addrs()
        .ok()
        .and_then(|mut it| it.next())
    {
        Some(a) => a,
        None => return err_obs(iteration, target, raw_request, "no_address_resolved".into()),
    };
    match TcpStream::connect_timeout(&addr, Duration::from_secs(3)) {
        Ok(_) => Observation {
            iteration,
            timestamp: now_iso(),
            action: "port_probe".into(),
            target: target.into(),
            ok: true,
            body_truncated: format!("port {port} open"),
            raw_request,
            ..Default::default()
        },
        // The probe itself still succeeded -- a closed/filtered port is a
        // real, reportable result, not a transport failure.
        Err(e) => Observation {
            iteration,
            timestamp: now_iso(),
            action: "port_probe".into(),
            target: target.into(),
            ok: true,
            body_truncated: format!("port {port} closed_or_filtered: {e}"),
            raw_request,
            ..Default::default()
        },
    }
}

fn err_obs(iteration: usize, target: &str, raw_request: String, error: String) -> Observation {
    Observation {
        iteration,
        timestamp: now_iso(),
        action: "port_probe".into(),
        target: target.into(),
        ok: false,
        raw_request,
        error: Some(error),
        ..Default::default()
    }
}
