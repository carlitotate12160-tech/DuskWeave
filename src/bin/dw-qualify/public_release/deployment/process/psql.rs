//! Fixed Docker-wrapped `psql` queries/scripts, fractional timeout carving, protected stdin, and exit classification.

use super::super::super::custody::open_dir_nofollow;
use super::super::input::{DRes, DeployError, os_random_hex, valid_pg_ident};
use super::super::process_io::{CommandWindow, OperationBudget, run_command_window};
use super::super::provision_custody::CANONICAL_ROLE_SPECS;
use super::{DOCKER_BIN, clean_cmd};
use rustix::fs::{Mode, OFlags, ResolveFlags, fchmod, fstat, openat2, unlinkat};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

const CONTAINER_TIMEOUT_BIN: &str = "/usr/bin/timeout";
const MIN_SAFE_PSQL_MS: u128 = 25;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum EventsJoinKey {
    None,
    RunId,
    Attempt,
}

pub(in super::super) enum ReadonlyPsqlQuery<'a> {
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

pub(in super::super) fn parse_execution_schema_out(out: &str) -> (BTreeSet<String>, EventsJoinKey) {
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

fn format_secs_ms(ms: u128) -> String {
    format!("{}.{:03}s", ms / 1000, ms % 1000)
}

pub(in super::super) fn psql_timeout_args(remaining: Duration) -> DRes<(String, String, String)> {
    let rem_ms = remaining.as_millis();
    if rem_ms < MIN_SAFE_PSQL_MS {
        return Err(DeployError::unknown("psql_deadline_insufficient"));
    }
    let kill_ms = (rem_ms / 5).clamp(5, 1_000);
    let ctr_ms = rem_ms - kill_ms;
    let stmt_ms = ctr_ms.clamp(1, 60_000);
    let lock_ms = stmt_ms.min(10_000);
    Ok((
        format_secs_ms(kill_ms),
        format_secs_ms(ctr_ms),
        format!("-c statement_timeout={stmt_ms} -c lock_timeout={lock_ms}"),
    ))
}

fn map_psql_run_err(err: DeployError) -> DeployError {
    if err.reason.ends_with("_timeout") {
        DeployError::unknown("psql_timeout_remote_state_unresolved")
    } else {
        err
    }
}

struct PsqlWindowSpec<'a> {
    stdin: Stdio,
    interactive: bool,
    sql_flag: &'a str,
    sql_arg: &'a str,
    window: CommandWindow,
    tag: &'a str,
}

fn exec_psql_window(
    container: &str,
    database: &str,
    spec: PsqlWindowSpec<'_>,
) -> DRes<super::SubprocessOut> {
    let (kill_s, ctr_s, pgoptions) = psql_timeout_args(spec.window.remaining_work())?;
    let pgopt_arg = format!("PGOPTIONS={pgoptions}");
    let mut args = vec!["exec"];
    if spec.interactive {
        args.push("-i");
    }
    args.extend([
        "-e",
        &pgopt_arg,
        container,
        CONTAINER_TIMEOUT_BIN,
        "-k",
        &kill_s,
        &ctr_s,
        "psql",
        "-X",
        "-U",
        "postgres",
        "-d",
        database,
        "-v",
        "ON_ERROR_STOP=1",
        "-At",
        spec.sql_flag,
        spec.sql_arg,
    ]);
    run_command_window(
        clean_cmd(DOCKER_BIN, &args),
        spec.stdin,
        spec.window,
        spec.tag,
    )
    .map_err(map_psql_run_err)
}

pub(in super::super) fn run_psql_readonly_query(
    container: &str,
    database: &str,
    query: ReadonlyPsqlQuery<'_>,
    budget: OperationBudget,
) -> DRes<String> {
    if !valid_pg_ident(database) {
        return Err(DeployError::refused("psql_database_invalid"));
    }
    let window = budget.command_window()?;
    let sql = render_readonly_sql(query)?;
    let out = exec_psql_window(
        container,
        database,
        PsqlWindowSpec {
            stdin: Stdio::null(),
            interactive: false,
            sql_flag: "-c",
            sql_arg: &sql,
            window,
            tag: "psql_ro",
        },
    )?;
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
        os_random_hex(6)?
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

fn reject_disallowed_meta_commands(sql: &str) -> DRes<()> {
    let bad = sql.lines().any(|line| {
        let trimmed = line.trim_start();
        trimmed.starts_with('\\') && trimmed.trim_end() != "\\set QUIET on"
    });
    if bad {
        return Err(DeployError::refused("psql_meta_command_forbidden"));
    }
    Ok(())
}

pub(in super::super) fn classify_psql_script_output(out: super::SubprocessOut) -> DRes<String> {
    match out.code {
        Some(0) => {
            String::from_utf8(out.stdout).map_err(|_| DeployError::unknown("psql_output_non_utf8"))
        }
        Some(3) => Err(DeployError::incomplete("psql_script_error")),
        _ => Err(DeployError::unknown("psql_command_failed")),
    }
}

pub(in super::super) fn run_psql_protected_stdin(
    container: &str,
    database: &str,
    sql: &str,
    scratch_dir: &Path,
    uids: &[u32],
    stop_at: &Path,
    budget: OperationBudget,
) -> DRes<String> {
    if !valid_pg_ident(database) {
        return Err(DeployError::refused("psql_database_invalid"));
    }
    reject_disallowed_meta_commands(sql)?;
    let window = budget.command_window()?;
    let stdin_file = populate_and_verify_sql_tmp(
        create_unlinked_sql_tmp(scratch_dir, uids, stop_at)?,
        sql,
        uids,
    )?;
    let out = exec_psql_window(
        container,
        database,
        PsqlWindowSpec {
            stdin: Stdio::from(stdin_file),
            interactive: true,
            sql_flag: "-f",
            sql_arg: "-",
            window,
            tag: "psql",
        },
    )?;
    classify_psql_script_output(out)
}
