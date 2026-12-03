//! Fixed cluster/role/closed-DB bootstrap and session-local secret-log controls.

use super::super::input::{DRes, DeployEnv, DeployError};
use super::super::process::{OperationBudget, run_psql_protected_stdin};
use super::super::provision_custody::{CANONICAL_ROLE_SPECS, OwnerCustodyDoc};
use std::collections::BTreeSet;

pub(super) const SECRET_LOG_PREAMBLE: &str = concat!(
    "SET log_statement = 'none';\n",
    "SET log_min_error_statement = 'panic';\n",
    "SET log_min_duration_statement = -1;\n",
    "SET log_min_duration_sample = -1;\n",
    "SET log_statement_sample_rate = 0;\n",
    "SET log_transaction_sample_rate = 0;\n",
);

const SECRET_LOG_ASSERT_SQL: &str = concat!(
    "DO $$ BEGIN\n",
    "  IF current_setting('log_statement') <> 'none'\n",
    "     OR current_setting('log_min_error_statement') <> 'panic'\n",
    "     OR current_setting('log_min_duration_statement') NOT IN ('-1', '-1ms')\n",
    "     OR current_setting('log_min_duration_sample') NOT IN ('-1', '-1ms')\n",
    "     OR current_setting('log_statement_sample_rate') <> '0'\n",
    "     OR current_setting('log_transaction_sample_rate') <> '0' THEN\n",
    "    RAISE EXCEPTION 'unsafe_session_logging';\n",
    "  END IF;\n",
    "END $$;\n",
);

fn check_exact_precondition(tag: &str, rest: &str) -> DRes<()> {
    const EXACT: [(&str, &str, &str); 4] = [
        ("log", "ok", "pg_session_logging_unsafe"),
        ("ext", "0", "pg_nonstandard_extension_present"),
        ("db", "0", "database_collision"),
        ("pfx", "0", "role_prefix_collision"),
    ];
    for (k, expected, err) in EXACT {
        if tag == k && rest != expected {
            return Err(DeployError::refused(err));
        }
    }
    Ok(())
}

fn check_spl_precondition(rest: &str) -> DRes<()> {
    let lower = rest.to_ascii_lowercase();
    if lower.contains("pgaudit") || lower.contains("audit") {
        return Err(DeployError::refused("pg_audit_preload_present"));
    }
    Ok(())
}

fn check_grp_precondition(rest: &str, existing_groups: &mut BTreeSet<String>) -> DRes<()> {
    let (grp, ok) = rest
        .split_once(':')
        .ok_or_else(|| DeployError::unknown("pg_group_probe_malformed"))?;
    if ok != "true" {
        return Err(DeployError::refused(format!(
            "canonical_group_privileges_unsafe:{grp}"
        )));
    }
    existing_groups.insert(grp.to_owned());
    Ok(())
}

fn apply_precondition_line(line: &str, existing_groups: &mut BTreeSet<String>) -> DRes<()> {
    let Some((tag, rest)) = line.split_once(':') else {
        return Ok(());
    };
    match tag {
        "grp" => check_grp_precondition(rest, existing_groups),
        "spl" => check_spl_precondition(rest),
        _ => check_exact_precondition(tag, rest),
    }
}

pub(super) fn check_pg_preconditions(
    env: &DeployEnv,
    suffix: &str,
    budget: OperationBudget,
) -> DRes<BTreeSet<String>> {
    let scratch = env
        .lock_path
        .parent()
        .ok_or_else(|| DeployError::refused("lock_missing_parent"))?;
    let group_list = CANONICAL_ROLE_SPECS
        .iter()
        .map(|s| format!("'{}'", s.group))
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "{SECRET_LOG_PREAMBLE}\
         SELECT 'log:' || CASE WHEN current_setting('log_statement') = 'none' \
           AND current_setting('log_min_error_statement') = 'panic' \
           AND current_setting('log_min_duration_statement') IN ('-1', '-1ms') \
           AND current_setting('log_min_duration_sample') IN ('-1', '-1ms') \
           AND current_setting('log_statement_sample_rate') = '0' \
           AND current_setting('log_transaction_sample_rate') = '0' \
           THEN 'ok' ELSE 'bad' END;\n\
         SELECT 'spl:' || current_setting('shared_preload_libraries');\n\
         SELECT 'ext:' || count(*) FROM pg_extension WHERE extname <> 'plpgsql';\n\
         SELECT 'db:' || count(*) FROM pg_database WHERE datname = '{}';\n\
         SELECT 'pfx:' || count(*) FROM pg_roles WHERE rolname LIKE '{}_{}_%';\n\
         SELECT 'grp:' || rolname || ':' || (\
           NOT rolsuper AND NOT rolcanlogin AND NOT rolcreatedb AND NOT rolcreaterole \
           AND NOT rolreplication AND NOT rolbypassrls \
           AND NOT EXISTS (SELECT 1 FROM pg_auth_members m WHERE m.member = pg_roles.oid)\
         )::text FROM pg_roles WHERE rolname IN ({group_list});\n",
        env.database, env.role_prefix, suffix
    );
    let out = run_psql_protected_stdin(
        &env.pg_container,
        "postgres",
        &sql,
        scratch,
        &env.expected_uids,
        &env.stop_at,
        budget,
    )?;
    let mut existing_groups = BTreeSet::new();
    for line in out.lines().map(str::trim).filter(|l| !l.is_empty()) {
        apply_precondition_line(line, &mut existing_groups)?;
    }
    Ok(existing_groups)
}

