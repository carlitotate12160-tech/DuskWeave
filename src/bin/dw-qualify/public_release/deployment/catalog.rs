//! Read-only cluster ownership checks and worker-side PostgreSQL 0041 catalog + 7-login probes.

use super::catalog_probes::{connect_login, probe_login_capabilities};
use super::catalog_procs::verify_29_procs_and_acls;
use super::input::{DRes, DeployEnv, DeployError, DeployStatus};
use super::probe_worker::run_bounded_pg_probe;
use super::process::{OperationBudget, ReadonlyPsqlQuery, run_psql_readonly_query};
use super::provision_custody::{CANONICAL_ROLE_SPECS, OwnerCustodyDoc};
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
    let out = run_psql_readonly_query(&env.pg_container, &doc.database, query, budget)
        .map_err(|e| DeployError::at(err_status, e.reason))?;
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
    let ok: bool = row
        .try_get(0)
        .map_err(|_| DeployError::at(err_status, "catalog_owner_query_failed"))?;
    if !ok {
        return Err(DeployError::at(err_status, "catalog_object_owner_mismatch"));
    }
    Ok(())
}

fn check_role_membership(
    client: &mut Client,
    role: &str,
    grp: &str,
    expected: bool,
    err_status: DeployStatus,
    fail_tag: &str,
) -> DRes<()> {
    let mem: bool = client
        .query_one(
            "SELECT pg_catalog.pg_has_role($1, $2, 'MEMBER')",
            &[&role, &grp],
        )
        .map_err(|_| DeployError::at(err_status, "role_membership_query_failed"))?
        .get(0);
    if mem != expected {
        return Err(DeployError::at(err_status, fail_tag.to_owned()));
    }
    Ok(())
}

fn verify_one_custody_login(
    client: &mut Client,
    doc: &OwnerCustodyDoc,
    key: &str,
    expected_group: &str,
    groups: &[&str],
    err_status: DeployStatus,
) -> DRes<()> {
    let login = doc
        .logins
        .get(key)
        .ok_or_else(|| DeployError::at(err_status, "missing_custody_login"))?;
    let r = client
        .query_one(
            "SELECT NOT rolsuper AND rolcanlogin AND NOT rolcreatedb AND NOT rolcreaterole \
             AND NOT rolreplication AND NOT rolbypassrls FROM pg_catalog.pg_roles WHERE rolname = $1",
            &[&login.role],
        )
        .map_err(|_| DeployError::at(err_status, format!("role_attr_query_failed:{key}")))?;
    if !r.get::<_, bool>(0) {
        return Err(DeployError::at(
            err_status,
            format!("role_privileges_unsafe:{key}"),
        ));
    }
    for grp in groups {
        let tag = format!("role_membership_mismatch:{key}");
        check_role_membership(
            client,
            &login.role,
            grp,
            *grp == expected_group,
            err_status,
            &tag,
        )?;
    }
    Ok(())
}

fn verify_roles_and_object_owners(
    client: &mut Client,
    doc: &OwnerCustodyDoc,
    err_status: DeployStatus,
) -> DRes<()> {
    verify_object_owners(client, &doc.admin_role, err_status)?;
    let groups: Vec<&str> = CANONICAL_ROLE_SPECS.iter().map(|s| s.group).collect();
    for spec in &CANONICAL_ROLE_SPECS {
        verify_one_custody_login(client, doc, spec.key, spec.group, &groups, err_status)?;
    }
    for grp in &groups {
        check_role_membership(
            client,
            &doc.admin_role,
            grp,
            false,
            err_status,
            "admin_has_canonical_group",
        )?;
    }
    Ok(())
}

fn verify_zero_rows(client: &mut Client, err_status: DeployStatus) -> DRes<()> {
    for tbl in EMPTY_TABLES {
        let q = format!("SELECT count(*) FROM {tbl}");
        let cnt: i64 = client
            .query_one(&q, &[])
            .map(|r| r.get(0))
            .map_err(|_| DeployError::at(err_status, format!("empty_table_check_failed:{tbl}")))?;
        if cnt != 0 {
            return Err(DeployError::at(
                err_status,
                format!("table_not_empty:{tbl}"),
            ));
        }
    }
    Ok(())
}

fn verify_admin_catalog(doc: &OwnerCustodyDoc, err_status: DeployStatus) -> DRes<()> {
    let mut admin = connect_login(&doc.admin_dsn, "admin", err_status)?;
    let row = admin
        .query_one("SELECT session_user::text, current_database()::text", &[])
        .map_err(|_| DeployError::at(err_status, "admin_identity_probe_failed"))?;
    let su: (String, String) = (row.get(0), row.get(1));
    if su != (doc.admin_role.clone(), doc.database.clone()) {
        return Err(DeployError::at(err_status, "admin_identity_mismatch"));
    }
    verify_roles_and_object_owners(&mut admin, doc, err_status)?;
    verify_zero_rows(&mut admin, err_status)?;
    verify_29_procs_and_acls(&mut admin, doc, err_status)
}

fn verify_admin_zero_rows_again(doc: &OwnerCustodyDoc, err_status: DeployStatus) -> DRes<()> {
    let mut admin = connect_login(&doc.admin_dsn, "admin_post", err_status)?;
    verify_zero_rows(&mut admin, err_status)
}

/// Runs all direct synchronous PostgreSQL catalog and login probes inside the bounded probe child.
pub(super) fn execute_direct_pg_probe(
    doc: &OwnerCustodyDoc,
    err_status: DeployStatus,
) -> DRes<BTreeMap<String, String>> {
    verify_admin_catalog(doc, err_status)?;
    let mut out = BTreeMap::new();
    out.insert("admin".to_owned(), doc.admin_role.clone());
    out.extend(probe_login_capabilities(doc, err_status)?);
    verify_admin_zero_rows_again(doc, err_status)?;
    Ok(out)
}

pub(super) fn verify_catalog_and_logins(
    env: &DeployEnv,
    doc: &OwnerCustodyDoc,
    err_status: DeployStatus,
    budget: OperationBudget,
) -> DRes<BTreeMap<String, String>> {
    verify_cluster_and_ownership_via_psql(env, doc, err_status, budget)?;
    run_bounded_pg_probe(doc, err_status, budget)
}
