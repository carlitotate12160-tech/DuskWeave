//! PostgreSQL container service qualification and host/database quiescence checks.

use super::super::descriptor::{BINARY_MEMBERS, is_hex_lower};
use super::host::HostPgBridge;
use super::input::{DRes, DeployEnv, DeployError, sanitize_reason};
use super::process::{OperationBudget, run_docker_text, run_psql_protected_stdin};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

const RETAINED_QUIESCENCE_SQL: &str = concat!(
    "SELECT CASE WHEN to_regclass('execution.autonomous_control') IS NULL ",
    "OR to_regclass('execution.live_effect_control') IS NULL THEN -1 ELSE ",
    "(SELECT count(*) FROM execution.autonomous_control WHERE status = 'running') + ",
    "(SELECT count(*) FROM execution.live_effect_control ",
    "WHERE phase IN ('reserved', 'may_start', 'result_recorded', 'phase_connect', 'phase_tls', 'phase_head')) + ",
    "CASE WHEN to_regclass('execution.live_effect_events') IS NULL THEN 0 ELSE ",
    "(SELECT count(*) FROM execution.live_effect_events ev ",
    "JOIN execution.live_effect_control c ON c.attempt = ev.attempt ",
    "WHERE ev.phase IN ('phase_connect', 'phase_tls', 'phase_head') ",
    "AND c.phase NOT IN ('stopped', 'closed')) END + ",
    "CASE WHEN to_regclass('execution.https_loop_steps') IS NULL THEN 0 ELSE ",
    "(SELECT count(*) FROM execution.https_loop_steps ",
    "WHERE status IN ('pending', 'decision_running', 'decision_completed', ",
    "'acquisition_pending', 'acquisition_running') OR protection_state = 'protected') END END;"
);

const CANDIDATE_0041_QUIESCENCE_SQL: &str = concat!(
    "SELECT CASE WHEN to_regclass('execution.autonomous_control') IS NULL ",
    "OR to_regclass('execution.live_effect_control') IS NULL ",
    "OR to_regclass('execution.live_effect_events') IS NULL ",
    "OR to_regclass('execution.https_loop_steps') IS NULL ",
    "OR to_regclass('execution.autonomous_runs') IS NULL ",
    "OR to_regclass('execution.live_qualifications') IS NULL ",
    "OR to_regclass('execution.live_https_results') IS NULL THEN -1 ELSE ",
    "(SELECT count(*) FROM execution.autonomous_control WHERE status = 'running') + ",
    "(SELECT count(*) FROM execution.autonomous_runs) + ",
    "(SELECT count(*) FROM execution.live_effect_control ",
    "WHERE phase <> 'closed' OR NOT disposal_confirmed OR granted_phase IS NOT NULL) + ",
    "(SELECT count(*) FROM execution.https_loop_steps ",
    "WHERE status NOT IN ('completed', 'terminal') OR protection_state = 'protected') + ",
    "(SELECT count(*) FROM execution.live_qualifications) END;"
);

fn inspect_pg_fields(env: &DeployEnv, budget: OperationBudget) -> DRes<Vec<String>> {
    let out = run_docker_text(
        &[
            "inspect",
            "--format",
            "{{.Config.Image}}|{{.State.Running}}|{{.HostConfig.LogConfig.Type}}|{{json .NetworkSettings.Ports}}",
            &env.pg_container,
        ],
        budget,
    )
    .map_err(|e| DeployError::unknown(e.reason))?;
    let parts: Vec<String> = out.trim().splitn(4, '|').map(str::to_owned).collect();
    if parts.len() != 4 {
        return Err(DeployError::unknown("pg_service_inspect_malformed"));
    }
    Ok(parts)
}

fn verify_pg_image_and_driver(env: &DeployEnv, img: &str, running: &str, driver: &str) -> DRes<()> {
    if env
        .expected_pg_image
        .as_deref()
        .is_some_and(|exp| exp != img)
    {
        return Err(DeployError::refused("pg_service_image_mismatch"));
    }
    if running != "true" {
        return Err(DeployError::unknown("pg_service_not_running"));
    }
    if env.require_log_driver_none && driver != "none" {
        return Err(DeployError::refused("pg_service_log_driver_unqualified"));
    }
    Ok(())
}

