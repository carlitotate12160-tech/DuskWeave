//! PostgreSQL container service qualification and fail-closed host/database quiescence checks.

use super::super::descriptor::{BINARY_MEMBERS, is_hex_lower};
use super::host::HostPgBridge;
use super::input::{DRes, DeployEnv, DeployError, sanitize_reason};
use super::process::{
    EventsJoinKey, OperationBudget, ReadonlyPsqlQuery, parse_execution_schema_out, run_docker_text,
    run_psql_readonly_query,
};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::Path;

const CANDIDATE_0041_TABLES_CSV: &str = "autonomous_control,autonomous_runs,https_loop_steps,\
live_effect_control,live_effect_events,live_https_results,live_qualifications";
const CMD_LIM: usize = 1_048_576;

fn inspect_pg_fields(env: &DeployEnv, budget: OperationBudget) -> DRes<Vec<String>> {
    const FMT: &str = "{{.Config.Image}}|{{.State.Running}}|{{.HostConfig.LogConfig.Type}}|{{json .NetworkSettings.Ports}}";
    let out = run_docker_text(&["inspect", "--format", FMT, &env.pg_container], budget)
        .map_err(|e| DeployError::unknown(e.reason))?;
    let parts: Vec<String> = out.trim().splitn(4, '|').map(str::to_owned).collect();
    if parts.len() != 4 {
        return Err(DeployError::unknown("pg_service_inspect_malformed"));
    }
    Ok(parts)
}

