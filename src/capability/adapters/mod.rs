//! Capability adapters composition boundary and restricted-role PostgreSQL Broker store.
pub mod http_probe;

use super::broker_dispatch::effect_status_str;
use super::{
    ActionEffect, AdmittedActionRequest, BrokerStore, CapabilityRegistry, RawActionRequest,
    ReserveOutcome,
};
use crate::{Fail, Res};
use postgres::error::SqlState;
use postgres::{Client, Row};
use serde_json::Value;
use uuid::Uuid;

/// Composition-root registry containing statically compiled, admitted capabilities only.
pub fn stock_registry() -> CapabilityRegistry {
    let mut registry = CapabilityRegistry::new();
    let _ = registry.register(Box::new(http_probe::HttpProbeAdapter));
    registry
}

/// No-op `BrokerStore` for pre-0043 schema compatibility in retained fixture loops.
pub struct MemoryBrokerStore;

impl BrokerStore for MemoryBrokerStore {
    fn record_refused_request(
        &mut self,
        _: &RawActionRequest,
        _: &str,
        _: &str,
        _: &str,
        _: &Value,
    ) -> Res<()> {
        Ok(())
    }

    fn reserve_admitted_request(
        &mut self,
        _: &AdmittedActionRequest,
        _: &Value,
    ) -> Res<ReserveOutcome> {
        Ok(ReserveOutcome::Admitted { steps_used: 1 })
    }

    fn record_effect_and_event(
        &mut self,
        _: &AdmittedActionRequest,
        _: Uuid,
        _: &ActionEffect,
        _: &Value,
        _: &Value,
    ) -> Res<()> {
        Ok(())
    }
}

/// Read durable run budget/stop tuple if `0043` is applied and `run_id` is registered.
pub fn lookup_campaign_run(conn: &mut Client, run_id: Uuid) -> Res<Option<(i32, i32, bool)>> {
    let has_port: bool = conn
        .query_one(
            "SELECT pg_catalog.to_regprocedure('execution.broker_reserve_action(uuid,uuid,text,text,jsonb,text,text,uuid,jsonb)') IS NOT NULL",
            &[],
        )
        .map_err(|_| Fail::Store("fixture_reserve_unknown"))?
        .get(0);
    if !has_port {
        return Ok(None);
    }
    let row = conn
        .query_opt(
            "SELECT budget_steps, steps_used, stop_signal FROM execution.campaign_runs WHERE run_id=$1",
            &[&run_id],
        )
        .map_err(|_| Fail::Store("fixture_reserve_unknown"))?;
    Ok(row.map(|r| (r.get(0), r.get(1), r.get(2))))
}

pub struct PgBrokerStore {
    client: Client,
}

impl PgBrokerStore {
    pub fn new(client: Client) -> Self {
        Self { client }
    }
}

impl BrokerStore for PgBrokerStore {
    fn record_refused_request(
        &mut self,
        raw: &RawActionRequest,
        canonical_target: &str,
        reason: &str,
        event_kind: &str,
        event_payload: &Value,
    ) -> Res<()> {
        let mut tx = self
            .client
            .transaction()
            .map_err(|_| Fail::Store("refusal_record_unknown"))?;
        let event_id = Uuid::new_v4();
        tx.execute(
            "SELECT execution.broker_record_refusal($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)",
            &[
                &raw.request_id,
                &raw.run_id,
                &raw.capability_id,
                &canonical_target,
                &raw.params,
                &raw.custody_secret_ref,
                &raw.idempotency_key,
                &reason,
                &event_id,
                &event_kind,
                event_payload,
            ],
        )
        .map_err(|err| classify_sql_err(&err, "refusal_record_unknown"))?;
        tx.commit()
            .map_err(|err| classify_sql_err(&err, "refusal_record_unknown"))
    }

    fn reserve_admitted_request(
        &mut self,
        req: &AdmittedActionRequest,
        refusal_payload: &Value,
    ) -> Res<ReserveOutcome> {
        let mut tx = self
            .client
            .transaction()
            .map_err(|_| Fail::Store("reserve_unknown"))?;
        let event_id = Uuid::new_v4();
        let cap_id = req.capability_id();
        let target = req.target();
        let secret_ref = req.custody_secret_ref();
        let key = req.idempotency_key();
        let row = tx
            .query_one(
                "SELECT admitted, refused_reason, steps_used \
                 FROM execution.broker_reserve_action($1,$2,$3,$4,$5,$6,$7,$8,$9)",
                &[
                    &req.request_id(),
                    &req.run_id(),
                    &cap_id,
                    &target,
                    req.params(),
                    &secret_ref,
                    &key,
                    &event_id,
                    refusal_payload,
                ],
            )
            .map_err(|err| classify_sql_err(&err, "reserve_unknown"))?;
        tx.commit()
            .map_err(|err| classify_sql_err(&err, "reserve_unknown"))?;
        decode_reserve_row(&row)
    }

    fn record_effect_and_event(
        &mut self,
        req: &AdmittedActionRequest,
        effect_id: Uuid,
        effect: &ActionEffect,
        detail: &Value,
        event_payload: &Value,
    ) -> Res<()> {
        let mut tx = self
            .client
            .transaction()
            .map_err(|_| Fail::Store("commit_unknown"))?;
        let status = effect_status_str(effect);
        let event_id = Uuid::new_v4();
        tx.execute(
            "SELECT execution.broker_record_effect($1,$2,$3,$4,$5,$6,$7)",
            &[
                &effect_id,
                &req.request_id(),
                &req.run_id(),
                &status,
                detail,
                &event_id,
                event_payload,
            ],
        )
        .map_err(|_| Fail::Store("commit_unknown"))?;
        tx.commit().map_err(|_| Fail::Store("commit_unknown"))
    }
}

fn decode_reserve_row(row: &Row) -> Res<ReserveOutcome> {
    let admitted: bool = row.try_get(0).map_err(|_| Fail::Store("reserve_decode"))?;
    let reason: Option<String> = row.try_get(1).map_err(|_| Fail::Store("reserve_decode"))?;
    let steps_used: i32 = row.try_get(2).map_err(|_| Fail::Store("reserve_decode"))?;
    if admitted {
        return Ok(ReserveOutcome::Admitted { steps_used });
    }
    Ok(ReserveOutcome::Refused(map_reserve_refusal(
        reason.as_deref(),
    )))
}

fn map_reserve_refusal(reason: Option<&str>) -> &'static str {
    const KNOWN: &[&str] = &[
        "live_mode_forbidden",
        "run_not_active",
        "budget_exhausted",
        "stop_signal_active",
    ];
    reason
        .and_then(|r| KNOWN.iter().copied().find(|k| *k == r))
        .unwrap_or("reserve_refused")
}

fn classify_sql_err(err: &postgres::Error, fallback: &'static str) -> Fail {
    if err.code() == Some(&SqlState::UNIQUE_VIOLATION) {
        return Fail::Conflict("duplicate_idempotency_key");
    }
    match err.as_db_error().map(|db| db.message()) {
        Some("run_not_found") => Fail::State("run_not_found"),
        Some("broker_actor_refused") => Fail::State("broker_actor_refused"),
        _ => Fail::Store(fallback),
    }
}
