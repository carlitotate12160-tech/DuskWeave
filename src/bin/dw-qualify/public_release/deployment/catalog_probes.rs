//! Direct TCP login capability, runtime owner qualification, and sibling 42501 refusal probes.

use super::catalog_procs::extract_required_bool;
use super::input::{DRes, DeployError, DeployStatus};
use super::provision_custody::{CANONICAL_ROLE_SPECS, OwnerCustodyDoc};
use postgres::error::SqlState;
use postgres::{Client, Config, GenericClient, NoTls};
use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;
use std::time::Duration;

pub(super) fn connect_login(dsn: &str, role_key: &str, err_status: DeployStatus) -> DRes<Client> {
    let mut cfg = Config::from_str(dsn)
        .map_err(|_| DeployError::at(err_status, format!("pg_dsn_parse_failed:{role_key}")))?;
    cfg.connect_timeout(Duration::from_secs(5));
    cfg.options("-c statement_timeout=15000 -c lock_timeout=5000");
    cfg.connect(NoTls)
        .map_err(|_| DeployError::at(err_status, format!("pg_login_connect_failed:{role_key}")))
}

fn owner_role_for_key(key: &str) -> Option<&'static str> {
    match key {
        "broker" => Some("dw_m1_broker"),
        "cognition" => Some("dw_m1_cognition"),
        "history" => Some("dw_m1_trajectory"),
        "stop" => Some("dw_m1_stop_writer"),
        _ => None,
    }
}

fn qualify_runtime_owner(client: &mut Client, key: &str, err_status: DeployStatus) -> DRes<()> {
    if key == "core" {
        return duskweave::postgres_mission::qualify_runtime(client)
            .map_err(|_| DeployError::at(err_status, "runtime_qualify_failed:core"));
    }
    if key == "terrain" {
        return duskweave::postgres_m1_terrain::qualify_terrain(client)
            .map_err(|_| DeployError::at(err_status, "runtime_qualify_failed:terrain"));
    }
    let owner = owner_role_for_key(key).ok_or_else(|| {
        DeployError::at(err_status, format!("runtime_qualify_unknown_role:{key}"))
    })?;
    duskweave::m1_reasoning::postgres::qualify_owner(client, owner)
        .map_err(|_| DeployError::at(err_status, format!("runtime_qualify_failed:{key}")))?;
    if key == "history" {
        duskweave::postgres_terrain_history::qualify_terrain_trajectory(client)
            .map_err(|_| DeployError::at(err_status, "runtime_qualify_failed:history_terrain"))?;
    }
    Ok(())
}

fn verify_login_session(
    client: &mut Client,
    role: &str,
    database: &str,
    key: &str,
    err_status: DeployStatus,
) -> DRes<()> {
    let id_row = client
        .query_one(
            "SELECT session_user::text, current_user::text, current_database()::text",
            &[],
        )
        .map_err(|_| DeployError::at(err_status, format!("login_identity_probe_failed:{key}")))?;
    let su: String = id_row
        .try_get(0)
        .map_err(|_| DeployError::at(err_status, format!("login_identity_probe_failed:{key}")))?;
    let cu: String = id_row
        .try_get(1)
        .map_err(|_| DeployError::at(err_status, format!("login_identity_probe_failed:{key}")))?;
    let db: String = id_row
        .try_get(2)
        .map_err(|_| DeployError::at(err_status, format!("login_identity_probe_failed:{key}")))?;
    if (su.as_str(), cu.as_str(), db.as_str()) != (role, role, database) {
        return Err(DeployError::at(
            err_status,
            format!("login_session_mismatch:{key}"),
        ));
    }
    Ok(())
}

pub(super) fn probe_single_login(
    doc: &OwnerCustodyDoc,
    key: &str,
    err_status: DeployStatus,
) -> DRes<String> {
    let login = doc
        .logins
        .get(key)
        .ok_or_else(|| DeployError::at(err_status, "missing_custody_login"))?;
    let mut c = connect_login(&login.dsn, key, err_status)?;
    verify_login_session(&mut c, &login.role, &doc.database, key, err_status)?;
    qualify_runtime_owner(&mut c, key, err_status)?;
    probe_one_role_acl(&mut c, key, err_status)?;
    Ok(login.role.clone())
}

