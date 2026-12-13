//! Deterministic fixture/lab `http_probe` adapter (ADR-013 unauthenticated HTTPS HEAD).
use crate::capability::{ActionEffect, AdmittedActionRequest, CapabilityAdapter};
use crate::m1_https::{HTTPS_METHOD_HEAD, HTTPS_PORT, valid_approved_path, valid_hostname};
use crate::{Fail, Res};
use serde_json::{Map, Value, json};

pub struct HttpProbeAdapter;

impl CapabilityAdapter for HttpProbeAdapter {
    fn capability_id(&self) -> &'static str {
        "http_probe"
    }

    fn execute(&self, req: &AdmittedActionRequest) -> Res<ActionEffect> {
        if req.custody_secret_ref().is_some() {
            return Err(Fail::Input("secret_ref_forbidden_for_capability"));
        }
        if !valid_hostname(req.target()) {
            return Err(Fail::Input("invalid_http_probe_target"));
        }
        let path = validate_probe_params(req.params())?;
        Ok(match req.target() {
            "tlsfail.example.invalid" => ActionEffect::Failed("tls_failed".to_owned()),
            "failboth.example.invalid" => ActionEffect::Failed("connection_failed".to_owned()),
            target => ActionEffect::Succeeded(json!({
                "outcome": "head_response",
                "status_code": 200,
                "port": HTTPS_PORT,
                "method": HTTPS_METHOD_HEAD,
                "approved_path": path,
                "target": target,
            })),
        })
    }
}

fn validate_probe_params(params: &Value) -> Res<&str> {
    let obj = params
        .as_object()
        .ok_or(Fail::Input("invalid_http_probe_params"))?;
    if !obj
        .keys()
        .all(|k| matches!(k.as_str(), "approved_path" | "port" | "method"))
    {
        return Err(Fail::Input("invalid_http_probe_params"));
    }
    check_optional_port_method(obj)?;
    obj.get("approved_path")
        .and_then(Value::as_str)
        .filter(|path| valid_approved_path(path))
        .ok_or(Fail::Input("invalid_http_probe_params"))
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
