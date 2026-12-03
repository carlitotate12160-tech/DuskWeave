//! Fixed Docker/psql subprocess execution with bounded timeouts, read-only query transport, and protected stdin.

use super::super::custody::open_dir_nofollow;
use super::input::{DRes, DeployError, valid_pg_ident};
#[cfg(test)]
pub(super) use super::process_io::REAP_GRACE;
use super::process_io::SubprocessOut;
pub(super) use super::process_io::{OperationBudget, run_bounded_cmd};
use super::provision_custody::CANONICAL_ROLE_SPECS;
use rustix::fs::{Mode, OFlags, ResolveFlags, fchmod, fstat, openat2, unlinkat};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

const DOCKER_BIN: &str = "/usr/bin/docker";
const VISUDO_BIN: &str = "/usr/sbin/visudo";
const CONTAINER_TIMEOUT_BIN: &str = "/usr/bin/timeout";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum EventsJoinKey {
    None,
    RunId,
    Attempt,
}

pub(super) enum ReadonlyPsqlQuery<'a> {
    ServerVersion,
    DiscoverExecutionTables,
    RetainedQuiescence {
        events_key: EventsJoinKey,
        has_https_steps: bool,
    },
    Candidate0041Quiescence,
    ClusterOwnership {
        database: &'a str,
        admin_role: &'a str,
        exact_roles: &'a [&'a str],
    },
}

const DISCOVER_EXECUTION_TABLES_SQL: &str = concat!(
    "SELECT c.relname || COALESCE(':' || a.attname, '') FROM pg_catalog.pg_class c ",
    "JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace ",
    "LEFT JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid ",
    "AND c.relname = 'live_effect_events' AND a.attname IN ('attempt', 'run_id') ",
    "AND NOT a.attisdropped ",
    "WHERE n.nspname = 'execution' AND c.relkind IN ('r','p') ",
    "AND c.relname IN ('autonomous_control','live_effect_control','live_effect_events',",
    "'https_loop_steps','autonomous_runs','live_qualifications','live_https_results') ",
    "ORDER BY 1;"
);

fn parse_schema_row(line: &str, tables: &mut BTreeSet<String>, events_key: &mut EventsJoinKey) {
    let Some((tbl, col)) = line.split_once(':') else {
        tables.insert(line.to_owned());
        return;
    };
    tables.insert(tbl.to_owned());
    if tbl != "live_effect_events" {
        return;
    }
    if col == "attempt" {
        *events_key = EventsJoinKey::Attempt;
    } else if col == "run_id" && *events_key != EventsJoinKey::Attempt {
        *events_key = EventsJoinKey::RunId;
    }
}

pub(super) fn parse_execution_schema_out(out: &str) -> (BTreeSet<String>, EventsJoinKey) {
    let (mut tables, mut events_key) = (BTreeSet::new(), EventsJoinKey::None);
    for line in out.lines().map(str::trim).filter(|l| !l.is_empty()) {
        parse_schema_row(line, &mut tables, &mut events_key);
    }
    (tables, events_key)
}

const RETAINED_BASE_SQL: &str = concat!(
    "SELECT (SELECT count(*) FROM execution.autonomous_control WHERE status = 'running') + ",
    "(SELECT count(*) FROM execution.live_effect_control ",
    "WHERE phase IN ('reserved', 'may_start', 'result_recorded', 'phase_connect', 'phase_tls', 'phase_head'))"
);

const RETAINED_EVENTS_ATTEMPT_CLAUSE: &str = concat!(
    " + (SELECT count(*) FROM execution.live_effect_events ev ",
    "JOIN execution.live_effect_control c ON c.attempt = ev.attempt ",
    "WHERE ev.phase IN ('phase_connect', 'phase_tls', 'phase_head') ",
    "AND c.phase NOT IN ('stopped', 'closed'))"
);

