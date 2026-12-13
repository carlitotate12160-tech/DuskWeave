# DW-M1-R1a: Generic Execution Broker Vertical Slice (DESIGN)

| Metadata | Value |
| :--- | :--- |
| **Packet / Mode** | `DW-M1-R1a` — `DESIGN` (specification only; zero runtime code or migration changes in this PR) |
| **Status** | `ACCEPTED` — product owner, 2026-12-13 (Asia/Jakarta), by conversation approval of `cae0f45bc04c6017f16c3150fa33b8c8365f987a` (PR #196) and owner-amended `DW-M1-R1a-IMPL` map; grants no live execution authority, qualification, or M1 seal |
| **Authoring Base** | `24096700ca781ba38dbda0da8002eb3b49960c11` (`master`, branch `m1-resequence`) |
| **Concrete Reader / Reuse** | Follow-up implementation packet `DW-M1-R1a-IMPL` and downstream packets `R1b`, `R1c`, and `R2` (owner-authorized single permanent design spec) |
| **Governing Authority** | [PRD-000](../prd/PRD-000-product-thesis.md), [PRD-010](../prd/PRD-010-sensitive-data-handling.md), [ADR-011](../adr/ADR-011-sensitive-data-barrier.md), [ADR-013](../adr/ADR-013-capability-contract.md), [ADR-015](../adr/ADR-015-execution-boundary.md), [ADR-016](../adr/ADR-016-execution-broker.md), [M1 Enabling Architecture](../contracts/M1-enabling-architecture.md) |
| **Invariants & Quality** | [INV-001..007](../build-order/00-authority-and-invariants.md#1-hard-invariants), [Slice Rule (07 §25)](../build-order/07-delivery-and-seals.md#25-slice-rule), [QUALITY_BAR.md](../../QUALITY_BAR.md), [AGENTS.md](../../AGENTS.md) |

---

## 1. Outcome, Single Concern & Vertical Behavior

### 1.1 One architectural concern: single generic execution door

All campaign effects flow through one deterministic Execution Broker (`src/capability/broker_dispatch.rs`).
Deterministic authority — capability registration, target scope and active execution window, remaining step budget, and `StopSignal` — runs **before** any adapter is invoked, enforcing [ADR-013](../adr/ADR-013-capability-contract.md#2-decision-drivers) ("deterministic rejection before any contact"), [ADR-015](../adr/ADR-015-execution-boundary.md), [ADR-016](../adr/ADR-016-execution-broker.md), and [INV-003](../build-order/00-authority-and-invariants.md#inv-003--reasoning--execution) (reasoning proposals never execute; `dispatch_granted=false` on receipts).

Adapters are statically compiled and explicitly registered in `CapabilityRegistry::stock()`.
No dynamic plugin loading or runtime capability registry is introduced; `ADR-014` stays parked and PR `#191` is not merged.
In this resequenced lane, `"http_probe"` is the generic Broker capability ID wrapping the unauthenticated `https-head-v1` ([ADR-013](../adr/ADR-013-capability-contract.md#4-decision-outcome)) validation contract; `execution.campaign_runs` remains decoupled from `mission.missions`, `mission.withdrawals`, and `execution.session_fences` ([ADR-016 §4](../adr/ADR-016-execution-broker.md#admission-fence-and-authority-writers)) until the subsequent integration slice.

### 1.2 One meaningful vertical behavior

In fixture/lab mode (zero live target contact), a run submits one action for the already-authorized `http_probe` (HTTPS HEAD) capability through `Broker::dispatch`:

- **Admitted path**: passes pre-gate validation and all four deterministic gates, atomically reserves one step in `execution.campaign_runs` via a `SECURITY DEFINER` SQL function (`FOR UPDATE`), records an admitted `execution.action_requests` row, invokes `HttpProbeAdapter` (reusing `crate::m1_https` validators without refactoring `src/m1_https/**`), records the safe result in `execution.action_effects`, and appends an immutable `trajectory.campaign_events` row.
- **Refusal path**: an unregistered capability, live mode, out-of-scope target, inactive window, exhausted budget, inactive run status, or active `stop_signal` is refused **before** adapter invocation, writes `admitted = false` with a closed `refused_reason` to `execution.action_requests`, appends a `REQUEST`/`GATE` event to `trajectory.campaign_events`, and returns `ActionEffect::Refused` with zero adapter calls.

### 1.3 Offensive / MVP contribution

Proves the M1 thesis that cognitive reasoning proposes while deterministic authority disposes, end-to-end across a real Broker admission gate, restricted-role PostgreSQL persistence, and an append-only Trajectory consumer.
Under the APT41, Lazarus, and Volt Typhoon behavioral reference lenses ([PRD-000 §4.6](../prd/PRD-000-product-thesis.md#46-threat-informed-design-framing), [MVP Roadmap §4](../MVP_AND_DEFERRED_SCOPE.md#4-permanent-offensive-direction-tripwires)), this slice establishes the restrained, hypothesis-driven active validation door required for later multi-capability expansion (`R1c`, `R2`) without inventing actor playbooks, passive-only substitutes, or unauthorized live contact.

---

## 2. Database Contract (`migrations/0043_generic_broker_core.sql`)

Additive migration over existing schemas only:

- **Existing schemas reused**: `execution` (`migrations/0008_m1_session_fence.sql`) and `trajectory` (`migrations/0001_mission_registration.sql`). **No `CREATE SCHEMA` statement is permitted.**
- **Privilege compatibility (critical)**: Existing database qualifiers (`src/m1_reasoning/postgres.rs::qualify_owner` and `src/postgres_mission.rs::qualify_runtime`) reject any `dw_m1_broker` role holding direct `INSERT`, `UPDATE`, `DELETE`, `TRUNCATE`, or `TRIGGER` privileges on `execution.*` or `trajectory.*` tables. Therefore `dw_m1_broker` receives **`SELECT`-only** on the four new tables and **`EXECUTE`-only** on three narrow `SECURITY DEFINER` owner functions (`SET search_path = pg_catalog, pg_temp`, checking `pg_has_role(session_user, 'dw_m1_broker', 'MEMBER')`, enforcing monotonic `steps_used` and `stop_signal` invariants in SQL).
- **File conventions**: header comment `DW-M1-R1a-GENERIC-BROKER-CORE`, wrapped in `BEGIN;` / `COMMIT;`, CRLF line endings, `CREATE TABLE IF NOT EXISTS` only, role grants guarded by `pg_catalog.pg_roles` checks for `dw_m1_broker` (exists since `0008`) and `dw_m1_operator` (not yet provisioned in `0001..0042`). Historical migrations `0001..0042` remain untouched.

```sql
-- DW-M1-R1a-GENERIC-BROKER-CORE: additive generic Execution Broker core tables,
-- append-only Trajectory triggers, and SECURITY DEFINER Broker write ports.
-- Reuses existing schemas `execution` and `trajectory` only; no new schemas or role creation.
BEGIN;

CREATE TABLE IF NOT EXISTS execution.campaign_runs (
    run_id uuid PRIMARY KEY,
    engagement_id uuid NOT NULL,
    campaign_id uuid NOT NULL,
    execution_mode text NOT NULL CHECK (execution_mode IN ('fixture', 'lab', 'live')),
    status text NOT NULL CHECK (status IN ('active', 'stopped', 'completed', 'failed')),
    budget_steps integer NOT NULL DEFAULT 200 CHECK (budget_steps > 0),
    steps_used integer NOT NULL DEFAULT 0 CHECK (steps_used >= 0 AND steps_used <= budget_steps),
    stop_signal boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (engagement_id, campaign_id)
);

CREATE TABLE IF NOT EXISTS execution.action_requests (
    request_id uuid PRIMARY KEY,
    run_id uuid NOT NULL REFERENCES execution.campaign_runs(run_id),
    capability_id text NOT NULL,
    target text NULL,
    params_jsonb jsonb NULL,
    custody_secret_ref text NULL,
    idempotency_key text NOT NULL,
    admitted boolean NOT NULL DEFAULT false,
    refused_reason text NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (run_id, idempotency_key),
    -- Closed projection (INV-005): a refused attempt keeps safe identifiers only.
    CHECK ((admitted AND refused_reason IS NULL AND target IS NOT NULL AND params_jsonb IS NOT NULL)
        OR (NOT admitted AND refused_reason IS NOT NULL AND target IS NULL
            AND params_jsonb IS NULL AND custody_secret_ref IS NULL))
);

CREATE TABLE IF NOT EXISTS execution.action_effects (
    effect_id uuid PRIMARY KEY,
    request_id uuid NOT NULL UNIQUE REFERENCES execution.action_requests(request_id),
    status text NOT NULL CHECK (status IN ('succeeded', 'failed', 'unknown', 'refused', 'stopped', 'timeout')),
    observed_at timestamptz NOT NULL DEFAULT now(),
    detail_jsonb jsonb NOT NULL DEFAULT '{}'::jsonb
);

CREATE TABLE IF NOT EXISTS trajectory.campaign_events (
    event_id uuid PRIMARY KEY,
    run_id uuid NOT NULL REFERENCES execution.campaign_runs(run_id),
    kind text NOT NULL,
    payload jsonb NOT NULL,
    at timestamptz NOT NULL DEFAULT now()
);

CREATE OR REPLACE FUNCTION trajectory.deny_campaign_events_mutation()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog, pg_temp
AS $$
BEGIN
    RAISE EXCEPTION 'campaign_events_append_only: % on trajectory.campaign_events is forbidden', TG_OP;
END;
$$;

REVOKE ALL ON FUNCTION trajectory.deny_campaign_events_mutation() FROM PUBLIC;

CREATE OR REPLACE TRIGGER campaign_events_append_only
BEFORE UPDATE OR DELETE ON trajectory.campaign_events
FOR EACH ROW
EXECUTE FUNCTION trajectory.deny_campaign_events_mutation();

CREATE OR REPLACE TRIGGER campaign_events_no_truncate
BEFORE TRUNCATE ON trajectory.campaign_events
FOR EACH STATEMENT
EXECUTE FUNCTION trajectory.deny_campaign_events_mutation();

REVOKE UPDATE, DELETE, TRUNCATE ON trajectory.campaign_events FROM PUBLIC;

-- Narrow SECURITY DEFINER Broker write ports (compatible with qualify_owner / qualify_runtime).
CREATE OR REPLACE FUNCTION execution.broker_record_refusal(
    p_request_id uuid, p_run_id uuid, p_capability_id text, p_idempotency_key text,
    p_refused_reason text, p_event_id uuid, p_event_kind text, p_event_payload jsonb
) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT pg_has_role(session_user, 'dw_m1_broker', 'MEMBER') THEN
        RAISE EXCEPTION 'broker_actor_refused';
    END IF;
    PERFORM 1 FROM execution.campaign_runs WHERE run_id = p_run_id FOR KEY SHARE;
    IF NOT FOUND THEN RAISE EXCEPTION 'run_not_found'; END IF;
    INSERT INTO execution.action_requests (
        request_id, run_id, capability_id, idempotency_key, admitted, refused_reason
    ) VALUES (
        p_request_id, p_run_id, p_capability_id, p_idempotency_key, false, p_refused_reason
    );
    INSERT INTO trajectory.campaign_events (event_id, run_id, kind, payload)
    VALUES (p_event_id, p_run_id, p_event_kind, p_event_payload);
END;
$$;

CREATE OR REPLACE FUNCTION execution.broker_reserve_action(
    p_request_id uuid, p_run_id uuid, p_capability_id text, p_target text,
    p_params jsonb, p_custody_secret_ref text, p_idempotency_key text,
    p_event_id uuid, p_refusal_payload jsonb
) RETURNS TABLE (admitted boolean, refused_reason text, steps_used integer)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    r execution.campaign_runs;
    reason text;
BEGIN
    IF NOT pg_has_role(session_user, 'dw_m1_broker', 'MEMBER') THEN
        RAISE EXCEPTION 'broker_actor_refused';
    END IF;
    SELECT * INTO r FROM execution.campaign_runs WHERE run_id = p_run_id FOR UPDATE;
    IF NOT FOUND THEN RAISE EXCEPTION 'run_not_found'; END IF;
    IF r.execution_mode NOT IN ('fixture', 'lab') THEN reason := 'live_mode_forbidden';
    ELSIF r.status <> 'active' THEN reason := 'run_not_active';
    ELSIF r.steps_used >= r.budget_steps THEN reason := 'budget_exhausted';
    ELSIF r.stop_signal THEN reason := 'stop_signal_active';
    END IF;
    IF reason IS NOT NULL THEN
        INSERT INTO execution.action_requests (
            request_id, run_id, capability_id, idempotency_key, admitted, refused_reason
        ) VALUES (
            p_request_id, p_run_id, p_capability_id, p_idempotency_key, false, reason
        );
        INSERT INTO trajectory.campaign_events (event_id, run_id, kind, payload)
        VALUES (p_event_id, p_run_id, 'GATE',
                p_refusal_payload || jsonb_build_object('refused_reason', reason));
        RETURN QUERY SELECT false, reason, r.steps_used;
        RETURN;
    END IF;
    UPDATE execution.campaign_runs SET steps_used = r.steps_used + 1 WHERE run_id = p_run_id;
    INSERT INTO execution.action_requests (
        request_id, run_id, capability_id, target, params_jsonb,
        custody_secret_ref, idempotency_key, admitted, refused_reason
    ) VALUES (
        p_request_id, p_run_id, p_capability_id, p_target, p_params,
        p_custody_secret_ref, p_idempotency_key, true, NULL
    );
    RETURN QUERY SELECT true, NULL::text, r.steps_used + 1;
END;
$$;

CREATE OR REPLACE FUNCTION execution.broker_record_effect(
    p_effect_id uuid, p_request_id uuid, p_run_id uuid,
    p_status text, p_detail jsonb, p_event_id uuid, p_event_payload jsonb
) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT pg_has_role(session_user, 'dw_m1_broker', 'MEMBER') THEN
        RAISE EXCEPTION 'broker_actor_refused';
    END IF;
    IF NOT EXISTS (
        SELECT 1 FROM execution.action_requests
        WHERE request_id = p_request_id AND run_id = p_run_id AND admitted = true
    ) THEN
        RAISE EXCEPTION 'action_request_not_admitted';
    END IF;
    IF p_status = 'refused' THEN
        RAISE EXCEPTION 'action_effect_refused_status_forbidden';
    END IF;
    INSERT INTO execution.action_effects (effect_id, request_id, status, detail_jsonb)
    VALUES (p_effect_id, p_request_id, p_status, p_detail);
    INSERT INTO trajectory.campaign_events (event_id, run_id, kind, payload)
    VALUES (p_event_id, p_run_id, 'EFFECT', p_event_payload);
END;
$$;

REVOKE ALL ON FUNCTION
    execution.broker_record_refusal(uuid, uuid, text, text, text, uuid, text, jsonb),
    execution.broker_reserve_action(uuid, uuid, text, text, jsonb, text, text, uuid, jsonb),
    execution.broker_record_effect(uuid, uuid, uuid, text, jsonb, uuid, jsonb)
FROM PUBLIC;

DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = 'dw_m1_broker') THEN
        GRANT USAGE ON SCHEMA execution, trajectory TO dw_m1_broker;
        GRANT SELECT ON execution.campaign_runs, execution.action_requests,
                        execution.action_effects, trajectory.campaign_events TO dw_m1_broker;
        GRANT EXECUTE ON FUNCTION
            execution.broker_record_refusal(uuid, uuid, text, text, text, uuid, text, jsonb),
            execution.broker_reserve_action(uuid, uuid, text, text, jsonb, text, text, uuid, jsonb),
            execution.broker_record_effect(uuid, uuid, uuid, text, jsonb, uuid, jsonb)
        TO dw_m1_broker;
        REVOKE UPDATE, DELETE, TRUNCATE ON trajectory.campaign_events FROM dw_m1_broker;
    END IF;
    IF EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = 'dw_m1_operator') THEN
        GRANT USAGE ON SCHEMA execution, trajectory TO dw_m1_operator;
        GRANT SELECT ON execution.campaign_runs, execution.action_requests,
                        execution.action_effects, trajectory.campaign_events TO dw_m1_operator;
        REVOKE UPDATE, DELETE, TRUNCATE ON trajectory.campaign_events FROM dw_m1_operator;
    END IF;
END;
$$;

COMMIT;
```

### 2.1 Sensitive-data & audit guarantees on the schema

- `execution.action_requests.custody_secret_ref` stores an **opaque reference only** (strictly validated as `custody:<lowercase-uuid>` in Rust before SQL submission; never raw secret bytes, hashes, or recoverable tokens — [PRD-010 §6.1](../prd/PRD-010-sensitive-data-handling.md#61-campaign-scoped-operational-secret-custody), INV-005).
- **Closed projection of refused attempts** (amendment, owner-approved 2026-12-13): a refused row keeps `request_id`, `run_id`, `capability_id`, `idempotency_key`, `admitted = false` and `refused_reason` only. `target`, `params_jsonb` and `custody_secret_ref` are `NULL` (enforced by a table `CHECK`), and refusal events carry no target or params. This applies to the Broker refusal port and to a refusal inside the reservation port. `capability_id` and `idempotency_key` remain caller-supplied identifiers that this slice does not further constrain.
- `execution.action_effects.detail_jsonb` and `trajectory.campaign_events.payload` hold bounded, non-sensitive structured metadata only (`<= 16 KiB` serialized JSON, depth `<= 8`, zero secrets, zero raw HTTP bodies/headers/cookies per [ADR-011](../adr/ADR-011-sensitive-data-barrier.md#actual-surfaces-and-admissible-output)).
- `trajectory.campaign_events` enforces INV-006 at three layers: `SELECT`-only table grants, `BEFORE UPDATE OR DELETE` row trigger, and `BEFORE TRUNCATE` statement trigger raising `campaign_events_append_only`.
- `dw_m1_broker` cannot decrement `steps_used` or reset `stop_signal` because it holds zero direct `UPDATE` grants on `execution.campaign_runs`; `dw_m1_operator` is read-only `SELECT`.

---

## 3. Rust Contract (`src/capability/**`)

Crate-level constraints inherited from `src/lib.rs`, `Cargo.toml`, `scripts/check_structure.py`, and `scripts/check_dependencies.py`:

- `#![forbid(unsafe_code)]` crate-wide; zero `.unwrap()` / `.expect()` on production code paths.
- Uses existing `crate::Res<T>` and `crate::Fail`; zero new dependencies in `Cargo.toml` (reuses `serde`, `serde_json`, `uuid`, `postgres`).
- Zero imports of `reqwest`, `tokio`, or `genai` anywhere in `src/capability/**` (forbidden outside `src/m1_reasoning/sdk_transport.rs`).

### 3.1 Module ownership and inward dependency direction

| Module | Single Responsibility | Dependency Direction |
| :--- | :--- | :--- |
| `src/capability/mod.rs` | Core domain/application contract types (`ExecutionMode`, `RunStatus`, `RawActionRequest`, `ActionEffect`, `EphemeralSecret`, `RunState`, `ReserveOutcome`, `CapabilityAdapter`, `BrokerStore` port) and re-exports of `AdmittedActionRequest`, `CapabilityRegistry`, `Broker` | Inward only (`crate::{Fail, Res}`, `serde_json`, `uuid`; zero `postgres`) |
| `src/capability/registry.rs` | Static, compile-time `CapabilityRegistry` generic over `Box<dyn CapabilityAdapter>` (free of concrete adapters; zero dynamic loading) | `super::CapabilityAdapter`, `crate::{Fail, Res}` (zero `postgres`) |
| `src/capability/broker_dispatch.rs` | Single execution door: `AdmittedActionRequest` (private fields, constructible only here), `Broker::dispatch`, canonical target/secret validation, ordered pre-contact gates, atomic reservation, safe-metadata guard, and Trajectory event payload construction | `super::*` + `crate::m1_https::valid_hostname` (zero `postgres`) |
| `src/capability/adapters/mod.rs` | Adapter composition boundary (`pub mod http_probe;`, `stock_registry()` registering `"http_probe"` only) plus thin `PgBrokerStore` adapter implementing `BrokerStore` over `postgres::Client` via the three `execution.broker_*` SQL functions (mirrors `PgTrajectory`'s narrow-port pattern without violating inward domain boundaries) | `postgres`, `super::*` (adapter layer -> inward port) |
| `src/capability/adapters/http_probe.rs` | Fixture/lab `HttpProbeAdapter` reusing `crate::m1_https` validators (`valid_hostname`, `valid_approved_path`, `HTTPS_PORT`, `HTTPS_METHOD_HEAD`, `HttpsOutcomeKind` semantics); reads hostname solely from `req.target()`, zero live network I/O; `head_outcome` decodes its own effects for the fixture loop | `crate::m1_https`, `crate::capability::{ActionEffect, AdmittedActionRequest, CapabilityAdapter}` (zero `postgres`) |

### 3.2 Core types and trait signatures

```rust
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

/// Constructible ONLY inside `src/capability/broker_dispatch.rs` after all gates pass.
/// All fields stay private so no caller or reasoning worker can forge an admitted request.
/// `target` is already canonicalized (ASCII lowercase, single optional trailing dot stripped).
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
    pub fn request_id(&self) -> Uuid { self.request_id }
    pub fn run_id(&self) -> Uuid { self.run_id }
    pub fn capability_id(&self) -> &'static str { self.capability_id }
    pub fn target(&self) -> &str { &self.target }
    pub fn params(&self) -> &Value { &self.params }
    pub fn custody_secret_ref(&self) -> Option<&str> { self.custody_secret_ref.as_deref() }
    pub fn idempotency_key(&self) -> &str { &self.idempotency_key }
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

/// Safe-Rust ephemeral secret holder (INV-005). Deliberately omits `Serialize`, `Display`, and `Clone`.
pub struct EphemeralSecret(Vec<u8>);

impl EphemeralSecret {
    pub fn new(bytes: Vec<u8>) -> Self { Self(bytes) }
    pub(crate) fn expose_bytes(&self) -> &[u8] { &self.0 }
}

impl fmt::Debug for EphemeralSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl Drop for EphemeralSecret {
    fn drop(&mut self) {
        for byte in &mut self.0 {
            *byte = 0;
        }
        std::hint::black_box(&self.0);
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}
```

> **TCB honesty note on `EphemeralSecret` ([PRD-010 §8](../prd/PRD-010-sensitive-data-handling.md#8-disposal-validation-and-residual-risk))**: Under `#![forbid(unsafe_code)]`, `Drop` performs best-effort safe byte zeroing plus `std::hint::black_box(&self.0)` and `compiler_fence(Ordering::SeqCst)` rather than `unsafe` `ptr::write_volatile`. This is a best-effort wipe contract primitive in safe Rust (no authenticated capability consumer in `DW-M1-R1a-IMPL`) and does not claim hardware/OS swap, allocator-copy, or core-dump erasure; OS-level containment stays governed by [ADR-015](../adr/ADR-015-execution-boundary.md).

### 3.3 Run state, atomic reservation outcome, registry, and Broker signatures

```rust
#[derive(Debug, Clone)]
pub struct RunState {
    pub run_id: Uuid,
    pub engagement_id: Uuid,
    pub campaign_id: Uuid,
    pub execution_mode: ExecutionMode, // only Fixture | Lab allowed in this slice
    pub status: RunStatus,             // must be Active
    pub allowlist: Vec<String>,        // canonicalized hostnames compared per ADR-011 §4
    pub window_starts_at: i64,         // epoch seconds inclusive
    pub window_ends_at: i64,           // epoch seconds exclusive
    pub now_epoch_secs: i64,           // injected evaluation clock for determinism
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

pub struct CapabilityRegistry { /* BTreeMap<&'static str, Box<dyn CapabilityAdapter>> */ }
impl CapabilityRegistry {
    pub fn new() -> Self { /* empty generic registry; stock construction lives in adapters::stock_registry() */ }
    pub fn register(&mut self, adapter: Box<dyn CapabilityAdapter>) -> Res<()> { /* ... */ }
    pub fn get(&self, capability_id: &str) -> Option<&dyn CapabilityAdapter> { /* ... */ }
}

pub struct Broker { /* registry: CapabilityRegistry */ }
impl Broker {
    pub fn new(registry: CapabilityRegistry) -> Self { /* ... */ }
    pub fn dispatch(
        &self,
        store: &mut dyn BrokerStore,
        run_state: &mut RunState,
        raw: RawActionRequest,
    ) -> Res<ActionEffect> { /* pre-check -> gates 1..4 -> atomic reserve -> execute -> persist */ }
}
```

---

## 4. Dispatch Refusal Ordering & Failure / Accounting Semantics

### 4.0 Pre-gate structural validation (no DB write, no adapter call)

Before Gate 1, `Broker::dispatch` rejects structurally invalid requests with `Err(Fail::Input(...))`:
- nil `raw.request_id` or `raw.run_id`, empty/whitespace `raw.idempotency_key`, or `raw.run_id != run_state.run_id` (`"invalid_action_request"` / `"run_id_mismatch"`);
- `raw.custody_secret_ref` present without strict opaque syntax `custody:<lowercase-canonical-uuid>` (`"invalid_custody_secret_ref"` — blocks raw credentials from ever reaching PostgreSQL under INV-005).

### 4.1 Ordered deterministic gates (before any adapter invocation)

| Order | Gate Check | Refusal Condition | `refused_reason` | Trajectory `kind` | Adapter Called? |
| :---: | :--- | :--- | :--- | :--- | :---: |
| **1** | Capability registered? | `registry.get(&raw.capability_id)` is `None` | `"unknown_capability"` | `"REQUEST"` | **No** |
| **2** | Scope, mode & window gate | `!matches!(execution_mode, Fixture \| Lab)`, `status != Active`, canonicalized `raw.target` fails `valid_hostname` or is absent from canonicalized `allowlist`, `raw.params` contains a target-override key (`"hostname"`, `"host"`, or `"url"`), `!(window_starts_at <= now < window_ends_at)`, `http_probe` carries `custody_secret_ref.is_some()` (ADR-013 unauthenticated HEAD), or `adapter.validate_params(&raw.params)` fails (checked last) | `"live_mode_forbidden"`, `"run_not_active"`, `"target_out_of_scope"`, `"target_override_forbidden"`, `"execution_window_inactive"`, `"secret_ref_forbidden_for_capability"`, or `"invalid_capability_params"` | `"GATE"` | **No** |
| **3** | Budget gate | `run_state.budget_steps <= 0` or `run_state.steps_used >= run_state.budget_steps` | `"budget_exhausted"` | `"GATE"` | **No** |
| **4** | Stop gate | `run_state.stop_signal == true` | `"stop_signal_active"` | `"GATE"` | **No** |

On the first failing gate:
1. Never construct `AdmittedActionRequest` and never call `CapabilityAdapter::execute`.
2. Call `store.record_refused_request(...)` (`execution.broker_record_refusal`), which verifies `run_id` exists (`FOR KEY SHARE`, else `Fail::State("run_not_found")`), inserts `execution.action_requests` (`admitted = false, refused_reason = reason`, closed projection per §2.1), and appends `trajectory.campaign_events` (`payload` carries `{request_id, capability_id, admitted: false, refused_reason, dispatch_granted: false}`). The port does not receive the raw target, params or secret reference.
   - A `UNIQUE (run_id, idempotency_key)` collision (`23505`) aborts the transaction cleanly and maps to `Err(Fail::Conflict("duplicate_idempotency_key"))` with zero duplicate `campaign_events` rows.
3. Leave `steps_used` unchanged and write **no** `execution.action_effects` row.
4. Return `Ok(ActionEffect::Refused(reason.to_string()))`.

### 4.2 Admitted path, `http_probe` params contract & failure integrity (ADR-013/016, Q7)

1. **Construct `AdmittedActionRequest`** inside `broker_dispatch` with canonicalized `target`.
2. **Atomic DB reservation before adapter call**: call `store.reserve_admitted_request(&admitted, &refusal_payload)` (`execution.broker_reserve_action`), locking `execution.campaign_runs` (`FOR UPDATE`) and rechecking durable `execution_mode`, `status`, `steps_used < budget_steps`, and `!stop_signal`:
   - Duplicate `(run_id, idempotency_key)` -> `Err(Fail::Conflict("duplicate_idempotency_key"))` before adapter invocation (no blind replay).
   - Missing `run_id` -> `Err(Fail::State("run_not_found"))`.
   - Concurrent DB-side stop/budget/status failure -> atomically persists `action_requests(admitted = false, refused_reason = ...)` (closed projection per §2.1) + `GATE` event and returns `ReserveOutcome::Refused(reason)` -> `Broker::dispatch` returns `Ok(ActionEffect::Refused(reason.to_string()))` with zero adapter invocation.
   - Admission succeeds -> `steps_used` incremented in SQL, `action_requests(admitted = true, refused_reason = NULL)` committed, SQL transaction ends (no DB lock across execution per [ADR-005](../adr/ADR-005-postgres-system-of-record.md) / [ADR-016](../adr/ADR-016-execution-broker.md#3-considered-options)), and `run_state.steps_used` is synced to the committed count.
3. **Invoke adapter (`HttpProbeAdapter`)**:
   - Strict `params` contract (amendment, owner-approved 2026-12-13; enforced by `validate_params` at Gate 2 before reservation and again in `execute`): JSON object containing only `approved_path` (required string validated via `crate::m1_https::valid_approved_path`, and visible ASCII with no query or fragment per ADR-013), `ipv4` (required; the resolved endpoint from the owner-admitted HEAD request), optional `port` (must equal `HTTPS_PORT == 443`), and optional `method` (must equal `HTTPS_METHOD_HEAD == "HEAD"`). Any `"hostname"`, `"host"`, `"url"`, or unknown field is rejected. Target hostname is read **exclusively** from `req.target()` (zero scope-bypass confused deputy). `ipv4` only selects the fixture outcome; it is not endpoint authority, and a live adapter would need its own endpoint scope check.
   - Executes one deterministic fixture/lab `(hostname, ipv4)` map with zero network I/O and zero secret fields: `tlsfail.example.invalid` on `198.51.100.10` -> `Failed("tls_failed")`; `failboth.example.invalid` on any endpoint, or any host on `198.51.100.10` -> `Failed("connection_failed")`; otherwise `Succeeded` (`head_response`, `200`).
   - An adapter must never return `ActionEffect::Refused` post-admission; if returned, `Broker::dispatch` rejects it with `Err(Fail::State("adapter_unexpected_refusal"))`.
4. **Safe projection & durable effect+event persistence**:
   - Broker validates `detail_jsonb` and `event_payload` (serialized bytes `<= 16 KiB`, JSON nesting depth `<= 8`, `dispatch_granted: false` on every event payload) and calls `store.record_effect_and_event(...)` (`execution.broker_record_effect`, atomic insert into `execution.action_effects` + `trajectory.campaign_events(kind = 'EFFECT')`).
   - `Failed`, `Unknown`, `Stopped`, and `Timeout` keep `steps_used` charged (never refunded per [ADR-013](../adr/ADR-013-capability-contract.md#finite-r1-ceilings-and-accounting) / [ADR-016](../adr/ADR-016-execution-broker.md#durable-result-and-recovery)). A persistence fault after adapter invocation surfaces `Err(Fail::Store("commit_unknown"))` without automatic replay.

---

## 5. Wiring, Consumer Path & Packet-Feasibility Disposition

### 5.1 Producer and consumer topology

- **In `DW-M1-R1a-IMPL` (owner-amended map)**: the `duskweave` library exposes `duskweave::capability::{Broker, CapabilityRegistry, adapters::{PgBrokerStore, stock_registry}}`, and the existing CLI fixture HTTPS HEAD handler (`src/m1_run_effect/https_loop/fixture.rs::finish_head_acquire`) now calls `Broker::dispatch` with a `RunState` built from the run's authorized scope, proving the full entrypoint-to-consumer contract (`duskweave m1-run` -> `finish_head_acquire` -> `Broker::dispatch` -> `PgBrokerStore` -> `execution.broker_*` SQL ports -> `execution.action_requests` / `execution.action_effects` + append-only `trajectory.campaign_events`) against restricted `dw_m1_broker` PostgreSQL 17 in `tests/capability_broker.rs`.
- **One outcome per attempt** (amendment, owner-approved 2026-12-13): the fixture loop passes the reserved attempt's `ipv4` to the Broker and derives its `HttpsHeadResult` from the returned `ActionEffect` (`head_outcome`): `Succeeded` -> head response; `Failed("tls_failed")` -> TLS failed; `Failed("connection_failed")` -> connection failed. Any other `Failed` blocks the head step with no success commit; `Refused`, `Stopped`, `Timeout` and `Unknown` return `fixture_release_refused`. On schema `0041`+ the block port refuses an already reserved fixture head, so that branch surfaces `run_terminal_unknown` instead, still without a success commit.
- **Legacy-only fallback**: `MemoryBrokerStore` is used only when the `0043` ports are absent. When they exist and the run has no `execution.campaign_runs` row, dispatch fails with `run_not_found` and writes no Broker rows. Production registration of runs stays deferred (§8).
- **Read-only CLI/loop siblings**: `src/main.rs`, `src/m1_run.rs`, `src/m1_https/**`, and other `src/m1_run_effect/**` modules remain read-only; no refactor of the surrounding HTTPS loop is permitted.

### 5.2 Feasibility & CI notes (QUALITY_BAR §1 & §3.4)

1. **`PgBrokerStore` placement**: Placing the thin PostgreSQL adapter (~90–110 LOC) in `src/capability/adapters/mod.rs` preserves inward dependency direction (`adapters -> capability`, zero `postgres` in `mod.rs`/`registry.rs`/`broker_dispatch.rs`/`http_probe.rs`) while keeping §6.2's exact file map intact. If later slices (`R1c`/`R2`) expand SQL persistence, split to `src/postgres_capability.rs`.
2. **`EphemeralSecret` usage disclosure**: `EphemeralSecret` is an owner-requested INV-005 contract primitive with no authenticated production capability caller in `DW-M1-R1a-IMPL` (`http_probe` is unauthenticated per ADR-013); it is verified by contract tests in `tests/capability_broker.rs` and consumed when secret-enabled custody is wired in a later slice.
3. **CI scope classification**: `scripts/ci_scope.py` matches `docs/(?:adr|prd|contracts|build-order|workflows)/...`; `docs/design/DW-M1-R1a-broker-slice.md` conservatively triggers `scope=full` without modifying CI configuration (`R1b` owns CI changes).
4. **Coverage floor**: Every new file under `src/capability/**/*.rs` must achieve `>= 80%` line coverage (workspace `>= 90%`) under `cargo llvm-cov` without `#[coverage(off)]` ([QUALITY_BAR.md §3.4](../../QUALITY_BAR.md#3-testing-discipline-testing-bar)).

---

## 6. Exact Editable Maps & Read-Only Boundaries

### 6.1 This DESIGN packet (`DW-M1-R1a`)

- **NEW**: `docs/design/DW-M1-R1a-broker-slice.md` (single file; zero code, migration, CI, or authority edits).

### 6.2 Follow-up IMPLEMENT packet (`DW-M1-R1a-IMPL` — not executed here)

| Action | Exact Path | Bounded Purpose |
| :--- | :--- | :--- |
| NEW | `migrations/0043_generic_broker_core.sql` | §2 additive tables, append-only triggers, `SECURITY DEFINER` Broker ports, guarded role grants |
| NEW | `src/capability/mod.rs` | Core traits & types (`ExecutionMode`, `RunStatus`, `RawActionRequest`, `ActionEffect`, `EphemeralSecret`, `RunState`, `ReserveOutcome`, `CapabilityAdapter`, `BrokerStore`) |
| NEW | `src/capability/registry.rs` | Generic `CapabilityRegistry` (free of concrete adapters) |
| NEW | `src/capability/broker_dispatch.rs` | `AdmittedActionRequest` (private fields) and `Broker::dispatch` |
| NEW | `src/capability/adapters/mod.rs` | Adapter composition root (`pub mod http_probe;`, `stock_registry()`) + thin `PgBrokerStore` over `execution.broker_*` SQL ports |
| NEW | `src/capability/adapters/http_probe.rs` | Fixture/lab `HttpProbeAdapter` reusing `crate::m1_https` validators |
| EDIT | `src/lib.rs` | Add `pub mod capability;` only |
| EDIT | `src/m1_run_effect/https_loop/fixture.rs` | Switch `finish_head_acquire` HTTPS-HEAD call site to `Broker::dispatch` (owner-amended map) |
| NEW | `tests/capability_broker.rs` | Unit + restricted-role PostgreSQL 17 + CLI fixture contract tests covering assertions (a)–(k) |
| NEW | `tests/capability_broker/cli_fixture.rs` | CLI-entrypoint scenarios of the same test target, extracted to hold the test-file LOC cap (`DW-PR197-FIX1`) |
| EDIT | `docs/design/DW-M1-R1a-broker-slice.md` | Bounded amendment for CLI fixture wiring, registry composition, `EphemeralSecret` wording, and budget convention |
| EDIT | `docs/ENGINEERING_STATE.md` | One freeze/status line only |

### 6.3 Read-only references (never edited in `DW-M1-R1a` or `DW-M1-R1a-IMPL`)

`AGENTS.md`, `QUALITY_BAR.md`, `docs/BUILD_ORDER.md`, `docs/build-order/00-authority-and-invariants.md`, `docs/build-order/07-delivery-and-seals.md`, `docs/adr/ADR-013-capability-contract.md`, `docs/adr/ADR-015-execution-boundary.md`, `docs/adr/ADR-016-execution-broker.md`, `src/m1_https/**`, `src/m1_dns/**`, `src/m1_run.rs`, `src/trajectory.rs`, `src/postgres_trajectory.rs`, `src/main.rs`, `migrations/0001..0042`, `.github/workflows/*`, `scripts/*`.

Any edit required outside the map above is `SPLIT_REQUIRED`.

---

## 7. Invariant Compliance Matrix & Quality-Bar Budgets

| Invariant | Preservation by Construction | Mandatory Negative Control (`DW-M1-R1a-IMPL`) |
| :--- | :--- | :--- |
| [INV-001](../build-order/00-authority-and-invariants.md#inv-001--no-god-object) | `Broker` owns only gate evaluation, admission, dispatch, and accounting; holds zero references to operational models or reasoning workers | Module dependency inspection confirms zero model-aggregate imports |
| [INV-002](../build-order/00-authority-and-invariants.md#inv-002--separate-operational-models) | `CyberTerrain`, `FootholdGraph`, `AttackPathView`, `ObjectiveState`, and `CampaignTrajectory` stay separate; Broker writes only via `execution.broker_*` SQL ports | Zero writes to Terrain/Foothold/Path/Objective tables |
| [INV-003](../build-order/00-authority-and-invariants.md#inv-003--reasoning--execution) | `AdmittedActionRequest` has private fields constructible solely in `broker_dispatch`; receipts emit `dispatch_granted=false`; `HttpProbeAdapter` binds target solely to `req.target()` | Out-of-scope / live / unknown / over-budget / stopped / `params.hostname` spoofing assert adapter call count `== 0` |
| [INV-004](../build-order/00-authority-and-invariants.md#inv-004--observation--fact) | `ActionEffect` records observed outcome only; never promotes observation to reconciled Terrain fact or objective completion | `action_effects` row carries observation status only; no Terrain claim mutation |
| [INV-005](../build-order/00-authority-and-invariants.md#inv-005--sensitive-data-isolation-and-campaign-scoped-secret-custody) | `custody_secret_ref` validated as `custody:<uuid>` (rejected on `http_probe`); bounded `detail_jsonb`; `EphemeralSecret` wipes bytes on `Drop`, prints `[REDACTED]` in `Debug`, omits `Serialize` | Assert `format!("{secret:?}") == "[REDACTED]"`, raw `custody_secret_ref` rejected before SQL, and secret sentinel never appears in serialized outputs |
| [INV-006](../build-order/00-authority-and-invariants.md#inv-006--audit-integrity) | `trajectory.campaign_events` enforces `SELECT`-only table privileges, `BEFORE UPDATE OR DELETE` row trigger, and `BEFORE TRUNCATE` statement trigger | Assert SQL `UPDATE`, `DELETE`, and `TRUNCATE` on `trajectory.campaign_events` fail/raise `campaign_events_append_only` |
| [INV-007](../build-order/00-authority-and-invariants.md#inv-007--defender-knowledge-boundary) | Zero privileged defender/Observer/Grader/SIEM/EDR inputs anywhere in `RunState`, `RawActionRequest`, or `Broker::dispatch` | Static contract review + blind fixture isolation |

### 7.1 Enforced & advisory budgets for `DW-M1-R1a-IMPL`

- Runtime diff (advisory per `QUALITY_BAR` §1, counted by `scripts/check_runtime_budget.py` using physical lines including comments/blanks and including `migrations/0043_generic_broker_core.sql`): `< 300 LOC` preferred, `> 400` advisory review trigger, `600` reference point ([07 §25](../build-order/07-delivery-and-seals.md#25-slice-rule)). An advisory crossing is reviewed with a concrete cohesion/ownership reason rather than auto-failing.
- Per-function McCabe complexity: `<= 7` for every new function/closure (enforced ratchet in `scripts/check_complexity.py`).
- File LOC caps: `< 400 LOC` per new production file, `< 500 LOC` for `tests/capability_broker.rs` (enforced ratchet in `scripts/check_file_loc.py`; `migrations/0043_generic_broker_core.sql` is versioned SQL exempt from enforced growth ratchet).
- Formatting & lints: CRLF line endings preserved, `cargo fmt -- --check`, `cargo clippy --all-targets --features fixture-supervisor,operator-tooling -- -D warnings` (no `[lints]` changes).

---

## 8. Explicitly Deferred Scope

| Deferred Item | Owning Packet / Trigger |
| :--- | :--- |
| Foothold, AttackPath, and Objective models and database tables | `R1c` |
| `dns_resolve` adapter and lab Docker Compose environment | `R2` |
| CI changes (`gitleaks` / invariant gate; coupled trio `.github/workflows/doc-check.yml` + `scripts/ci_scope.py` + `tests/test_ci_scope.py`) | `R1b` |
| Integration of `execution.campaign_runs` with `mission.missions` / `execution.session_fences` | Follow-up wiring slice (`src/m1_run_effect/https_loop/fixture.rs` CLI fixture call site is in `DW-M1-R1a-IMPL`) |
| C2 and offensive tool profiles (Sliver/Mythic, `nmap -T1`, hypothesis-driven `nuclei`) | Pinned profiles only after the lab loop passes |
| Dynamic capability registry (`ADR-014`, PR `#191`) | Parked; not merged |
| Changes to enforced LOC/McCabe ratchets (`QUALITY_BAR.md`, `AGENTS.md`) | Forbidden in this sequence |
| Any live target contact | Forbidden in `DW-M1-R1a` and `DW-M1-R1a-IMPL` |

---

## 9. Follow-Up IMPLEMENT Acceptance Assertions & Handoff Preconditions

`tests/capability_broker.rs` in `DW-M1-R1a-IMPL` must prove all six assertions deterministically (zero live targets, restricted `dw_m1_broker` role for PostgreSQL paths, plus `qualify_owner` / `qualify_runtime` compatibility):

- **(a)** Unknown capability refused before adapter invocation (`admitted=false`, `refused_reason="unknown_capability"`, `REQUEST` Trajectory event appended, zero `action_effects` row).
- **(b)** Out-of-scope target (and `ExecutionMode::Live`, inactive window, and `params.hostname` spoofing) refused before adapter invocation (counting adapter asserts invocation count `== 0`).
- **(c)** Over-budget (`steps_used >= budget_steps`), inactive run status, and stopped (`stop_signal == true`, including DB-side concurrent stop under `FOR UPDATE`) runs refused before adapter invocation, and duplicate `(run_id, idempotency_key)` fails closed with `Fail::Conflict("duplicate_idempotency_key")` without replay.
- **(d)** Admitted `http_probe` produces one `execution.action_effects` row, one append-only `trajectory.campaign_events` (`EFFECT`) row, and increments `steps_used` by 1.
- **(e)** `EphemeralSecret` prints `[REDACTED]` in `Debug`, has no `Serialize` impl, wipes bytes on `Drop`, rejects non-opaque `custody_secret_ref` before SQL, and never leaks into request/effect/event outputs.
- **(f)** SQL `UPDATE`, `DELETE`, and `TRUNCATE` on `trajectory.campaign_events` raise `campaign_events_append_only` (and `dw_m1_broker` remains compatible with `qualify_owner` / `qualify_runtime`).

### Handoff preconditions for `DW-M1-R1a-IMPL`

- **Base**: committed `DW-M1-R1a` DESIGN head on branch `m1-resequence` (containing this spec).
- **Editable map**: exactly §6.2 above (do not redesign; keep machine-local execution prompts in the PR description per `AGENTS.md`).
- **Required verification commands**: `cargo test --test capability_broker`, `cargo fmt -- --check`, `cargo clippy --all-targets --features fixture-supervisor,operator-tooling -- -D warnings`, `python scripts/check_structure.py`, `python scripts/check_dependencies.py`, `python scripts/check_file_loc.py --base <DESIGN_HEAD>`, and required CI gates. Zero live targets.
