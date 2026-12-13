//! Single deterministic Execution Broker door (`Broker::dispatch`) and sealed request token.
use super::{
    ActionEffect, BrokerStore, CapabilityAdapter, CapabilityRegistry, ExecutionMode,
    RawActionRequest, ReserveOutcome, RunState, RunStatus,
};
use crate::m1_https::valid_hostname;
use crate::{Fail, Res};
use serde_json::{Value, json};
use uuid::Uuid;

const MAX_JSON_BYTES: usize = 16 * 1024;
const MAX_JSON_DEPTH: usize = 8;

/// Constructible ONLY inside this module after deterministic pre-contact gates pass.
#[derive(Debug, Clone)]
pub struct AdmittedActionRequest {
    request_id: Uuid,
    run_id: Uuid,
    capability_id: &'static str,
    target: String,
    params: Value,
    custody_secret_ref: Option<String>,
    idempotency_key: String,
}

impl AdmittedActionRequest {
    pub fn request_id(&self) -> Uuid {
        self.request_id
    }

    pub fn run_id(&self) -> Uuid {
        self.run_id
    }

    pub fn capability_id(&self) -> &'static str {
        self.capability_id
    }

    pub fn target(&self) -> &str {
        &self.target
    }

    pub fn params(&self) -> &Value {
        &self.params
    }

    pub fn custody_secret_ref(&self) -> Option<&str> {
        self.custody_secret_ref.as_deref()
    }

    pub fn idempotency_key(&self) -> &str {
        &self.idempotency_key
    }
}

pub struct Broker {
    registry: CapabilityRegistry,
}

impl Broker {
    pub fn new(registry: CapabilityRegistry) -> Self {
        Self { registry }
    }

    /// Execute one bounded capability request through pre-gate validation, deterministic gates,
    /// durable reservation, adapter execution, and atomic effect+event persistence.
    pub fn dispatch(
        &self,
        store: &mut dyn BrokerStore,
        run_state: &mut RunState,
        raw: RawActionRequest,
    ) -> Res<ActionEffect> {
        validate_raw_request(&raw, run_state)?;
        let target = canonicalize_target(&raw.target);
        let adapter = match evaluate_gates(&self.registry, run_state, &raw, &target) {
            Ok(adapter) => adapter,
            Err((kind, reason)) => return record_refusal(store, &raw, &target, kind, reason),
        };
        let admitted = admit_request(adapter.capability_id(), raw, target);
        let refusal_payload = refusal_event_payload(
            admitted.request_id(),
            admitted.capability_id(),
            admitted.target(),
            None,
        );
        match store.reserve_admitted_request(&admitted, &refusal_payload)? {
            ReserveOutcome::Refused(reason) => Ok(ActionEffect::Refused(reason.to_owned())),
            ReserveOutcome::Admitted { steps_used } => {
                run_state.steps_used = steps_used;
                execute_and_record(store, adapter, &admitted)
            }
        }
    }
}

fn validate_raw_request(raw: &RawActionRequest, run_state: &RunState) -> Res<()> {
    if has_missing_required_fields(raw) {
        return Err(Fail::Input("invalid_action_request"));
    }
    if raw.run_id != run_state.run_id {
        return Err(Fail::Input("run_id_mismatch"));
    }
    if let Some(secret_ref) = raw.custody_secret_ref.as_deref()
        && !valid_custody_ref(secret_ref)
    {
        return Err(Fail::Input("invalid_custody_secret_ref"));
    }
    validate_bounded_json(&raw.params).map_err(|_| Fail::Input("invalid_action_request"))
}

fn has_missing_required_fields(raw: &RawActionRequest) -> bool {
    raw.request_id.is_nil()
        || raw.run_id.is_nil()
        || raw.idempotency_key.trim().is_empty()
        || raw.capability_id.trim().is_empty()
}

fn valid_custody_ref(raw: &str) -> bool {
    let Some(rest) = raw.strip_prefix("custody:") else {
        return false;
    };
    let Ok(id) = Uuid::parse_str(rest) else {
        return false;
    };
    !id.is_nil() && rest == id.hyphenated().to_string()
}