fn verify_pg_port_binding(env: &DeployEnv, ports_raw: &str) -> DRes<()> {
    let ports: serde_json::Value = serde_json::from_str(ports_raw)
        .map_err(|_| DeployError::unknown("pg_service_ports_malformed"))?;
    let expected_port = format!("{}/tcp", env.pg_port);
    let expected_bind =
        serde_json::json!([{"HostIp": env.pg_host, "HostPort": env.pg_port.to_string()}]);
    if ports.get(&expected_port) != Some(&expected_bind) {
        return Err(DeployError::refused("pg_service_port_binding_unqualified"));
    }
    Ok(())
}

fn verify_pg_server_version(env: &DeployEnv, budget: OperationBudget) -> DRes<()> {
    let scratch = env
        .lock_path
        .parent()
        .ok_or_else(|| DeployError::refused("lock_missing_parent"))?;
    let ver = run_psql_protected_stdin(
        &env.pg_container,
        "postgres",
        "SELECT current_setting('server_version_num');",
        scratch,
        &env.expected_uids,
        &env.stop_at,
        budget,
    )?;
    let num: u32 = ver.trim().parse().unwrap_or(0);
    if !(160_000..=189_999).contains(&num) {
        return Err(DeployError::refused("pg_service_version_unsupported"));
    }
    let _ = HostPgBridge;
    Ok(())
}

pub(super) fn qualify_pg_service(env: &DeployEnv, budget: OperationBudget) -> DRes<()> {
    let parts = inspect_pg_fields(env, budget)?;
    verify_pg_image_and_driver(env, &parts[0], &parts[1], &parts[2])?;
    verify_pg_port_binding(env, &parts[3])?;
    verify_pg_server_version(env, budget)
}

fn check_pid_uses_targets(pid_dir: &Path, targets: &[String]) -> DRes<()> {
    if let Ok(exe) = fs::read_link(pid_dir.join("exe")) {
        let exe_s = exe.to_string_lossy();
        if targets
            .iter()
            .any(|t| exe_s == *t || exe_s == format!("{t} (deleted)"))
        {
            return Err(DeployError::refused("active_runtime_processes_present"));
        }
    }
    if let Ok(cmd) = fs::read(pid_dir.join("cmdline")) {
        let cmd_s = String::from_utf8_lossy(&cmd);
        if targets.iter().any(|t| cmd_s.contains(t)) {
            return Err(DeployError::refused("active_runtime_processes_present"));
        }
    }
    Ok(())
}

fn check_active_procs(env: &DeployEnv) -> DRes<()> {
    let entries =
        fs::read_dir(&env.proc_root).map_err(|_| DeployError::unknown("proc_dir_read_failed"))?;
    let targets: Vec<String> = BINARY_MEMBERS
        .iter()
        .map(|b| env.install_bin_dir.join(b).to_string_lossy().into_owned())
        .collect();
    for ent in entries.flatten() {
        let name = ent.file_name();
        if let Some(pid_s) = name.to_str()
            && pid_s.bytes().all(|b| b.is_ascii_digit())
        {
            check_pid_uses_targets(&ent.path(), &targets)?;
        }
    }
    Ok(())
}

fn check_active_containers(budget: OperationBudget) -> DRes<()> {
    let out = run_docker_text(&["ps", "-a", "--format", "{{.Names}}"], budget)
        .map_err(|e| DeployError::unknown(e.reason))?;
    for line in out.lines() {
        let name = line.trim();
        if name.starts_with("dwcap")
            || name.starts_with("dwexp")
            || name.starts_with("dw-pdc-inspect-")
        {
            return Err(DeployError::refused(format!(
                "active_worker_container:{}",
                sanitize_reason(name)
            )));
        }
    }
    Ok(())
}

