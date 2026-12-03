//! Custody-first PostgreSQL 0041 database, canonical group, and scoped-login provisioning.

use super::super::custody::{CustodyCtx, create_exclusive_dir_in, fsync_dirs, open_dir_nofollow};
use super::super::descriptor::ErrorStatus;
use super::files::{PhaseJournal, publish_phase_journal, write_root_json_exclusive};
use super::host::CoreAccount;
use super::input::{DRes, DeployEnv, DeployError, DeployStatus, os_random_hex, valid_pg_ident};
use super::migrations::NATIVE_MIGRATIONS_0041;
use super::process::{OperationBudget, run_psql_protected_stdin};
use super::provision_custody::{
    CANONICAL_ROLE_SPECS, OwnerCustodyDoc, build_custody_doc, verify_config_custody_readonly,
    write_core_runtime_files,
};
use rustix::fd::{AsFd, OwnedFd};
use rustix::fs::{AtFlags, Mode, fchmod, fchown, statat};
use rustix::io::Errno;
use std::collections::BTreeSet;
use std::path::Path;

fn split_parent_leaf<'a>(path: &'a Path, tag: &str) -> DRes<(&'a Path, &'a str)> {
    let parent = path
        .parent()
        .ok_or_else(|| DeployError::refused(format!("{tag}_missing_parent")))?;
    let leaf = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| DeployError::refused(format!("{tag}_invalid_leaf")))?;
    Ok((parent, leaf))
}