fn password_from_dsn(dsn: &str) -> DRes<&str> {
    let rest = dsn
        .strip_prefix("postgres://")
        .ok_or_else(|| DeployError::incomplete("custody_dsn_scheme_invalid"))?;
    let (creds, _) = rest
        .split_once('@')
        .ok_or_else(|| DeployError::incomplete("custody_dsn_missing_host"))?;
    let (_, pw) = creds
        .split_once(':')
        .ok_or_else(|| DeployError::incomplete("custody_dsn_missing_pw"))?;
    Ok(pw)
}

fn append_group_roles_sql(sql: &mut String, existing_groups: &BTreeSet<String>) {
    for spec in &CANONICAL_ROLE_SPECS {
        if !existing_groups.contains(spec.group) {
            sql.push_str(&format!(
                "CREATE ROLE {} NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOINHERIT NOBYPASSRLS;\n",
                spec.group
            ));
        }
    }
}

fn append_login_roles_sql(sql: &mut String, doc: &OwnerCustodyDoc) -> DRes<()> {
    for spec in &CANONICAL_ROLE_SPECS {
        let login = doc
            .logins
            .get(spec.key)
            .ok_or_else(|| DeployError::incomplete("missing_login"))?;
        let pw = password_from_dsn(&login.dsn)?;
        sql.push_str(&format!(
            "CREATE ROLE {} LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION INHERIT NOBYPASSRLS PASSWORD '{}';\n",
            login.role, pw
        ));
        sql.push_str(&format!("GRANT {} TO {};\n", spec.group, login.role));
    }
    Ok(())
}

pub(in super::super) fn build_roles_and_closed_db_sql(
    doc: &OwnerCustodyDoc,
    existing_groups: &BTreeSet<String>,
) -> DRes<String> {
    let mut sql = String::from(SECRET_LOG_PREAMBLE);
    sql.push_str(SECRET_LOG_ASSERT_SQL);
    append_group_roles_sql(&mut sql, existing_groups);
    let admin_pw = password_from_dsn(&doc.admin_dsn)?;
    sql.push_str(&format!(
        "CREATE ROLE {} LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION INHERIT NOBYPASSRLS PASSWORD '{}';\n",
        doc.admin_role, admin_pw
    ));
    append_login_roles_sql(&mut sql, doc)?;
    sql.push_str(&format!(
        "CREATE DATABASE {} OWNER {} ENCODING 'UTF8' TEMPLATE template0 ALLOW_CONNECTIONS false;\n",
        doc.database, doc.admin_role
    ));
    Ok(sql)
}

fn build_scoped_connect_list(doc: &OwnerCustodyDoc) -> DRes<String> {
    let mut principals = Vec::with_capacity(7);
    principals.push(doc.admin_role.as_str());
    for spec in &CANONICAL_ROLE_SPECS {
        let login = doc
            .logins
            .get(spec.key)
            .ok_or_else(|| DeployError::incomplete("missing_login"))?;
        principals.push(login.role.as_str());
    }
    Ok(principals.join(", "))
}

fn fence_and_open_database(
    env: &DeployEnv,
    doc: &OwnerCustodyDoc,
    scratch: &std::path::Path,
    budget: OperationBudget,
) -> DRes<()> {
    super::super::check_test_fail("before_db_acl_fence")?;
    let principals_csv = build_scoped_connect_list(doc)?;
    let fence_sql = format!(
        "REVOKE ALL ON DATABASE {} FROM PUBLIC;\n\
         GRANT CONNECT ON DATABASE {} TO {};\n",
        doc.database, doc.database, principals_csv
    );
    run_psql_protected_stdin(
        &env.pg_container,
        "postgres",
        &fence_sql,
        scratch,
        &env.expected_uids,
        &env.stop_at,
        budget,
    )
    .map_err(|e| DeployError::incomplete(format!("pg_db_acl_failed:{}", e.reason)))?;

    super::super::check_test_fail("before_db_allow_connections")?;
    let open_sql = format!("ALTER DATABASE {} ALLOW_CONNECTIONS true;\n", doc.database);
    run_psql_protected_stdin(
        &env.pg_container,
        "postgres",
        &open_sql,
        scratch,
        &env.expected_uids,
        &env.stop_at,
        budget,
    )
    .map_err(|e| DeployError::incomplete(format!("pg_db_open_failed:{}", e.reason)))?;

    run_psql_protected_stdin(
        &env.pg_container,
        &doc.database,
        "REVOKE ALL ON SCHEMA public FROM PUBLIC;\n",
        scratch,
        &env.expected_uids,
        &env.stop_at,
        budget,
    )
    .map_err(|e| DeployError::incomplete(format!("pg_public_schema_revoke_failed:{}", e.reason)))?;
    Ok(())
}

pub(super) fn create_roles_and_closed_db(
    env: &DeployEnv,
    doc: &OwnerCustodyDoc,
    existing_groups: &BTreeSet<String>,
    budget: OperationBudget,
) -> DRes<()> {
    let scratch = env
        .lock_path
        .parent()
        .ok_or_else(|| DeployError::incomplete("lock_missing_parent"))?;
    let sql = build_roles_and_closed_db_sql(doc, existing_groups)?;
    run_psql_protected_stdin(
        &env.pg_container,
        "postgres",
        &sql,
        scratch,
        &env.expected_uids,
        &env.stop_at,
        budget,
    )
    .map_err(|e| DeployError::incomplete(format!("pg_create_roles_db_failed:{}", e.reason)))?;
    fence_and_open_database(env, doc, scratch, budget)
}
