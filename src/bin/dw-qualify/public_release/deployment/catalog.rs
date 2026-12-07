//! Read-only cluster ownership checks and worker-side PostgreSQL 0041 catalog + 7-login probes.

pub(super) use super::catalog_probes::{
    DEV_ACTIVE_STATE_CHECKS, DEV_CURRENT_GRANTS_SQL, verify_dev_reusable_state,
};
use super::catalog_probes::{connect_login, probe_login_capabilities, verify_zero_count};
use super::catalog_procs::{extract_required_bool, verify_29_procs_and_acls};
use super::input::{DRes, DeployEnv, DeployError, DeployStatus};
use super::probe_worker::run_bounded_pg_probe;
use super::process::{OperationBudget, ReadonlyPsqlQuery, run_psql_readonly_query};
use super::provision_custody::{CANONICAL_ROLE_SPECS, OwnerCustodyDoc, validate_custody_binding};
use postgres::Client;
use std::collections::BTreeMap;

const EMPTY_TABLES: [&str; 10] = [
    "mission.missions",
    "execution.autonomous_control",
    "execution.autonomous_runs",
    "execution.https_loop_steps",
    "execution.live_effect_control",
    "execution.live_effect_events",
    "cognition.reasoning_decisions",
    "trajectory.reasoning_history",
    "execution.live_qualifications",
    "execution.live_https_results",
];

const MANAGED_SCHEMAS_SQL: &str = "('mission','trajectory','cognition','execution','terrain')";

fn collect_exact_role_names(doc: &OwnerCustodyDoc, err_status: DeployStatus) -> DRes<Vec<&str>> {
    let mut roles = Vec::with_capacity(7);
    roles.push(doc.admin_role.as_str());
    for spec in &CANONICAL_ROLE_SPECS {
        let login = doc
            .logins
            .get(spec.key)
            .ok_or_else(|| DeployError::at(err_status, "missing_custody_login"))?;
        roles.push(login.role.as_str());
    }
    Ok(roles)
}

fn verify_cluster_and_ownership_via_psql(
    env: &DeployEnv,
    doc: &OwnerCustodyDoc,
    err_status: DeployStatus,
    budget: OperationBudget,
) -> DRes<()> {
    let exact_roles = collect_exact_role_names(doc, err_status)?;
    let query = ReadonlyPsqlQuery::ClusterOwnership {
        database: &doc.database,
        admin_role: &doc.admin_role,
        exact_roles: &exact_roles,
    };
    let out =
        run_psql_readonly_query(&env.pg_container, &doc.database, query, budget).map_err(|e| {
            if e.status == DeployStatus::Unknown {
                e
            } else {
                DeployError::at(err_status, e.reason)
            }
        })?;
    let mut seen = 0usize;
    for line in out.lines().map(str::trim).filter(|l| !l.is_empty()) {
        seen += 1;
        match line {
            "ext:0" | "db_bad:0" | "db_missing:0" | "role_cnt:7" | "grp_bad:0" | "grp_cnt:6"
            | "grp_conn:0" => {}
            _ => {
                return Err(DeployError::at(
                    err_status,
                    format!("catalog_cluster_mismatch:{line}"),
                ));
            }
        }
    }
    if seen != 7 {
        return Err(DeployError::at(err_status, "catalog_cluster_incomplete"));
    }
    Ok(())
}

fn verify_object_owners(
    client: &mut Client,
    admin_role: &str,
    err_status: DeployStatus,
) -> DRes<()> {
    let owner_sql = format!(
        "SELECT (\
         (SELECT count(*) FROM pg_catalog.pg_namespace WHERE nspname IN {MANAGED_SCHEMAS_SQL}) = 5 AND \
         (SELECT count(*) FROM pg_catalog.pg_namespace WHERE nspname IN {MANAGED_SCHEMAS_SQL} AND pg_catalog.pg_get_userbyid(nspowner) <> $1) = 0 AND \
         (SELECT count(*) FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname IN {MANAGED_SCHEMAS_SQL} AND c.relkind IN ('r','v','p','m','S') AND pg_catalog.pg_get_userbyid(c.relowner) <> $1) = 0 AND \
         (SELECT count(*) FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid=p.pronamespace WHERE n.nspname IN {MANAGED_SCHEMAS_SQL} AND pg_catalog.pg_get_userbyid(p.proowner) <> $1) = 0)"
    );
    let row = client
        .query_one(&owner_sql, &[&admin_role])
        .map_err(|_| DeployError::at(err_status, "catalog_owner_query_failed"))?;
    let ok = extract_required_bool(&row, 0, err_status, "catalog_owner_query_failed")?;
    if !ok {
        return Err(DeployError::at(err_status, "catalog_object_owner_mismatch"));
    }
    Ok(())
}

