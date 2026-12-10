//! Execute one Step for real. dns = real resolver call. http_get/http_probe =
//! real HTTPS request. No fixtures, no mocking -- that is the entire point of
//! this spike. Panics are left to bubble up; this is throwaway code.

use crate::state::Observation;
use std::net::ToSocketAddrs;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(crate) fn now_iso() -> String {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format!("{}.{:03}Z", d.as_secs(), d.subsec_millis())
}

pub fn run_dns(iteration: usize, target: &str) -> Observation {
    let lookup = format!("{target}:443");
    let raw_request = format!("resolve({target})");
    match lookup.to_socket_addrs() {
        Ok(iter) => {
            let ips: Vec<String> = iter.map(|a| a.ip().to_string()).collect();
            let ok = !ips.is_empty();
            Observation {
                iteration,
                timestamp: now_iso(),
                action: "dns".into(),
                target: target.into(),
                ok,
                body_truncated: ips.join(","),
                raw_request,
                ..Default::default()
            }
        }
        Err(e) => Observation {
            iteration,
            timestamp: now_iso(),
            action: "dns".into(),
            target: target.into(),
            ok: false,
            raw_request,
            error: Some(e.to_string()),
            ..Default::default()
        },
    }
}

/// `http_get` = full request: fetch the body too (truncated, see below).
/// `http_probe` = cheap check: HEAD only, status/headers, no body -- for
/// scanning many paths before committing to a full `http_get` on the one
/// that looks interesting.
pub async fn run_http(
    iteration: usize,
    action: &str,
    target: &str,
    path: Option<&str>,
) -> Observation {
    let p = path.unwrap_or("/");
    let url = format!("https://{target}{p}");
    let method = if action == "http_probe" {
        "HEAD"
    } else {
        "GET"
    };
    let raw_request = format!("{method} {p} HTTP/1.1\r\nHost: {target}\r\n\r\n");

    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    {
        Ok(c) => c,
        Err(e) => return err_obs(iteration, action, target, path, raw_request, e.to_string()),
    };

    let request = if action == "http_probe" {
        client.head(&url)
    } else {
        client.get(&url)
    };

    match request.send().await {
        Ok(resp) => ok_obs(iteration, action, target, path, raw_request, resp).await,
        Err(e) => err_obs(iteration, action, target, path, raw_request, e.to_string()),
    }
}

/// Build the Observation for a response that was received (any status).
/// `http_probe` never reads a body (that is the point: cheap scan).
/// `http_get` keeps a truncated body: the whole observation history is
/// re-sent to the LLM every iteration, and genai enforces a 16 KiB
/// request-entity cap.
async fn ok_obs(
    iteration: usize,
    action: &str,
    target: &str,
    path: Option<&str>,
    raw_request: String,
    resp: reqwest::Response,
) -> Observation {
    let status = resp.status().as_u16();
    let headers: Vec<(String, String)> = resp
        .headers()
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_string()))
        .collect();
    let body_truncated: String = if action == "http_probe" {
        String::new()
    } else {
        let body = resp.text().await.unwrap_or_default();
        body.chars().take(400).collect()
    };
    Observation {
        iteration,
        timestamp: now_iso(),
        action: action.into(),
        target: target.into(),
        path: path.map(Into::into),
        ok: true,
        status: Some(status),
        headers,
        body_truncated,
        raw_request,
        error: None,
    }
}

fn err_obs(
    iteration: usize,
    action: &str,
    target: &str,
    path: Option<&str>,
    raw_request: String,
    error: String,
) -> Observation {
    Observation {
        iteration,
        timestamp: now_iso(),
        action: action.into(),
        target: target.into(),
        path: path.map(Into::into),
        ok: false,
        raw_request,
        error: Some(error),
        ..Default::default()
    }
}