const RETAINED_EVENTS_RUN_ID_CLAUSE: &str = concat!(
    " + (SELECT count(*) FROM execution.live_effect_events ev ",
    "JOIN execution.live_effect_control c ON c.run_id = ev.run_id ",
    "WHERE ev.phase IN ('phase_connect', 'phase_tls', 'phase_head') ",
    "AND c.phase NOT IN ('stopped', 'closed'))"
);

const RETAINED_HTTPS_CLAUSE: &str = concat!(
    " + (SELECT count(*) FROM execution.https_loop_steps ",
    "WHERE status IN ('pending', 'decision_running', 'decision_completed', ",
    "'acquisition_pending', 'acquisition_running') OR protection_state = 'protected')"
);

const CANDIDATE_0041_SQL: &str = concat!(
    "SELECT (SELECT count(*) FROM execution.autonomous_control WHERE status = 'running') + ",
    "(SELECT count(*) FROM execution.autonomous_runs) + ",
    "(SELECT count(*) FROM execution.live_effect_control ",
    "WHERE phase <> 'closed' OR NOT disposal_confirmed OR granted_phase IS NOT NULL) + ",
    "(SELECT count(*) FROM execution.https_loop_steps ",
    "WHERE status NOT IN ('completed', 'terminal') OR protection_state = 'protected') + ",
    "(SELECT count(*) FROM execution.live_qualifications);"
);

fn render_cluster_ownership_sql(
    database: &str,
    admin_role: &str,
    exact_roles: &[&str],
) -> DRes<String> {
    if !valid_pg_ident(database) || !valid_pg_ident(admin_role) || exact_roles.len() != 7 {
        return Err(DeployError::refused("cluster_query_identifier_invalid"));
    }
    for r in exact_roles {
        if !valid_pg_ident(r) {
            return Err(DeployError::refused("cluster_query_identifier_invalid"));
        }
    }
    let groups_csv = CANONICAL_ROLE_SPECS
        .iter()
        .map(|s| format!("'{}'", s.group))
        .collect::<Vec<_>>()
        .join(",");
    let roles_csv = exact_roles
        .iter()
        .map(|r| format!("'{r}'"))
        .collect::<Vec<_>>()
        .join(",");
    Ok(format!(
        "SELECT 'ext:' || count(*) FROM pg_extension WHERE extname <> 'plpgsql'; \
         SELECT 'db_bad:' || count(*) FROM pg_database WHERE datname = '{database}' \
           AND (pg_get_userbyid(datdba) <> '{admin_role}' OR has_database_privilege('public', datname, 'CONNECT') \
                OR has_database_privilege('public', datname, 'TEMP')); \
         SELECT 'db_missing:' || (1 - count(*)) FROM pg_database WHERE datname = '{database}'; \
         SELECT 'role_cnt:' || count(*) FROM pg_roles WHERE rolname IN ({roles_csv}); \
         SELECT 'grp_bad:' || count(*) FROM pg_roles WHERE rolname IN ({groups_csv}) \
           AND (rolsuper OR rolcanlogin OR rolcreatedb OR rolcreaterole OR rolreplication OR rolbypassrls); \
         SELECT 'grp_cnt:' || count(*) FROM pg_roles WHERE rolname IN ({groups_csv}); \
         SELECT 'grp_conn:' || count(*) FROM pg_roles WHERE rolname IN ({groups_csv}) \
           AND has_database_privilege(oid, '{database}', 'CONNECT');"
    ))
}

fn render_retained_quiescence_sql(events_key: EventsJoinKey, has_https_steps: bool) -> String {
    let mut sql = RETAINED_BASE_SQL.to_owned();
    match events_key {
        EventsJoinKey::Attempt => sql.push_str(RETAINED_EVENTS_ATTEMPT_CLAUSE),
        EventsJoinKey::RunId => sql.push_str(RETAINED_EVENTS_RUN_ID_CLAUSE),
        EventsJoinKey::None => {}
    }
    if has_https_steps {
        sql.push_str(RETAINED_HTTPS_CLAUSE);
    }
    sql.push(';');
    sql
}