fn verify_pg_image_and_driver(env: &DeployEnv, img: &str, running: &str, driver: &str) -> DRes<()> {
    if env.expected_pg_image.as_deref().is_some_and(|e| e != img) {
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
    let q = ReadonlyPsqlQuery::ServerVersion;
    let ver = run_psql_readonly_query(&env.pg_container, "postgres", q, budget)?;
    if !(160_000..=189_999).contains(&ver.trim().parse::<u32>().unwrap_or(0)) {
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

#[derive(Default)]
struct ProcStatusSummary {
    is_zombie: bool,
    is_kthread: bool,
    has_vm_size: bool,
}

fn parse_proc_status(raw: &[u8]) -> ProcStatusSummary {
    let mut s = ProcStatusSummary::default();
    for line in raw.split(|&b| b == b'\n') {
        if let Some(val) = line.strip_prefix(b"State:") {
            s.is_zombie = val.trim_ascii_start().starts_with(b"Z");
        } else if let Some(val) = line.strip_prefix(b"Kthread:") {
            s.is_kthread = val.trim_ascii() == b"1";
        } else if line.starts_with(b"VmSize:") {
            s.has_vm_size = true;
        }
    }
    s
}

fn pid_dir_vanished(pid_dir: &Path) -> bool {
    matches!(fs::symlink_metadata(pid_dir), Err(e) if e.kind() == ErrorKind::NotFound)
}

fn is_vanished_err(err: &std::io::Error) -> bool {
    err.kind() == ErrorKind::NotFound || err.raw_os_error() == Some(3)
}

fn read_proc_bytes(path: &Path, lim: usize) -> std::io::Result<Option<Vec<u8>>> {
    let mut buf = Vec::new();
    File::open(path)?
        .take((lim + 1) as u64)
        .read_to_end(&mut buf)?;
    Ok((buf.len() <= lim).then_some(buf))
}

fn vanished_ok(err: &std::io::Error, dir: &Path, zombie: bool) -> bool {
    is_vanished_err(err) && (zombie || pid_dir_vanished(dir))
}

fn proc_opt(dir: &Path, leaf: &str, lim: usize, zombie: bool, tag: &str) -> DRes<Option<Vec<u8>>> {
    match read_proc_bytes(&dir.join(leaf), lim) {
        Ok(Some(buf)) => Ok(Some(buf)),
        Ok(None) => Err(DeployError::unknown(tag)),
        Err(e) if vanished_ok(&e, dir, zombie) => Ok(None),
        Err(_) => Err(DeployError::unknown(tag)),
    }
}

fn read_pid_status(pid_dir: &Path) -> DRes<Option<ProcStatusSummary>> {
    let raw = proc_opt(pid_dir, "status", 65_536, false, "proc_status_read_failed")?;
    Ok(raw.map(|b| parse_proc_status(&b)))
}

fn read_pid_cmdline(
    pid_dir: &Path,
    s: &ProcStatusSummary,
    targets: &[String],
) -> DRes<Option<bool>> {
    let Some(cmd) = proc_opt(
        pid_dir,
        "cmdline",
        CMD_LIM,
        s.is_zombie,
        "proc_cmdline_read_failed",
    )?
    else {
        return Ok(None);
    };
    if targets
        .iter()
        .any(|t| cmd.windows(t.len()).any(|w| w == t.as_bytes()))
    {
        return Err(DeployError::refused("active_runtime_processes_present"));
    }
    Ok(Some(cmd.is_empty()))
}

fn is_benign_exe_miss(pid_dir: &Path, s: &ProcStatusSummary, empty_cmd: bool) -> bool {
    pid_dir_vanished(pid_dir) || s.is_zombie || s.is_kthread || (!s.has_vm_size && empty_cmd)
}

fn exe_matches_targets(exe: &Path, targets: &[String]) -> bool {
    let exe_s = exe.to_string_lossy();
    targets
        .iter()
        .any(|t| exe_s == *t || exe_s == format!("{t} (deleted)"))
}

fn classify_pid_exe_err(
    e: &std::io::Error,
    dir: &Path,
    s: &ProcStatusSummary,
    empty: bool,
) -> DRes<()> {
    if !is_vanished_err(e) {
        return Err(DeployError::unknown("proc_exe_read_failed"));
    }
    if is_benign_exe_miss(dir, s, empty) {
        Ok(())
    } else {
        Err(DeployError::unknown("proc_exe_unexplained_missing"))
    }
}

fn check_pid_exe(
    pid_dir: &Path,
    summary: &ProcStatusSummary,
    empty_cmdline: bool,
    targets: &[String],
) -> DRes<()> {
    match fs::read_link(pid_dir.join("exe")) {
        Ok(exe) if exe_matches_targets(&exe, targets) => {
            Err(DeployError::refused("active_runtime_processes_present"))
        }
        Ok(_) => Ok(()),
        Err(e) => classify_pid_exe_err(&e, pid_dir, summary, empty_cmdline),
    }
}

fn check_pid_uses_targets(pid_dir: &Path, targets: &[String]) -> DRes<()> {
    let Some(summary) = read_pid_status(pid_dir)? else {
        return Ok(());
    };
    let Some(empty_cmdline) = read_pid_cmdline(pid_dir, &summary, targets)? else {
        return Ok(());
    };
    check_pid_exe(pid_dir, &summary, empty_cmdline, targets)
}

fn check_active_procs(env: &DeployEnv) -> DRes<()> {
    let entries =
        fs::read_dir(&env.proc_root).map_err(|_| DeployError::unknown("proc_dir_read_failed"))?;
    let targets: Vec<String> = BINARY_MEMBERS
        .iter()
        .map(|b| env.install_bin_dir.join(b).to_string_lossy().into_owned())
        .collect();
    for entry_res in entries {
        let ent = entry_res.map_err(|_| DeployError::unknown("proc_dir_entry_read_failed"))?;
        let is_pid = ent
            .file_name()
            .to_str()
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
        if is_pid {
            check_pid_uses_targets(&ent.path(), &targets)?;
        }
    }
    Ok(())
}

fn check_active_containers(budget: OperationBudget) -> DRes<()> {
    let out = run_docker_text(&["ps", "-a", "--format", "{{.Names}}"], budget)
        .map_err(|e| DeployError::unknown(e.reason))?;
    for name in out.lines().map(str::trim) {
        if ["dwcap", "dwexp", "dw-pdc-inspect-"]
            .iter()
            .any(|p| name.starts_with(p))
        {
            let clean = sanitize_reason(name);
            return Err(DeployError::refused(format!(
                "active_worker_container:{clean}"
            )));
        }
    }
    Ok(())
}

fn ensure_optional_dir(dir: &Path, kind: &str) -> DRes<bool> {
    let meta = match fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(DeployError::unknown(format!("{kind}_dir_stat_failed"))),
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(DeployError::unknown(format!("{kind}_dir_unsafe")));
    }
    Ok(true)
}

fn collect_strict_dir_names(dir: &Path, read_tag: &str) -> DRes<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    let rd = fs::read_dir(dir).map_err(|_| DeployError::unknown(read_tag))?;
    for entry_res in rd {
        let ent = entry_res.map_err(|_| DeployError::unknown(read_tag))?;
        let raw = ent.file_name();
        let name = raw
            .to_str()
            .ok_or_else(|| DeployError::unknown(format!("{read_tag}_non_utf8")))?;
        names.insert(name.to_owned());
    }
    Ok(names)
}

fn check_netns_entries(netns_dir: &Path) -> DRes<()> {
    if !ensure_optional_dir(netns_dir, "netns")? {
        return Ok(());
    }
    for n in collect_strict_dir_names(netns_dir, "netns_read_failed")? {
        if n.starts_with("dw") {
            let clean = sanitize_reason(&n);
            return Err(DeployError::refused(format!("active_worker_netns:{clean}")));
        }
    }
    Ok(())
}

fn check_session_file(path: &Path) -> DRes<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(DeployError::refused("active_launcher_session")),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(_) => Err(DeployError::unknown("launcher_session_stat_failed")),
    }
}