pub(crate) fn canonicalize_target(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    lower.strip_suffix('.').unwrap_or(&lower).to_owned()
}

fn evaluate_gates<'a>(
    registry: &'a CapabilityRegistry,
    run_state: &RunState,
    raw: &RawActionRequest,
    canonical_target: &str,
) -> Result<&'a dyn CapabilityAdapter, (&'static str, &'static str)> {
    let Some(adapter) = registry.get(&raw.capability_id) else {
        return Err(("REQUEST", "unknown_capability"));
    };
    if let Err(reason) =
        check_scope_mode_window(adapter.capability_id(), run_state, raw, canonical_target)
    {
        return Err(("GATE", reason));
    }
    if let Err(reason) = check_budget_and_stop(run_state) {
        return Err(("GATE", reason));
    }
    Ok(adapter)
}

fn check_scope_mode_window(
    cap_id: &str,
    run_state: &RunState,
    raw: &RawActionRequest,
    canonical_target: &str,
) -> Result<(), &'static str> {
    check_run_mode_and_status(run_state)?;
    check_target_scope(run_state, raw, canonical_target)?;
    check_window_and_secret(cap_id, run_state, raw)
}

fn check_run_mode_and_status(run_state: &RunState) -> Result<(), &'static str> {
    if !matches!(
        run_state.execution_mode,
        ExecutionMode::Fixture | ExecutionMode::Lab
    ) {
        return Err("live_mode_forbidden");
    }
    if run_state.status != RunStatus::Active {
        return Err("run_not_active");
    }
    Ok(())
}

fn check_target_scope(
    run_state: &RunState,
    raw: &RawActionRequest,
    canonical_target: &str,
) -> Result<(), &'static str> {
    if has_target_override(&raw.params) {
        return Err("target_override_forbidden");
    }
    if !valid_hostname(canonical_target) || !in_allowlist(canonical_target, &run_state.allowlist) {
        return Err("target_out_of_scope");
    }
    Ok(())
}

fn check_window_and_secret(
    cap_id: &str,
    run_state: &RunState,
    raw: &RawActionRequest,
) -> Result<(), &'static str> {
    if run_state.now_epoch_secs < run_state.window_starts_at
        || run_state.now_epoch_secs >= run_state.window_ends_at
    {
        return Err("execution_window_inactive");
    }
    if cap_id == "http_probe" && raw.custody_secret_ref.is_some() {
        return Err("secret_ref_forbidden_for_capability");
    }
    Ok(())
}

fn check_budget_and_stop(run_state: &RunState) -> Result<(), &'static str> {
    if run_state.budget_steps <= 0
        || run_state.steps_used < 0
        || run_state.steps_used >= run_state.budget_steps
    {
        return Err("budget_exhausted");
    }
    if run_state.stop_signal {
        return Err("stop_signal_active");
    }
    Ok(())
}

fn has_target_override(val: &Value) -> bool {
    match val {
        Value::Object(map) => {
            map.keys()
                .any(|k| matches!(k.as_str(), "hostname" | "host" | "url"))
                || map.values().any(has_target_override)
        }
        Value::Array(items) => items.iter().any(has_target_override),
        _ => false,
    }
}

fn in_allowlist(canonical_target: &str, allowlist: &[String]) -> bool {
    allowlist
        .iter()
        .any(|entry| canonicalize_target(entry) == canonical_target)
}

fn admit_request(
    capability_id: &'static str,
    raw: RawActionRequest,
    target: String,
) -> AdmittedActionRequest {
    AdmittedActionRequest {
        request_id: raw.request_id,
        run_id: raw.run_id,
        capability_id,
        target,
        params: raw.params,
        custody_secret_ref: raw.custody_secret_ref,
        idempotency_key: raw.idempotency_key,
    }
}

