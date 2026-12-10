//! Subdomain enumeration: try a small fixed wordlist of common subdomain
//! labels under the target's own domain and report which resolve. One step
//! covers the whole wordlist (bounded, deterministic), not one action per
//! guess.

use crate::exec::now_iso;
use crate::state::Observation;
use std::net::ToSocketAddrs;

const WORDLIST: &[&str] = &[
    "www", "mail", "ftp", "admin", "api", "dev", "staging", "test", "blog", "shop", "cpanel",
    "webmail", "ns1", "ns2", "smtp", "pop", "imap", "vpn", "portal", "m",
];

pub fn run_subdomain_enum(iteration: usize, target: &str) -> Observation {
    let raw_request = format!("subdomain_enum({target}, {} labels)", WORDLIST.len());
    let mut found = Vec::new();
    for label in WORDLIST {
        let candidate = format!("{label}.{target}");
        let lookup = format!("{candidate}:443");
        if let Ok(mut addrs) = lookup.to_socket_addrs()
            && let Some(addr) = addrs.next()
        {
            found.push(format!("{candidate}->{}", addr.ip()));
        }
    }
    let ok = !found.is_empty();
    Observation {
        iteration,
        timestamp: now_iso(),
        action: "subdomain_enum".into(),
        target: target.into(),
        ok,
        body_truncated: found.join(", ").chars().take(400).collect(),
        raw_request,
        ..Default::default()
    }
}
