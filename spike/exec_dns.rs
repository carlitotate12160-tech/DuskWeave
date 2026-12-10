//! Extra DNS record types (MX, TXT) beyond the default A-record lookup in
//! exec.rs. Uses the system resolver via hickory-resolver, so it works
//! unchanged on both Linux and Windows.

use crate::exec::now_iso;
use crate::state::Observation;
use hickory_resolver::TokioResolver;
use hickory_resolver::proto::rr::RecordType;

fn parse_record_type(record_type: &str) -> Option<RecordType> {
    match record_type.to_uppercase().as_str() {
        "MX" => Some(RecordType::MX),
        "TXT" => Some(RecordType::TXT),
        _ => None,
    }
}

pub fn record_type_supported(record_type: &str) -> bool {
    parse_record_type(record_type).is_some()
}

pub async fn run_dns_record(iteration: usize, target: &str, record_type: &str) -> Observation {
    let raw_request = format!("dns_query({target}, {record_type})");
    let Some(rtype) = parse_record_type(record_type) else {
        return err_obs(
            iteration,
            target,
            raw_request,
            format!("unsupported_record_type: {record_type}"),
        );
    };
    let resolver = match TokioResolver::builder_tokio().and_then(|b| b.build()) {
        Ok(r) => r,
        Err(e) => return err_obs(iteration, target, raw_request, e.to_string()),
    };
    match resolver.lookup(target.to_string(), rtype).await {
        Ok(lookup) => {
            let values: Vec<String> = lookup
                .answers()
                .iter()
                .map(|r| r.data.to_string())
                .collect();
            let ok = !values.is_empty();
            Observation {
                iteration,
                timestamp: now_iso(),
                action: "dns".into(),
                target: target.into(),
                ok,
                body_truncated: values.join("; ").chars().take(400).collect(),
                raw_request,
                ..Default::default()
            }
        }
        Err(e) => err_obs(iteration, target, raw_request, e.to_string()),
    }
}

fn err_obs(iteration: usize, target: &str, raw_request: String, error: String) -> Observation {
    Observation {
        iteration,
        timestamp: now_iso(),
        action: "dns".into(),
        target: target.into(),
        ok: false,
        raw_request,
        error: Some(error),
        ..Default::default()
    }
}
