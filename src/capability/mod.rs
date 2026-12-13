//! Generic Execution Broker contracts, traits, and safe-Rust ephemeral secret holder.
pub mod adapters;
pub mod broker_dispatch;
pub mod registry;

pub use broker_dispatch::{AdmittedActionRequest, Broker};
pub use registry::CapabilityRegistry;

use crate::Res;
use serde_json::Value;
use std::fmt;
use uuid::Uuid;

/// Object-safe capability execution adapter. Invoked only with a Broker-admitted request.
pub trait CapabilityAdapter: Send + Sync {
    fn capability_id(&self) -> &'static str;
    /// Full params contract, checked at Gate 2 so refused params are never persisted (INV-005).
    fn validate_params(&self, params: &Value) -> Res<()>;
    fn execute(&self, req: &AdmittedActionRequest) -> Res<ActionEffect>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionMode {
    Fixture,
    Lab,
    Live,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStatus {
    Active,
    Stopped,
    Completed,
    Failed,
}

/// Unvalidated action request submitted to the Broker. Grants no execution authority (INV-003).
#[derive(Debug, Clone)]
pub struct RawActionRequest {
    pub request_id: Uuid,
    pub run_id: Uuid,
    pub capability_id: String,
    pub target: String,
    pub params: Value,
    pub custody_secret_ref: Option<String>,
    pub idempotency_key: String,
}

/// Observed or pre-contact refused outcome of a single Broker dispatch (never Terrain truth, INV-004).
#[derive(Debug, Clone, PartialEq)]
pub enum ActionEffect {
    Succeeded(Value),
    Failed(String),
    Unknown,
    Refused(String),
    Stopped,
    Timeout,
}

/// Safe-Rust best-effort ephemeral secret holder (INV-005).
/// Deliberately omits `Serialize`, `Display`, and `Clone`.
pub struct EphemeralSecret(Vec<u8>);

impl EphemeralSecret {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    #[allow(dead_code)]
    pub(crate) fn expose_bytes(&self) -> &[u8] {
        &self.0
    }

    fn scrub(&mut self) {
        for byte in &mut self.0 {
            *byte = 0;
        }
        std::hint::black_box(&self.0);
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

impl fmt::Debug for EphemeralSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl Drop for EphemeralSecret {
    fn drop(&mut self) {
        self.scrub();
    }
}

#[derive(Debug, Clone)]
pub struct RunState {
    pub run_id: Uuid,
    pub engagement_id: Uuid,
    pub campaign_id: Uuid,
    pub execution_mode: ExecutionMode,
    pub status: RunStatus,
    pub allowlist: Vec<String>,
    pub window_starts_at: i64,
    pub window_ends_at: i64,
    pub now_epoch_secs: i64,
    pub budget_steps: i32,
    pub steps_used: i32,
    pub stop_signal: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReserveOutcome {
    Admitted { steps_used: i32 },
    Refused(&'static str),
}

pub trait BrokerStore {
    /// Persist safe identifiers only: never `raw.target`, `raw.params` or `raw.custody_secret_ref`.
    fn record_refused_request(
        &mut self,
        raw: &RawActionRequest,
        reason: &str,
        event_kind: &str,
        event_payload: &Value,
    ) -> Res<()>;

    fn reserve_admitted_request(
        &mut self,
        req: &AdmittedActionRequest,
        refusal_payload: &Value,
    ) -> Res<ReserveOutcome>;

    fn record_effect_and_event(
        &mut self,
        req: &AdmittedActionRequest,
        effect_id: Uuid,
        effect: &ActionEffect,
        detail: &Value,
        event_payload: &Value,
    ) -> Res<()>;
}

#[cfg(test)]
mod tests {
    use super::EphemeralSecret;

    #[test]
    fn ephemeral_secret_scrubs_and_redacts() {
        let mut s = EphemeralSecret::new(b"top-secret".to_vec());
        assert_eq!(s.expose_bytes(), b"top-secret");
        assert_eq!(format!("{s:?}"), "[REDACTED]");
        s.scrub();
        assert!(s.expose_bytes().iter().all(|&b| b == 0));
    }
}