fn check_launcher_name(launcher_root: &Path, names: &BTreeSet<String>, name: &str) -> DRes<()> {
    if name
        .strip_suffix(".pending")
        .is_some_and(|s| !names.contains(&format!("{s}.complete")))
    {
        return Err(DeployError::refused("pending_launcher_marker"));
    }
    if is_hex_lower(name, 32) {
        check_session_file(&launcher_root.join(name).join("session.json"))?;
    }
    Ok(())
}

fn check_launcher_entries(launcher_root: &Path) -> DRes<()> {
    if !ensure_optional_dir(launcher_root, "launcher")? {
        return Ok(());
    }
    let names = collect_strict_dir_names(launcher_root, "launcher_read_failed")?;
    names
        .iter()
        .try_for_each(|n| check_launcher_name(launcher_root, &names, n))
}

fn discover_execution_schema(
    env: &DeployEnv,
    db: &str,
    budget: OperationBudget,
) -> DRes<(BTreeSet<String>, EventsJoinKey)> {
    let q = ReadonlyPsqlQuery::DiscoverExecutionTables;
    let out = run_psql_readonly_query(&env.pg_container, db, q, budget)
        .map_err(|_| DeployError::unknown(format!("quiescence_db_query_failed:{db}")))?;
    Ok(parse_execution_schema_out(&out))
}

fn run_quiescence_count_query(
    env: &DeployEnv,
    db: &str,
    query: ReadonlyPsqlQuery<'_>,
    budget: OperationBudget,
) -> DRes<()> {
    let out = run_psql_readonly_query(&env.pg_container, db, query, budget)
        .map_err(|_| DeployError::unknown(format!("quiescence_db_query_failed:{db}")))?;
    let val: i64 = out.trim().parse().map_err(|_| catalog_missing(db))?;
    if val < 0 {
        return Err(catalog_missing(db));
    }
    if val > 0 {
        return Err(DeployError::refused(format!("active_db_runs_present:{db}")));
    }
    Ok(())
}

fn catalog_missing(db: &str) -> DeployError {
    DeployError::unknown(format!("quiescence_db_catalog_missing:{db}"))
}

pub(super) fn query_retained_db_quiescence(
    env: &DeployEnv,
    db: &str,
    budget: OperationBudget,
) -> DRes<()> {
    let (tables, events_key) = discover_execution_schema(env, db, budget)?;
    let has_core = tables.contains("autonomous_control") && tables.contains("live_effect_control");
    let events_ok = !tables.contains("live_effect_events") || events_key != EventsJoinKey::None;
    if !(has_core && events_ok) {
        return Err(catalog_missing(db));
    }
    let query = ReadonlyPsqlQuery::RetainedQuiescence {
        events_key,
        has_https_steps: tables.contains("https_loop_steps"),
    };
    run_quiescence_count_query(env, db, query, budget)
}

pub(super) fn query_candidate_0041_quiescence(
    env: &DeployEnv,
    db: &str,
    budget: OperationBudget,
) -> DRes<()> {
    let (tables, _) = discover_execution_schema(env, db, budget)?;
    if !CANDIDATE_0041_TABLES_CSV
        .split(',')
        .all(|t| tables.contains(t))
    {
        return Err(catalog_missing(db));
    }
    run_quiescence_count_query(env, db, ReadonlyPsqlQuery::Candidate0041Quiescence, budget)
}

fn check_db_quiescence(env: &DeployEnv, candidate_db: bool, budget: OperationBudget) -> DRes<()> {
    env.retained_dbs
        .iter()
        .try_for_each(|db| query_retained_db_quiescence(env, db, budget))?;
    if candidate_db {
        query_candidate_0041_quiescence(env, &env.database, budget)?;
    }
    Ok(())
}

pub(super) fn check_quiescence(
    env: &DeployEnv,
    candidate_db: bool,
    budget: OperationBudget,
) -> DRes<()> {
    budget.check_remaining()?;
    check_active_procs(env)?;
    check_active_containers(budget)?;
    check_netns_entries(&env.netns_dir)?;
    check_launcher_entries(&env.launcher_root)?;
    check_db_quiescence(env, candidate_db, budget)
}