fn verify_login_attributes(
    client: &mut Client,
    role: &str,
    key: &str,
    err_status: DeployStatus,
) -> DRes<()> {
    let row = client
        .query_one(
            "SELECT NOT rolsuper AND rolcanlogin AND rolinherit \
             AND NOT rolcreatedb AND NOT rolcreaterole \
             AND NOT rolreplication AND NOT rolbypassrls \
             FROM pg_catalog.pg_roles WHERE rolname = $1",
            &[&role],
        )
        .map_err(|_| DeployError::at(err_status, format!("role_attr_query_failed:{key}")))?;
    let ok = extract_required_bool(
        &row,
        0,
        err_status,
        &format!("role_attr_query_failed:{key}"),
    )?;
    if !ok {
        return Err(DeployError::at(
            err_status,
            format!("role_privileges_unsafe:{key}"),
        ));
    }
    Ok(())
}

fn verify_no_direct_memberships(
    client: &mut Client,
    role: &str,
    err_status: DeployStatus,
    fail_reason: &str,
) -> DRes<()> {
    let rows = client
        .query(
            "SELECT r.rolname \
             FROM pg_catalog.pg_auth_members m \
             JOIN pg_catalog.pg_roles r ON r.oid = m.roleid \
             JOIN pg_catalog.pg_roles mem ON mem.oid = m.member \
             WHERE mem.rolname = $1",
            &[&role],
        )
        .map_err(|_| DeployError::at(err_status, "role_membership_query_failed"))?;
    if !rows.is_empty() {
        return Err(DeployError::at(err_status, fail_reason));
    }
    Ok(())
}

fn verify_runtime_login_membership(
    client: &mut Client,
    role: &str,
    key: &str,
    expected_group: &str,
    err_status: DeployStatus,
) -> DRes<()> {
    let rows = client
        .query(
            "SELECT r.rolname, m.admin_option, m.inherit_option, m.set_option \
             FROM pg_catalog.pg_auth_members m \
             JOIN pg_catalog.pg_roles r ON r.oid = m.roleid \
             JOIN pg_catalog.pg_roles mem ON mem.oid = m.member \
             WHERE mem.rolname = $1",
            &[&role],
        )
        .map_err(|_| DeployError::at(err_status, "role_membership_query_failed"))?;
    if rows.len() != 1 {
        return Err(DeployError::at(
            err_status,
            format!("role_membership_mismatch:{key}"),
        ));
    }
    verify_membership_row(&rows[0], key, expected_group, err_status)
}

fn verify_membership_row(
    row: &postgres::Row,
    key: &str,
    expected_group: &str,
    err_status: DeployStatus,
) -> DRes<()> {
    let grp: String = row
        .try_get(0)
        .map_err(|_| DeployError::at(err_status, "role_membership_query_failed"))?;
    let admin_opt = extract_required_bool(row, 1, err_status, "role_membership_query_failed")?;
    let inherit_opt = extract_required_bool(row, 2, err_status, "role_membership_query_failed")?;
    let set_opt = extract_required_bool(row, 3, err_status, "role_membership_query_failed")?;
    if grp != expected_group {
        return Err(DeployError::at(
            err_status,
            format!("role_membership_mismatch:{key}"),
        ));
    }
    if (admin_opt, inherit_opt, set_opt) != (false, true, true) {
        return Err(DeployError::at(
            err_status,
            format!("role_membership_options_mismatch:{key}"),
        ));
    }
    Ok(())
}

fn verify_runtime_principal(
    client: &mut Client,
    doc: &OwnerCustodyDoc,
    spec: &super::provision_custody::CanonicalRoleSpec,
    err_status: DeployStatus,
) -> DRes<()> {
    let login = doc
        .logins
        .get(spec.key)
        .ok_or_else(|| DeployError::at(err_status, "missing_custody_login"))?;
    verify_login_attributes(client, &login.role, spec.key, err_status)?;
    verify_runtime_login_membership(client, &login.role, spec.key, spec.group, err_status)?;
    verify_no_direct_memberships(
        client,
        spec.group,
        err_status,
        &format!("canonical_group_parent_membership:{}", spec.group),
    )
}