pub(super) fn probe_login_capabilities(
    doc: &OwnerCustodyDoc,
    err_status: DeployStatus,
) -> DRes<BTreeMap<String, String>> {
    let mut probed = BTreeMap::new();
    let mut tested_roles = BTreeSet::new();
    for spec in &CANONICAL_ROLE_SPECS {
        let role = probe_single_login(doc, spec.key, err_status)?;
        tested_roles.insert(spec.key.to_owned());
        probed.insert(spec.key.to_owned(), role);
    }
    if tested_roles.len() != CANONICAL_ROLE_SPECS.len() {
        return Err(DeployError::at(err_status, "incomplete_login_probes"));
    }
    Ok(probed)
}

fn is_insufficient_priv(err: &postgres::Error) -> bool {
    err.as_db_error()
        .is_some_and(|db| *db.code() == SqlState::INSUFFICIENT_PRIVILEGE)
}

fn assert_insufficient_priv(
    err: &postgres::Error,
    tag: &str,
    err_status: DeployStatus,
) -> DRes<()> {
    if is_insufficient_priv(err) {
        Ok(())
    } else {
        Err(DeployError::at(
            err_status,
            format!("unexpected_acl_error:{tag}"),
        ))
    }
}

fn expect_acl_denied<T>(
    res: Result<T, postgres::Error>,
    allowed_tag: &str,
    err_tag: &str,
    err_status: DeployStatus,
) -> DRes<()> {
    match res {
        Ok(_) => Err(DeployError::at(err_status, allowed_tag.to_owned())),
        Err(e) => assert_insufficient_priv(&e, err_tag, err_status),
    }
}

fn check_broker_probe(
    key: &str,
    res: Result<postgres::Row, postgres::Error>,
    err_status: DeployStatus,
) -> DRes<()> {
    if key != "broker" {
        return expect_acl_denied(
            res,
            &format!("sibling_broker_allowed:{key}"),
            key,
            err_status,
        );
    }
    let row = res
        .map_err(|e| DeployError::at(err_status, format!("broker_probe_failed:{:?}", e.code())))?;
    if extract_required_bool(&row, 0, err_status, "broker_probe_null")? {
        return Err(DeployError::at(err_status, "broker_probe_unexpected_true"));
    }
    Ok(())
}

fn check_broker_terrain_view_probe<T>(
    key: &str,
    res: Result<T, postgres::Error>,
    err_status: DeployStatus,
) -> DRes<()> {
    if key != "broker" {
        return expect_acl_denied(
            res,
            &format!("sibling_terrain_view_allowed:{key}"),
            key,
            err_status,
        );
    }
    let Err(e) = res else {
        return Err(DeployError::at(
            err_status,
            "broker_terrain_view_probe_unexpected_ok",
        ));
    };
    let Some(db) = e.as_db_error() else {
        return Err(DeployError::at(
            err_status,
            "broker_terrain_view_probe_non_db_error",
        ));
    };
    if *db.code() == SqlState::RAISE_EXCEPTION && db.message() == "terrain_view_query_refused" {
        return Ok(());
    }
    let code = db.code().code();
    Err(DeployError::at(
        err_status,
        format!("broker_terrain_view_probe_unexpected_error:{code}"),
    ))
}

fn check_terrain_probe<T>(
    key: &str,
    res: Result<T, postgres::Error>,
    err_status: DeployStatus,
) -> DRes<()> {
    if key != "terrain" {
        return expect_acl_denied(
            res,
            &format!("sibling_terrain_allowed:{key}"),
            key,
            err_status,
        );
    }
    let Err(e) = res else {
        return Err(DeployError::at(err_status, "terrain_probe_unexpected_ok"));
    };
    let Some(db) = e.as_db_error() else {
        return Err(DeployError::at(err_status, "terrain_probe_non_db_error"));
    };
    if *db.code() == SqlState::RAISE_EXCEPTION && db.message() == "terrain_request_refused" {
        return Ok(());
    }
    let code = db.code().code();
    Err(DeployError::at(
        err_status,
        format!("terrain_probe_unexpected_error:{code}"),
    ))
}