fn check_exact_precondition(tag: &str, rest: &str) -> DRes<()> {
    const EXACT: [(&str, &str, &str); 4] = [
        ("log", "none|panic", "pg_session_logging_unsafe"),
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

fn check_pg_preconditions(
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
        "SET log_statement = 'none';\n\
         SET log_min_error_statement = 'panic';\n\
         SELECT 'log:' || current_setting('log_statement') || '|' || current_setting('log_min_error_statement');\n\
         SELECT 'spl:' || current_setting('shared_preload_libraries');\n\
         SELECT 'ext:' || count(*) FROM pg_extension WHERE extname <> 'plpgsql';\n\
         SELECT 'db:' || count(*) FROM pg_database WHERE datname = '{}';\n\
         SELECT 'pfx:' || count(*) FROM pg_roles WHERE rolname LIKE '{}_{}_%';\n\
         SELECT 'grp:' || rolname || ':' || (NOT rolsuper AND NOT rolcanlogin AND NOT rolcreatedb AND NOT rolcreaterole AND NOT rolbypassrls)::text FROM pg_roles WHERE rolname IN ({group_list});\n",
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

fn open_absent_config_parent(env: &DeployEnv) -> DRes<(OwnedFd, &str)> {
    let (parent, leaf) = split_parent_leaf(&env.config_root, "config_root")?;
    let parent_fd = open_dir_nofollow(parent, &env.expected_uids, &env.stop_at)?;
    if !matches!(
        statat(&parent_fd, leaf.as_bytes(), AtFlags::SYMLINK_NOFOLLOW),
        Err(Errno::NOENT)
    ) {
        return Err(DeployError::refused("config_root_collision"));
    }
    Ok((parent_fd, leaf))
}

fn seal_config_dir_perms(cfg_dir: &OwnedFd, parent_fd: &OwnedFd, core: &CoreAccount) -> DRes<()> {
    let root_uid = rustix::fs::Uid::from_raw(rustix::process::geteuid().as_raw());
    let core_gid = rustix::fs::Gid::from_raw(core.gid);
    fchown(cfg_dir.as_fd(), Some(root_uid), Some(core_gid))
        .map_err(|_| DeployError::incomplete("config_root_chown_failed"))?;
    fchmod(cfg_dir.as_fd(), Mode::from_bits_truncate(0o750))
        .map_err(|_| DeployError::incomplete("config_root_chmod_failed"))?;
    fsync_dirs(&[cfg_dir, parent_fd])?;
    Ok(())
}

fn create_config_root_and_custody(
    env: &DeployEnv,
    core: &CoreAccount,
    doc: &OwnerCustodyDoc,
) -> DRes<OwnedFd> {
    let (parent_fd, leaf) = open_absent_config_parent(env)?;
    let ctx = CustodyCtx::new(&env.expected_uids, ErrorStatus::Refused);
    let cfg_dir = create_exclusive_dir_in(&parent_fd, leaf, 0o700, ctx)?;
    write_root_json_exclusive(
        &cfg_dir,
        "owner-custody.json",
        doc,
        0o400,
        &env.expected_uids,
    )?;
    seal_config_dir_perms(&cfg_dir, &parent_fd, core)?;
    Ok(cfg_dir)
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

fn build_roles_and_db_sql(
    doc: &OwnerCustodyDoc,
    existing_groups: &BTreeSet<String>,
) -> DRes<String> {
    let mut sql = String::from(
        "SET log_statement = 'none';\n\
         SET log_min_error_statement = 'panic';\n\
         DO $$ BEGIN\n\
           IF current_setting('log_statement') <> 'none' OR current_setting('log_min_error_statement') <> 'panic' THEN\n\
             RAISE EXCEPTION 'unsafe_session_logging';\n\
           END IF;\n\
         END $$;\n",
    );
    append_group_roles_sql(&mut sql, existing_groups);
    let admin_pw = password_from_dsn(&doc.admin_dsn)?;
    sql.push_str(&format!(
        "CREATE ROLE {} LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION INHERIT NOBYPASSRLS PASSWORD '{}';\n",
        doc.admin_role, admin_pw
    ));
    append_login_roles_sql(&mut sql, doc)?;
    sql.push_str(&format!(
        "CREATE DATABASE {} OWNER {} ENCODING 'UTF8' TEMPLATE template0;\n",
        doc.database, doc.admin_role
    ));
    Ok(sql)
}

fn create_roles_and_db(
    env: &DeployEnv,
    doc: &OwnerCustodyDoc,
    existing_groups: &BTreeSet<String>,
    budget: OperationBudget,
) -> DRes<()> {
    let scratch = env
        .lock_path
        .parent()
        .ok_or_else(|| DeployError::incomplete("lock_missing_parent"))?;
    let sql = build_roles_and_db_sql(doc, existing_groups)?;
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

    let groups_csv = CANONICAL_ROLE_SPECS
        .iter()
        .map(|s| s.group)
        .collect::<Vec<_>>()
        .join(", ");
    let db_acl_sql = format!(
        "REVOKE ALL ON DATABASE {} FROM PUBLIC;\n\
         GRANT CONNECT ON DATABASE {} TO {};\n\
         REVOKE ALL ON SCHEMA public FROM PUBLIC;\n",
        doc.database, doc.database, groups_csv
    );
    run_psql_protected_stdin(
        &env.pg_container,
        &doc.database,
        &db_acl_sql,
        scratch,
        &env.expected_uids,
        &env.stop_at,
        budget,
    )
    .map_err(|e| DeployError::incomplete(format!("pg_db_acl_failed:{}", e.reason)))?;
    Ok(())
}

fn apply_0041_migrations(env: &DeployEnv, admin_role: &str, budget: OperationBudget) -> DRes<()> {
    let scratch = env
        .lock_path
        .parent()
        .ok_or_else(|| DeployError::incomplete("lock_missing_parent"))?;
    for (num, body) in NATIVE_MIGRATIONS_0041 {
        let sql = format!("SET ROLE {admin_role};\n{body}");
        run_psql_protected_stdin(
            &env.pg_container,
            &env.database,
            &sql,
            scratch,
            &env.expected_uids,
            &env.stop_at,
            budget,
        )
        .map_err(|_| DeployError::incomplete(format!("migration_failed:{num}")))?;
    }
    Ok(())
}

fn setup_custody_and_roles(
    env: &DeployEnv,
    report_dir: &OwnedFd,
    qref: &str,
    core: &CoreAccount,
    replaced_leaves: &[String],
    suffix: &str,
    budget: OperationBudget,
) -> DRes<(OwnedFd, OwnerCustodyDoc)> {
    let existing_groups = check_pg_preconditions(env, suffix, budget)?;
    let doc = build_custody_doc(qref, env, suffix)?;
    let cfg_dir = create_config_root_and_custody(env, core, &doc)?;
    let journal = PhaseJournal {
        qualification_ref: qref.to_owned(),
        phase: "custody_written".to_owned(),
        status: "INCOMPLETE".to_owned(),
        replaced_leaves: replaced_leaves.to_vec(),
        database_custody_written: true,
        reason: None,
    };
    publish_phase_journal(report_dir, &journal, &env.expected_uids)?;
    create_roles_and_db(env, &doc, &existing_groups, budget)?;
    Ok((cfg_dir, doc))
}

fn finalize_provisioned_db(
    env: &DeployEnv,
    cfg_dir: &OwnedFd,
    core: &CoreAccount,
    doc: &OwnerCustodyDoc,
    budget: OperationBudget,
) -> DRes<String> {
    apply_0041_migrations(env, &doc.admin_role, budget)?;
    let env_sha = write_core_runtime_files(env, cfg_dir, core, doc)?;
    verify_config_custody_readonly(env, core, Some(doc), DeployStatus::Incomplete)?;
    Ok(env_sha)
}

pub(super) fn provision_database_0041(
    env: &DeployEnv,
    report_dir: &OwnedFd,
    qref: &str,
    core: &CoreAccount,
    replaced_leaves: &[String],
    budget: OperationBudget,
) -> DRes<(OwnerCustodyDoc, String)> {
    if (
        valid_pg_ident(&env.database),
        valid_pg_ident(&env.role_prefix),
    ) != (true, true)
    {
        return Err(DeployError::refused("database_or_role_prefix_invalid"));
    }
    let suffix = os_random_hex(4)?;
    let (cfg_dir, doc) = setup_custody_and_roles(
        env,
        report_dir,
        qref,
        core,
        replaced_leaves,
        &suffix,
        budget,
    )?;
    let env_sha = finalize_provisioned_db(env, &cfg_dir, core, &doc, budget)?;
    Ok((doc, env_sha))
}