fn check_netns_entries(netns_dir: &Path) -> DRes<()> {
    let Ok(meta) = fs::symlink_metadata(netns_dir) else {
        return Ok(());
    };
    if !meta.is_dir() {
        return Err(DeployError::unknown("netns_dir_unsafe"));
    }
    let rd = fs::read_dir(netns_dir).map_err(|_| DeployError::unknown("netns_read_failed"))?;
    for ent in rd.flatten() {
        if let Some(n) = ent.file_name().to_str()
            && n.starts_with("dw")
        {
            return Err(DeployError::refused(format!(
                "active_worker_netns:{}",
                sanitize_reason(n)
            )));
        }
    }
    Ok(())
}

fn check_netns_and_launcher(env: &DeployEnv) -> DRes<()> {
    check_netns_entries(&env.netns_dir)?;
    check_launcher_entries(&env.launcher_root)
}

fn ensure_optional_dir_present(dir: &Path) -> DRes<bool> {
    let meta = match fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(DeployError::unknown("launcher_dir_stat_failed")),
    };
    if !meta.is_dir() {
        return Err(DeployError::unknown("launcher_dir_unsafe"));
    }
    Ok(true)
}

fn collect_dir_entry_names(dir: &Path) -> DRes<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    let rd = fs::read_dir(dir).map_err(|_| DeployError::unknown("launcher_read_failed"))?;
    for ent in rd.flatten() {
        if let Some(n) = ent.file_name().to_str() {
            names.insert(n.to_owned());
        }
    }
    Ok(names)
}

fn check_launcher_name(launcher_root: &Path, names: &BTreeSet<String>, name: &str) -> DRes<()> {
    if let Some(stem) = name.strip_suffix(".pending")
        && !names.contains(&format!("{stem}.complete"))
    {
        return Err(DeployError::refused("pending_launcher_marker"));
    }
    if is_hex_lower(name, 32) && launcher_root.join(name).join("session.json").exists() {
        return Err(DeployError::refused("active_launcher_session"));
    }
    Ok(())
}

fn check_launcher_entries(launcher_root: &Path) -> DRes<()> {
    if !ensure_optional_dir_present(launcher_root)? {
        return Ok(());
    }
    let names = collect_dir_entry_names(launcher_root)?;
    for name in &names {
        check_launcher_name(launcher_root, &names, name)?;
    }
    Ok(())
}

fn query_one_db_quiescence(
    env: &DeployEnv,
    db: &str,
    sql: &str,
    budget: OperationBudget,
) -> DRes<()> {
    let scratch = env
        .lock_path
        .parent()
        .ok_or_else(|| DeployError::refused("lock_missing_parent"))?;
    let out = run_psql_protected_stdin(
        &env.pg_container,
        db,
        sql,
        scratch,
        &env.expected_uids,
        &env.stop_at,
        budget,
    )
    .map_err(|_| DeployError::unknown(format!("quiescence_db_query_failed:{db}")))?;
    let val: i64 = out
        .trim()
        .parse()
        .map_err(|_| DeployError::unknown(format!("quiescence_db_catalog_missing:{db}")))?;
    if val < 0 {
        return Err(DeployError::unknown(format!(
            "quiescence_db_catalog_missing:{db}"
        )));
    }
    if val > 0 {
        return Err(DeployError::refused(format!("active_db_runs_present:{db}")));
    }
    Ok(())
}

fn query_db_quiescence_batches(
    env: &DeployEnv,
    candidate_db_created: bool,
    budget: OperationBudget,
) -> DRes<()> {
    for db in &env.retained_dbs {
        query_one_db_quiescence(env, db, RETAINED_QUIESCENCE_SQL, budget)?;
    }
    if candidate_db_created {
        query_one_db_quiescence(env, &env.database, CANDIDATE_0041_QUIESCENCE_SQL, budget)?;
    }
    Ok(())
}

pub(super) fn check_quiescence(
    env: &DeployEnv,
    candidate_db_created: bool,
    budget: OperationBudget,
) -> DRes<()> {
    check_active_procs(env)?;
    check_active_containers(budget)?;
    check_netns_and_launcher(env)?;
    query_db_quiescence_batches(env, candidate_db_created, budget)
}
