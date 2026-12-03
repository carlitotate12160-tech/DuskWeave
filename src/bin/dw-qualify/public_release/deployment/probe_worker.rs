//! Fixed bounded internal PG probe phase isolating all direct synchronous PostgreSQL client work.

use super::super::sanitize_process_env;
use super::catalog::execute_direct_pg_probe;
use super::input::{DRes, DeployError, DeployStatus, os_random_hex, valid_pg_ident};
use super::process::OperationBudget;
#[cfg(not(test))]
use super::process::run_bounded_cmd;
use super::provision_custody::{CANONICAL_ROLE_SPECS, OwnerCustodyDoc};
use rustix::fs::{FileType, MemfdFlags, Mode, fchmod, fstat, memfd_create};
use rustix::process::geteuid;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
#[cfg(not(test))]
use std::process::{Command, Stdio};
use std::str::FromStr;

pub(super) const PROBE_FRAME_PREFIX: &str = "DW_PROBE_FRAME:";
const MAX_PROBE_REQUEST_BYTES: usize = 32_768;
#[cfg(not(test))]
const FIXED_PROBE_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
const EXPECTED_ROLE_KEYS_CSV: &str = "admin,core,broker,cognition,history,terrain,stop";

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProbeRequest {
    pub qualification_ref: String,
    pub err_status: String,
    pub custody: OwnerCustodyDoc,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct ProbeResponse {
    pub ok: bool,
    pub qualification_ref: String,
    pub database: String,
    pub probed_roles: BTreeMap<String, String>,
    pub error_status: Option<String>,
    pub error_reason: Option<String>,
}

fn parse_err_status(raw: &str) -> DRes<DeployStatus> {
    match raw {
        "REFUSED" => Ok(DeployStatus::Refused),
        "INCOMPLETE" => Ok(DeployStatus::Incomplete),
        "UNKNOWN" => Ok(DeployStatus::Unknown),
        "BLOCKED" => Ok(DeployStatus::Blocked),
        _ => Err(DeployError::refused("probe_request_status_invalid")),
    }
}

fn host_matches_tcp(cfg: &postgres::Config, expected_host: &str) -> bool {
    match cfg.get_hosts() {
        [postgres::config::Host::Tcp(h)] => h == expected_host,
        _ => false,
    }
}

fn validate_loopback_dsn(
    dsn: &str,
    expected_user: &str,
    expected_host: &str,
    expected_port: u16,
    expected_db: &str,
) -> DRes<()> {
    let cfg = postgres::Config::from_str(dsn)
        .map_err(|_| DeployError::refused("probe_request_dsn_invalid"))?;
    let expected_ports = [expected_port];
    let expected = (
        true,
        expected_ports.as_slice(),
        Some(expected_user),
        Some(expected_db),
    );
    let actual = (
        host_matches_tcp(&cfg, expected_host),
        cfg.get_ports(),
        cfg.get_user(),
        cfg.get_dbname(),
    );
    if actual != expected {
        return Err(DeployError::refused("probe_request_dsn_scope_invalid"));
    }
    Ok(())
}

fn validate_probe_header(req: &ProbeRequest) -> DRes<()> {
    let doc = &req.custody;
    let ok = [
        doc.qualification_ref == req.qualification_ref,
        valid_pg_ident(&doc.database),
        valid_pg_ident(&doc.admin_role),
        matches!(doc.pg_host.as_str(), "127.0.0.1" | "::1"),
        doc.pg_port != 0,
        doc.logins.len() == CANONICAL_ROLE_SPECS.len(),
    ]
    .into_iter()
    .all(|v| v);
    if !ok {
        return Err(DeployError::refused("probe_request_scope_invalid"));
    }
    validate_loopback_dsn(
        &doc.admin_dsn,
        &doc.admin_role,
        &doc.pg_host,
        doc.pg_port,
        &doc.database,
    )
}

fn validate_probe_login(doc: &OwnerCustodyDoc, key: &str, group: &str) -> DRes<()> {
    let login = doc
        .logins
        .get(key)
        .ok_or_else(|| DeployError::refused("probe_request_login_missing"))?;
    if (!valid_pg_ident(&login.role), login.group != group) != (false, false) {
        return Err(DeployError::refused("probe_request_login_invalid"));
    }
    validate_loopback_dsn(
        &login.dsn,
        &login.role,
        &doc.pg_host,
        doc.pg_port,
        &doc.database,
    )
}

pub(super) fn validate_probe_request(req: &ProbeRequest) -> DRes<DeployStatus> {
    let err_status = parse_err_status(&req.err_status)?;
    validate_probe_header(req)?;
    for spec in &CANONICAL_ROLE_SPECS {
        validate_probe_login(&req.custody, spec.key, spec.group)?;
    }
    Ok(err_status)
}

fn verify_stdin_fd_custody(stdin: &std::io::Stdin) -> DRes<()> {
    let st = fstat(stdin).map_err(|_| DeployError::refused("probe_stdin_stat_failed"))?;
    let meta = (
        FileType::from_raw_mode(st.st_mode),
        st.st_uid,
        st.st_mode & 0o7777,
    );
    if meta != (FileType::RegularFile, geteuid().as_raw(), 0o400) {
        return Err(DeployError::refused("probe_stdin_custody_invalid"));
    }
    if usize::try_from(st.st_size).is_err_and(|_| true)
        || (st.st_size as usize) > MAX_PROBE_REQUEST_BYTES
    {
        return Err(DeployError::refused("probe_stdin_size_invalid"));
    }
    Ok(())
}

fn read_protected_stdin_request() -> DRes<ProbeRequest> {
    let stdin = std::io::stdin();
    verify_stdin_fd_custody(&stdin)?;
    let mut raw = Vec::new();
    stdin
        .lock()
        .take((MAX_PROBE_REQUEST_BYTES + 1) as u64)
        .read_to_end(&mut raw)
        .map_err(|_| DeployError::refused("probe_stdin_read_failed"))?;
    if !(1..=MAX_PROBE_REQUEST_BYTES).contains(&raw.len()) {
        return Err(DeployError::refused("probe_stdin_size_invalid"));
    }
    serde_json::from_slice(&raw).map_err(|_| DeployError::refused("probe_request_malformed"))
}

fn probe_err_resp(qualification_ref: String, database: String, err: DeployError) -> ProbeResponse {
    ProbeResponse {
        ok: false,
        qualification_ref,
        database,
        probed_roles: BTreeMap::new(),
        error_status: Some(err.status.as_str().to_owned()),
        error_reason: Some(err.reason),
    }
}

pub(super) fn execute_probe_from_stdin() -> ProbeResponse {
    let req = match read_protected_stdin_request() {
        Ok(r) => r,
        Err(err) => return probe_err_resp(String::new(), String::new(), err),
    };
    let err_status = match validate_probe_request(&req) {
        Ok(st) => st,
        Err(err) => return probe_err_resp(req.qualification_ref, req.custody.database, err),
    };
    match execute_direct_pg_probe(&req.custody, err_status) {
        Ok(probed_roles) => ProbeResponse {
            ok: true,
            qualification_ref: req.qualification_ref,
            database: req.custody.database,
            probed_roles,
            error_status: None,
            error_reason: None,
        },
        Err(err) => probe_err_resp(req.qualification_ref, req.custody.database, err),
    }
}

pub(super) fn run_internal_probe_cli(args: &[&str]) -> ExitCode {
    if !args.is_empty() {
        println!("{{\"status\":\"REFUSED\",\"reason\":\"internal_probe_unexpected_args\"}}");
        return ExitCode::from(2);
    }
    if sanitize_process_env().is_err() {
        println!("{{\"status\":\"REFUSED\",\"reason\":\"internal_probe_forbidden_env\"}}");
        return ExitCode::from(2);
    }
    if geteuid().as_raw() != 0 {
        println!("{{\"status\":\"REFUSED\",\"reason\":\"root_euid_required\"}}");
        return ExitCode::from(2);
    }
    let resp = execute_probe_from_stdin();
    if let Ok(line) = serde_json::to_string(&resp) {
        println!("{PROBE_FRAME_PREFIX}{line}");
    }
    if resp.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn create_protected_request_memfd(req: &ProbeRequest) -> DRes<File> {
    let raw = serde_json::to_vec(req)
        .map_err(|_| DeployError::unknown("probe_request_serialize_failed"))?;
    if raw.len() > MAX_PROBE_REQUEST_BYTES {
        return Err(DeployError::unknown("probe_request_exceeds_limit"));
    }
    let fd = memfd_create("dw_pg_probe_req", MemfdFlags::CLOEXEC)
        .map_err(|_| DeployError::unknown("probe_memfd_create_failed"))?;
    let mut file = File::from(fd);
    file.write_all(&raw)
        .and_then(|()| file.seek(SeekFrom::Start(0)).map(|_| ()))
        .map_err(|_| DeployError::unknown("probe_memfd_write_failed"))?;
    fchmod(&file, Mode::from_bits_truncate(0o400))
        .map_err(|_| DeployError::unknown("probe_memfd_chmod_failed"))?;
    Ok(file)
}

fn derive_probe_profile_path() -> Option<(PathBuf, PathBuf, String)> {
    let parent_prof = std::env::var("LLVM_PROFILE_FILE").ok()?;
    let path = PathBuf::from(&parent_prof);
    let dir = path.parent()?.to_path_buf();
    let file_name = path.file_name()?.to_str()?;
    let base = file_name.strip_suffix(".profraw").unwrap_or(file_name);
    let prefix = base.split('%').next().unwrap_or(base);
    let token = os_random_hex(6).ok()?;
    let child_file = dir.join(format!("{prefix}sub-probe-{token}.profraw"));
    Some((child_file, dir, prefix.to_owned()))
}

fn finalize_probe_profile(prof: Option<&(PathBuf, PathBuf, String)>) {
    let Some((child_path, _, _)) = prof else {
        return;
    };
    if let Ok(meta) = std::fs::metadata(child_path)
        && meta.is_file()
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(child_path, std::fs::Permissions::from_mode(0o644));
    }
}

fn extract_single_probe_frame(stdout: &[u8]) -> DRes<ProbeResponse> {
    let text = std::str::from_utf8(stdout)
        .map_err(|_| DeployError::unknown("pg_probe_output_non_utf8"))?;
    let mut frames = text.lines().filter_map(|line| {
        let idx = line.find(PROBE_FRAME_PREFIX)?;
        Some(&line[idx + PROBE_FRAME_PREFIX.len()..])
    });
    let frame_json = frames
        .next()
        .ok_or_else(|| DeployError::unknown("pg_probe_frame_missing"))?;
    if frames.next().is_some() {
        return Err(DeployError::unknown("pg_probe_frame_duplicate"));
    }
    serde_json::from_str(frame_json.trim())
        .map_err(|_| DeployError::unknown("pg_probe_frame_malformed"))
}

pub(super) fn parse_and_validate_probe_frame(
    stdout: &[u8],
    doc: &OwnerCustodyDoc,
    default_err_status: DeployStatus,
) -> DRes<BTreeMap<String, String>> {
    let resp = extract_single_probe_frame(stdout)?;
    if !resp.ok {
        let status = resp
            .error_status
            .as_deref()
            .and_then(|s| parse_err_status(s).ok())
            .unwrap_or(default_err_status);
        let reason = resp
            .error_reason
            .unwrap_or_else(|| "pg_probe_failed".to_owned());
        return Err(DeployError::at(status, reason));
    }
    if (resp.qualification_ref.as_str(), resp.database.as_str())
        != (doc.qualification_ref.as_str(), doc.database.as_str())
    {
        return Err(DeployError::unknown("pg_probe_identity_mismatch"));
    }
    let expected_keys: BTreeSet<&str> = EXPECTED_ROLE_KEYS_CSV.split(',').collect();
    let actual_keys: BTreeSet<&str> = resp.probed_roles.keys().map(String::as_str).collect();
    if actual_keys != expected_keys {
        return Err(DeployError::unknown("pg_probe_roles_incomplete"));
    }
    Ok(resp.probed_roles)
}

#[cfg(not(test))]
fn resolve_verified_self_exe() -> DRes<PathBuf> {
    let exe = std::fs::read_link("/proc/self/exe")
        .map_err(|_| DeployError::unknown("pg_probe_self_exe_failed"))?;
    let text = exe
        .to_str()
        .ok_or_else(|| DeployError::unknown("pg_probe_self_exe_invalid"))?;
    if text.ends_with(" (deleted)") {
        return Err(DeployError::unknown("pg_probe_self_exe_deleted"));
    }
    Ok(exe)
}

#[cfg(not(test))]
fn spawn_probe_command(
    req_file: File,
    prof_path: Option<&Path>,
    budget: OperationBudget,
) -> DRes<super::process_io::SubprocessOut> {
    let exe = resolve_verified_self_exe()?;
    let timeout = budget.child_timeout()?;
    let mut cmd = Command::new(exe);
    cmd.env_clear()
        .env("PATH", FIXED_PROBE_PATH)
        .env("LC_ALL", "C");
    if let Some(p) = prof_path {
        cmd.env("LLVM_PROFILE_FILE", p);
    }
    cmd.args(["public-release", "__internal-pg-probe"]);
    run_bounded_cmd(
        cmd,
        Stdio::from(req_file),
        timeout,
        budget.reap_grace(),
        "pg_probe",
    )
}

#[cfg(test)]
fn spawn_probe_command(
    req_file: File,
    prof_path: Option<&Path>,
    budget: OperationBudget,
) -> DRes<super::process_io::SubprocessOut> {
    super::tests::deployment_catalog::run_test_probe_child_command(req_file, prof_path, budget)
}

pub(super) fn run_bounded_pg_probe(
    doc: &OwnerCustodyDoc,
    err_status: DeployStatus,
    budget: OperationBudget,
) -> DRes<BTreeMap<String, String>> {
    let req = ProbeRequest {
        qualification_ref: doc.qualification_ref.clone(),
        err_status: err_status.as_str().to_owned(),
        custody: doc.clone(),
    };
    let req_file = create_protected_request_memfd(&req)?;
    let prof = derive_probe_profile_path();
    let prof_ref = prof.as_ref().map(|(p, _, _)| p.as_path());
    let out = spawn_probe_command(req_file, prof_ref, budget)?;
    finalize_probe_profile(prof.as_ref());
    if let Some(0) = out.code {
        return parse_and_validate_probe_frame(&out.stdout, doc, err_status);
    }
    if let Err(parsed_err) = parse_and_validate_probe_frame(&out.stdout, doc, err_status)
        && parsed_err.reason != "pg_probe_frame_missing"
    {
        return Err(parsed_err);
    }
    Err(DeployError::unknown("pg_probe_child_failed"))
}
