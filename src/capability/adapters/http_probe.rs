//! Deterministic fixture/lab `http_probe` adapter (ADR-013 unauthenticated HTTPS HEAD).
use crate::capability::{ActionEffect, AdmittedActionRequest, CapabilityAdapter};
use crate::m1_https::{
    HTTPS_METHOD_HEAD, HTTPS_PORT, HttpsOutcomeKind, valid_approved_path, valid_hostname,
};
use crate::{Fail, Res};
use serde_json::{Map, Value, json};
use std::net::Ipv4Addr;

pub struct HttpProbeAdapter;

impl CapabilityAdapter for HttpProbeAdapter {
    fn capability_id(&self) -> &'static str {
        "http_probe"
    }

    fn validate_params(&self, params: &Value) -> Res<()> {
        validate_probe_params(params).map(|_| ())
    }

    fn execute(&self, req: &AdmittedActionRequest) -> Res<ActionEffect> {
        if req.custody_secret_ref().is_some() {
            return Err(Fail::Input("secret_ref_forbidden_for_capability"));
        }
        if !valid_hostname(req.target()) {
            return Err(Fail::Input("invalid_http_probe_target"));
        }
        let (path, ipv4) = validate_probe_params(req.params())?;
        Ok(fixture_head_effect(req.target(), ipv4, path))
    }
}

/// Deterministic fixture/lab outcome for one `(hostname, endpoint)` pair; the fixture loop
/// derives its delivery history from this single result.
fn fixture_head_effect(target: &str, ipv4: &str, path: &str) -> ActionEffect {
    match (target, ipv4) {
        ("tlsfail.example.invalid", "198.51.100.10") => {
            ActionEffect::Failed("tls_failed".to_owned())
        }
        ("failboth.example.invalid", _) | (_, "198.51.100.10") => {
            ActionEffect::Failed("connection_failed".to_owned())
        }
        _ => ActionEffect::Succeeded(json!({
            "outcome": "head_response",
            "status_code": 200,
            "port": HTTPS_PORT,
            "method": HTTPS_METHOD_HEAD,
            "approved_path": path,
            "target": target,
        })),
    }
}

/// Decode a probe effect into `(outcome, status, limitation)`; `None` is not a HEAD outcome.
pub fn head_outcome(
    effect: &ActionEffect,
) -> Option<(HttpsOutcomeKind, Option<u16>, &'static str)> {
    match effect {
        ActionEffect::Succeeded(detail) => Some((
            HttpsOutcomeKind::HeadResponse,
            Some(u16::try_from(detail["status_code"].as_u64()?).ok()?),
            "head_response_does_not_prove_access_or_objective_completion",
        )),
        ActionEffect::Failed(code) => endpoint_failure(code),
        _ => None,
    }
}

fn endpoint_failure(code: &str) -> Option<(HttpsOutcomeKind, Option<u16>, &'static str)> {
    match code {
        "tls_failed" => Some((
            HttpsOutcomeKind::TlsFailed,
            None,
            "single_endpoint_tls_failed_not_whole_host",
        )),
        "connection_failed" => Some((
            HttpsOutcomeKind::ConnectionFailed,
            None,
            "single_endpoint_connection_failed_not_whole_host",
        )),
        _ => None,
    }
}

fn validate_probe_params(params: &Value) -> Res<(&str, &str)> {
    let obj = params
        .as_object()
        .ok_or(Fail::Input("invalid_http_probe_params"))?;
    if !obj
        .keys()
        .all(|k| matches!(k.as_str(), "approved_path" | "ipv4" | "port" | "method"))
    {
        return Err(Fail::Input("invalid_http_probe_params"));
    }
    check_optional_port_method(obj)?;
    let ipv4 = obj
        .get("ipv4")
        .and_then(Value::as_str)
        .filter(|ip| ip.parse::<Ipv4Addr>().is_ok())
        .ok_or(Fail::Input("invalid_http_probe_params"))?;
    let path = obj
        .get("approved_path")
        .and_then(Value::as_str)
        .filter(|path| valid_approved_path(path) && is_plain_path(path))
        .ok_or(Fail::Input("invalid_http_probe_params"))?;
    Ok((path, ipv4))
}

/// ADR-013: visible ASCII only, with no query or fragment.
fn is_plain_path(path: &str) -> bool {
    path.bytes()
        .all(|b| b.is_ascii_graphic() && b != b'?' && b != b'#')
}

fn check_optional_port_method(obj: &Map<String, Value>) -> Res<()> {
    if let Some(port) = obj.get("port")
        && port.as_u64() != Some(u64::from(HTTPS_PORT))
    {
        return Err(Fail::Input("invalid_http_probe_params"));
    }
    if let Some(method) = obj.get("method")
        && method.as_str() != Some(HTTPS_METHOD_HEAD)
    {
        return Err(Fail::Input("invalid_http_probe_params"));
    }
    Ok(())
}
