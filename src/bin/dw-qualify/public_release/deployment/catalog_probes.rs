//! Direct TCP login capability and sibling 42501 refusal probes over postgres::Client.

use super::input::{DRes, DeployError, DeployStatus};
use super::provision_custody::{CANONICAL_ROLE_SPECS, OwnerCustodyDoc};
use postgres::error::SqlState;
use postgres::{Client, Config, NoTls};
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
    let id_row = c
        .query_one(
            "SELECT session_user::text, current_user::text, current_database()::text",
            &[],
        )
        .map_err(|_| DeployError::at(err_status, format!("login_identity_probe_failed:{key}")))?;
    let actual: (String, String, String) = (id_row.get(0), id_row.get(1), id_row.get(2));
    if actual != (login.role.clone(), login.role.clone(), doc.database.clone()) {
        return Err(DeployError::at(
            err_status,
            format!("login_session_mismatch:{key}"),
        ));
    }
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
    if row.get::<_, bool>(0) {
        return Err(DeployError::at(err_status, "broker_probe_unexpected_true"));
    }
    Ok(())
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