fn run_ro_probe_tx<F>(
    client: &mut Client,
    tag: &str,
    err_status: DeployStatus,
    probe: F,
) -> DRes<()>
where
    F: FnOnce(&mut postgres::Transaction<'_>) -> DRes<()>,
{
    let mut tx = client
        .transaction()
        .map_err(|_| DeployError::at(err_status, format!("pg_tx_{tag}_failed")))?;
    probe(&mut tx)?;
    tx.rollback()
        .map_err(|_| DeployError::at(err_status, format!("pg_rollback_{tag}_failed")))
}

fn probe_one_role_acl(client: &mut Client, key: &str, err_status: DeployStatus) -> DRes<()> {
    run_ro_probe_tx(client, "broker", err_status, |tx| {
        let res = tx.query_one(
            "SELECT execution.inference_profile_matches('{}'::jsonb)",
            &[],
        );
        check_broker_probe(key, res, err_status)
    })?;
    run_ro_probe_tx(client, "broker_terrain_view", err_status, |tx| {
        let res = tx.query_one("SELECT terrain.current_dns_context_view('{}'::jsonb)", &[]);
        check_broker_terrain_view_probe(key, res, err_status)
    })?;
    run_ro_probe_tx(client, "priv", err_status, |tx| {
        let res = tx.query_one(
            "SELECT execution.private_live_https_result_shape('{}'::jsonb, '{}'::jsonb, 'none', 0::bigint)",
            &[],
        );
        expect_acl_denied(
            res,
            &format!("private_fn_exposed:{key}"),
            "private",
            err_status,
        )
    })?;
    run_ro_probe_tx(client, "terrain", err_status, |tx| {
        if key == "terrain" {
            tx.batch_execute(
                "SET LOCAL transaction_isolation = 'serializable'; SET LOCAL synchronous_commit = 'on';",
            )
            .map_err(|_| DeployError::at(err_status, "terrain_tx_config_failed"))?;
        }
        let res = tx.query(
            "SELECT terrain.accept_https_observation('{}'::jsonb, repeat('0', 64), '{}'::jsonb, '00000000-0000-0000-0000-000000000000'::uuid)",
            &[],
        );
        check_terrain_probe(key, res, err_status)
    })
}

pub(super) const DEV_ACTIVE_STATE_CHECKS: [(&str, &str); 4] = [
    (
        "SELECT count(*) FROM execution.autonomous_control WHERE status = 'running'",
        "active_autonomous_control_present",
    ),
    (
        "SELECT count(*) FROM execution.session_fences WHERE phase <> 'idle' OR operation_id IS NOT NULL",
        "active_session_fence_present",
    ),
    (
        "SELECT count(*) FROM execution.https_loop_steps WHERE status IN ('pending','decision_running','decision_completed','acquisition_pending','acquisition_running') OR protection_state = 'protected'",
        "active_or_protected_https_steps_present",
    ),
    (
        "SELECT count(*) FROM execution.live_effect_control WHERE phase <> 'closed' OR NOT disposal_confirmed",
        "active_or_unconfirmed_effect_control_present",
    ),
];

pub(super) const DEV_CURRENT_GRANTS_SQL: &str = "SELECT count(*) FROM execution.live_qualifications WHERE valid_until_ms > LEAST($1, floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint)";

pub(super) fn verify_zero_count<C: GenericClient>(
    client: &mut C,
    sql: &str,
    params: &[&(dyn postgres::types::ToSql + Sync)],
    err_status: DeployStatus,
    query_prefix: &str,
    tag: &str,
    nz_prefix: &str,
) -> DRes<()> {
    let cnt: i64 = client
        .query_one(sql, params)
        .and_then(|row| row.try_get(0))
        .map_err(|_| DeployError::at(err_status, format!("{query_prefix}:{tag}")))?;
    if cnt != 0 {
        return Err(DeployError::at(
            err_status,
            if nz_prefix.is_empty() {
                tag.to_owned()
            } else {
                format!("{nz_prefix}:{tag}")
            },
        ));
    }
    Ok(())
}

pub(super) fn verify_dev_reusable_state<C: GenericClient>(
    client: &mut C,
    err_status: DeployStatus,
    now_ms: i64,
) -> DRes<()> {
    for (sql, reason) in DEV_ACTIVE_STATE_CHECKS {
        verify_zero_count(
            client,
            sql,
            &[],
            err_status,
            "dev_state_check_failed",
            reason,
            "",
        )?;
    }
    verify_zero_count(
        client,
        DEV_CURRENT_GRANTS_SQL,
        &[&now_ms],
        err_status,
        "dev_state_check_failed",
        "current_qualification_grant_present",
        "",
    )
}