fn render_readonly_sql(query: ReadonlyPsqlQuery<'_>) -> DRes<String> {
    match query {
        ReadonlyPsqlQuery::ServerVersion => {
            Ok("SELECT current_setting('server_version_num');".to_owned())
        }
        ReadonlyPsqlQuery::DiscoverExecutionTables => Ok(DISCOVER_EXECUTION_TABLES_SQL.to_owned()),
        ReadonlyPsqlQuery::RetainedQuiescence {
            events_key,
            has_https_steps,
        } => Ok(render_retained_quiescence_sql(events_key, has_https_steps)),
        ReadonlyPsqlQuery::Candidate0041Quiescence => Ok(CANDIDATE_0041_SQL.to_owned()),
        ReadonlyPsqlQuery::ClusterOwnership {
            database,
            admin_role,
            exact_roles,
        } => render_cluster_ownership_sql(database, admin_role, exact_roles),
    }
}

fn clean_cmd(bin: &str, args: &[&str]) -> Command {
    let mut cmd = Command::new(bin);
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .args(args);
    cmd
}

pub(super) fn run_docker_status(args: &[&str], budget: OperationBudget) -> DRes<SubprocessOut> {
    let timeout = budget.child_timeout()?;
    run_bounded_cmd(
        clean_cmd(DOCKER_BIN, args),
        Stdio::null(),
        timeout,
        budget.reap_grace(),
        "docker",
    )
}

pub(super) fn run_docker_text(args: &[&str], budget: OperationBudget) -> DRes<String> {
    let out = run_docker_status(args, budget)?;
    if out.code != Some(0) {
        return Err(DeployError::refused("docker_command_nonzero"));
    }
    String::from_utf8(out.stdout).map_err(|_| DeployError::unknown("docker_output_non_utf8"))
}

pub(super) fn run_visudo_check(sudoers_path: &Path, budget: OperationBudget) -> DRes<()> {
    let timeout = budget.child_timeout()?;
    let path_str = sudoers_path.to_string_lossy();
    let out = run_bounded_cmd(
        clean_cmd(VISUDO_BIN, &["-cf", &path_str]),
        Stdio::null(),
        timeout,
        budget.reap_grace(),
        "visudo",
    )?;
    if out.code != Some(0) {
        return Err(DeployError::refused("sudoers_syntax_invalid"));
    }
    Ok(())
}

fn pg_timeout_args(timeout: Duration) -> (String, String) {
    let secs = timeout.as_secs().max(1);
    let stmt_ms = secs.saturating_mul(1000).min(60_000);
    let lock_ms = stmt_ms.min(10_000);
    (
        format!("{secs}s"),
        format!("-c statement_timeout={stmt_ms} -c lock_timeout={lock_ms}"),
    )
}

fn map_psql_run_err(err: DeployError) -> DeployError {
    if err.reason.ends_with("_timeout") {
        DeployError::unknown("psql_timeout_remote_state_unresolved")
    } else {
        err
    }
}

pub(super) fn run_psql_readonly_query(
    container: &str,
    database: &str,
    query: ReadonlyPsqlQuery<'_>,
    budget: OperationBudget,
) -> DRes<String> {
    if !valid_pg_ident(database) {
        return Err(DeployError::refused("psql_database_invalid"));
    }
    let sql = render_readonly_sql(query)?;
    let timeout = budget.child_timeout()?;
    let (ctr_secs, pgoptions) = pg_timeout_args(timeout);
    let pgopt_arg = format!("PGOPTIONS={pgoptions}");
    let args = [
        "exec",
        "-e",
        &pgopt_arg,
        container,
        CONTAINER_TIMEOUT_BIN,
        "-k",
        "1s",
        &ctr_secs,
        "psql",
        "-X",
        "-U",
        "postgres",
        "-d",
        database,
        "-v",
        "ON_ERROR_STOP=1",
        "-At",
        "-c",
        &sql,
    ];
    let out = run_bounded_cmd(
        clean_cmd(DOCKER_BIN, &args),
        Stdio::null(),
        timeout + Duration::from_secs(2),
        budget.reap_grace(),
        "psql_ro",
    )
    .map_err(map_psql_run_err)?;
    if out.code != Some(0) {
        return Err(DeployError::unknown("psql_command_failed"));
    }
    String::from_utf8(out.stdout).map_err(|_| DeployError::unknown("psql_output_non_utf8"))
}