fn refusal_event_payload(
    request_id: Uuid,
    capability_id: &str,
    target: &str,
    refused_reason: Option<&str>,
) -> Value {
    let mut obj = json!({
        "request_id": request_id,
        "capability_id": capability_id,
        "target": target,
        "admitted": false,
        "dispatch_granted": false,
    });
    if let (Some(map), Some(reason)) = (obj.as_object_mut(), refused_reason) {
        map.insert(
            "refused_reason".to_owned(),
            Value::String(reason.to_owned()),
        );
    }
    obj
}

fn record_refusal(
    store: &mut dyn BrokerStore,
    raw: &RawActionRequest,
    target: &str,
    kind: &str,
    reason: &str,
) -> Res<ActionEffect> {
    let payload = refusal_event_payload(raw.request_id, &raw.capability_id, target, Some(reason));
    validate_bounded_json(&payload)?;
    store.record_refused_request(raw, target, reason, kind, &payload)?;
    Ok(ActionEffect::Refused(reason.to_owned()))
}

fn execute_and_record(
    store: &mut dyn BrokerStore,
    adapter: &dyn CapabilityAdapter,
    admitted: &AdmittedActionRequest,
) -> Res<ActionEffect> {
    let (effect, detail) = project_adapter_result(adapter.execute(admitted))?;
    let effect_id = Uuid::new_v4();
    let payload = json!({
        "request_id": admitted.request_id(),
        "effect_id": effect_id,
        "capability_id": admitted.capability_id(),
        "target": admitted.target(),
        "effect_status": effect_status_str(&effect),
        "dispatch_granted": false,
    });
    validate_bounded_json(&detail)?;
    validate_bounded_json(&payload)?;
    store.record_effect_and_event(admitted, effect_id, &effect, &detail, &payload)?;
    Ok(effect)
}

fn project_adapter_result(res: Res<ActionEffect>) -> Res<(ActionEffect, Value)> {
    match res {
        Ok(ActionEffect::Refused(_)) => Err(Fail::State("adapter_unexpected_refusal")),
        Ok(ActionEffect::Succeeded(detail)) => {
            Ok((ActionEffect::Succeeded(detail.clone()), detail))
        }
        Ok(ActionEffect::Failed(msg)) => {
            let detail = json!({ "error": msg });
            Ok((ActionEffect::Failed(msg), detail))
        }
        Ok(other) => Ok((other, json!({}))),
        Err(Fail::Input(code)) => Ok((
            ActionEffect::Failed("adapter_input_rejected".to_owned()),
            json!({ "error_class": "input_rejected", "code": code }),
        )),
        Err(err) => Ok((
            ActionEffect::Unknown,
            json!({ "error_class": fail_class(&err) }),
        )),
    }
}

fn fail_class(err: &Fail) -> &'static str {
    match err {
        Fail::Input(_) => "input",
        Fail::Conflict(_) => "conflict",
        Fail::State(_) => "state",
        Fail::Unresolved(_) => "unresolved",
        Fail::Store(_) => "store",
        Fail::Config(_) => "config",
    }
}

pub(crate) fn effect_status_str(effect: &ActionEffect) -> &'static str {
    match effect {
        ActionEffect::Succeeded(_) => "succeeded",
        ActionEffect::Failed(_) => "failed",
        ActionEffect::Unknown => "unknown",
        ActionEffect::Refused(_) => "refused",
        ActionEffect::Stopped => "stopped",
        ActionEffect::Timeout => "timeout",
    }
}

fn validate_bounded_json(val: &Value) -> Res<()> {
    if json_depth(val, 1) > MAX_JSON_DEPTH {
        return Err(Fail::State("json_depth_exceeded"));
    }
    let bytes = serde_json::to_vec(val).map_err(|_| Fail::State("json_encode_failed"))?;
    if bytes.len() > MAX_JSON_BYTES {
        return Err(Fail::State("json_size_exceeded"));
    }
    Ok(())
}

fn json_depth(val: &Value, depth: usize) -> usize {
    match val {
        Value::Array(items) => items
            .iter()
            .map(|item| json_depth(item, depth + 1))
            .max()
            .unwrap_or(depth),
        Value::Object(map) => map
            .values()
            .map(|item| json_depth(item, depth + 1))
            .max()
            .unwrap_or(depth),
        _ => depth,
    }
}