fn verify_roles_and_object_owners(
    client: &mut Client,
    doc: &OwnerCustodyDoc,
    err_status: DeployStatus,
) -> DRes<()> {
    verify_object_owners(client, &doc.admin_role, err_status)?;
    verify_login_attributes(client, &doc.admin_role, "admin", err_status)?;
    verify_no_direct_memberships(
        client,
        &doc.admin_role,
        err_status,
        "admin_membership_unexpected",
    )?;
    for spec in &CANONICAL_ROLE_SPECS {
        verify_runtime_principal(client, doc, spec, err_status)?;
    }
    Ok(())
}

fn verify_zero_rows(client: &mut Client, err_status: DeployStatus) -> DRes<()> {
    for tbl in EMPTY_TABLES {
        verify_zero_count(
            client,
            &format!("SELECT count(*) FROM {tbl}"),
            &[],
            err_status,
            "empty_table_check_failed",
            tbl,
            "table_not_empty",
        )?;
    }
    Ok(())
}

fn verify_admin_session(
    admin: &mut Client,
    doc: &OwnerCustodyDoc,
    err_status: DeployStatus,
) -> DRes<()> {
    let row = admin
        .query_one("SELECT session_user::text, current_database()::text", &[])
        .map_err(|_| DeployError::at(err_status, "admin_identity_probe_failed"))?;
    let pair = (|| -> Result<(String, String), postgres::Error> {
        Ok((row.try_get(0)?, row.try_get(1)?))
    })()
    .map_err(|_| DeployError::at(err_status, "admin_identity_probe_failed"))?;
    if pair != (doc.admin_role.clone(), doc.database.clone()) {
        return Err(DeployError::at(err_status, "admin_identity_mismatch"));
    }
    Ok(())
}

fn verify_admin_and_state<F>(
    doc: &OwnerCustodyDoc,
    err_status: DeployStatus,
    state_check: &F,
) -> DRes<()>
where
    F: Fn(&mut Client) -> DRes<()>,
{
    let mut admin = connect_login(&doc.admin_dsn, "admin", err_status)?;
    verify_admin_session(&mut admin, doc, err_status)?;
    verify_roles_and_object_owners(&mut admin, doc, err_status)?;
    verify_29_procs_and_acls(&mut admin, doc, err_status)?;
    state_check(&mut admin)
}

fn run_admin_and_login_probes<F>(
    doc: &OwnerCustodyDoc,
    err_status: DeployStatus,
    state_check: F,
) -> DRes<BTreeMap<String, String>>
where
    F: Fn(&mut Client) -> DRes<()>,
{
    verify_admin_and_state(doc, err_status, &state_check)?;
    let mut out = BTreeMap::from([("admin".to_owned(), doc.admin_role.clone())]);
    out.extend(probe_login_capabilities(doc, err_status)?);
    let mut admin_post = connect_login(&doc.admin_dsn, "admin_post", err_status)?;
    state_check(&mut admin_post)?;
    Ok(out)
}

/// Runs compatible admin catalog, active-state/grant, and 7-login probes for dev reuse.
pub(super) fn execute_compatible_pg_probe(
    doc: &OwnerCustodyDoc,
    err_status: DeployStatus,
    now_ms: i64,
) -> DRes<BTreeMap<String, String>> {
    run_admin_and_login_probes(doc, err_status, |c| {
        verify_dev_reusable_state(c, err_status, now_ms)
    })
}

/// Runs all direct synchronous PostgreSQL catalog and login probes inside the bounded probe child.
pub(super) fn execute_direct_pg_probe(
    doc: &OwnerCustodyDoc,
    err_status: DeployStatus,
) -> DRes<BTreeMap<String, String>> {
    run_admin_and_login_probes(doc, err_status, |c| verify_zero_rows(c, err_status))
}

pub(super) fn verify_compatible_catalog_preamble(
    env: &DeployEnv,
    doc: &OwnerCustodyDoc,
    err_status: DeployStatus,
    budget: OperationBudget,
) -> DRes<()> {
    validate_custody_binding(env, doc, None, err_status)?;
    verify_cluster_and_ownership_via_psql(env, doc, err_status, budget)
}

pub(super) fn verify_catalog_and_logins(
    env: &DeployEnv,
    doc: &OwnerCustodyDoc,
    err_status: DeployStatus,
    budget: OperationBudget,
) -> DRes<BTreeMap<String, String>> {
    verify_compatible_catalog_preamble(env, doc, err_status, budget)?;
    run_bounded_pg_probe(env, doc, err_status, budget)
}