fn create_unlinked_sql_tmp(scratch_dir: &Path, uids: &[u32], stop_at: &Path) -> DRes<File> {
    let dir_fd = open_dir_nofollow(scratch_dir, uids, stop_at)?;
    let name = format!(
        ".dw-psql-stdin-{}-{}.sql",
        std::process::id(),
        super::input::os_random_hex(6)?
    );
    let flags = OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
    let res_flags = ResolveFlags::BENEATH.union(ResolveFlags::NO_SYMLINKS);
    let fd = openat2(
        &dir_fd,
        name.as_bytes(),
        flags,
        Mode::from_bits_truncate(0o400),
        res_flags,
    )
    .map_err(|_| DeployError::unknown("psql_stdin_file_create_failed"))?;
    if unlinkat(&dir_fd, name.as_bytes(), rustix::fs::AtFlags::empty()).is_err() {
        return Err(DeployError::unknown("psql_stdin_unlink_failed"));
    }
    Ok(File::from(fd))
}

fn populate_and_verify_sql_tmp(mut file: File, sql: &str, uids: &[u32]) -> DRes<File> {
    file.write_all(sql.as_bytes())
        .and_then(|()| file.seek(SeekFrom::Start(0)).map(|_| ()))
        .map_err(|_| DeployError::unknown("psql_stdin_write_failed"))?;
    fchmod(&file, Mode::from_bits_truncate(0o400))
        .map_err(|_| DeployError::unknown("psql_stdin_chmod_failed"))?;
    let st = fstat(&file).map_err(|_| DeployError::unknown("psql_stdin_stat_failed"))?;
    if (!uids.contains(&st.st_uid), st.st_mode & 0o7777) != (false, 0o400) {
        return Err(DeployError::refused("psql_stdin_custody_invalid"));
    }
    Ok(file)
}

pub(super) fn run_psql_protected_stdin(
    container: &str,
    database: &str,
    sql: &str,
    scratch_dir: &Path,
    uids: &[u32],
    stop_at: &Path,
    budget: OperationBudget,
) -> DRes<String> {
    let timeout = budget.child_timeout()?;
    let stdin_file = populate_and_verify_sql_tmp(
        create_unlinked_sql_tmp(scratch_dir, uids, stop_at)?,
        sql,
        uids,
    )?;
    let (ctr_secs, pgoptions) = pg_timeout_args(timeout);
    let pgopt_arg = format!("PGOPTIONS={pgoptions}");
    let args = [
        "exec",
        "-i",
        "-e",
        &pgopt_arg,
        container,
        CONTAINER_TIMEOUT_BIN,
        "-k",
        "1s",
        &ctr_secs,
        "psql",
        "-X",
        "-U",
        "postgres",
        "-d",
        database,
        "-v",
        "ON_ERROR_STOP=1",
        "-At",
        "-f",
        "-",
    ];
    let out = run_bounded_cmd(
        clean_cmd(DOCKER_BIN, &args),
        Stdio::from(stdin_file),
        timeout + Duration::from_secs(2),
        budget.reap_grace(),
        "psql",
    )
    .map_err(map_psql_run_err)?;
    if out.code != Some(0) {
        return Err(DeployError::unknown("psql_command_failed"));
    }
    String::from_utf8(out.stdout).map_err(|_| DeployError::unknown("psql_output_non_utf8"))
}

pub(super) fn docker_available_check(budget: OperationBudget) -> DRes<()> {
    let out = run_docker_status(&["info", "--format", "{{.ServerVersion}}"], budget)?;
    if out.code != Some(0) {
        return Err(DeployError::unknown("docker_daemon_unavailable"));
    }
    Ok(())
}
