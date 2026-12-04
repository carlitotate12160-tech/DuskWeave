//! Fixed bounded internal PG probe phase isolating all direct synchronous PostgreSQL client work.

mod request;

pub(super) use request::{
    ExpectedCustodyScope, MAX_PROBE_REQUEST_BYTES, ProbeRequest, parse_err_status,
    validate_custody_identity, validate_probe_request,
};

use super::super::sanitize_process_env;
use super::catalog::execute_direct_pg_probe;
use super::input::{DRes, DeployEnv, DeployError, DeployStatus, os_random_hex};
use super::process::OperationBudget;
use super::process_io::CommandWindow;
#[cfg(not(test))]
use super::process_io::run_command_window;
use super::provision_custody::{CANONICAL_ROLE_SPECS, OwnerCustodyDoc, validate_custody_binding};
use request::read_protected_stdin_request;
use rustix::fs::{MemfdFlags, Mode, fchmod, memfd_create};
use rustix::process::geteuid;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
#[cfg(not(test))]
use std::process::{Command, Stdio};

pub(super) const PROBE_FRAME_PREFIX: &str = "DW_PROBE_FRAME:";
#[cfg(not(test))]
const FIXED_PROBE_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
const EXPECTED_ROLE_KEYS_CSV: &str = "admin,core,broker,cognition,history,terrain,stop";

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
        Err(err) => return probe_err_resp(req.qualification_ref, req.expected_database, err),
    };
    match execute_direct_pg_probe(&req.custody, err_status) {
        Ok(probed_roles) => ProbeResponse {
            ok: true,
            qualification_ref: req.qualification_ref,
            database: req.expected_database,
            probed_roles,
            error_status: None,
            error_reason: None,
        },
        Err(err) => probe_err_resp(req.qualification_ref, req.expected_database, err),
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

fn expected_probed_roles(doc: &OwnerCustodyDoc) -> DRes<BTreeMap<String, String>> {
    let mut expected = BTreeMap::new();
    expected.insert("admin".to_owned(), doc.admin_role.clone());
    for spec in &CANONICAL_ROLE_SPECS {
        let login = doc
            .logins
            .get(spec.key)
            .ok_or_else(|| DeployError::unknown("pg_probe_expected_login_missing"))?;
        expected.insert(spec.key.to_owned(), login.role.clone());
    }
    Ok(expected)
}

const UNBOUND_ADMISSION_REASONS: [&str; 5] = [
    "probe_stdin_stat_failed",
    "probe_stdin_custody_invalid",
    "probe_stdin_size_invalid",
    "probe_stdin_read_failed",
    "probe_request_malformed",
];

fn validate_probe_error_frame(resp: &ProbeResponse, doc: &OwnerCustodyDoc) -> DeployError {
    if !resp.probed_roles.is_empty() {
        return DeployError::unknown("pg_probe_frame_mixed");
    }
    let (Some(status_raw), Some(reason)) =
        (resp.error_status.as_deref(), resp.error_reason.as_deref())
    else {
        return DeployError::unknown("pg_probe_frame_mixed");
    };
    let Ok(status) = parse_err_status(status_raw) else {
        return DeployError::unknown("pg_probe_frame_status_invalid");
    };
    let scoped = (resp.qualification_ref.as_str(), resp.database.as_str())
        == (doc.qualification_ref.as_str(), doc.database.as_str());
    if scoped {
        return DeployError::at(status, reason);
    }
    let unbound_admission = resp.qualification_ref.is_empty()
        && resp.database.is_empty()
        && status == DeployStatus::Refused
        && UNBOUND_ADMISSION_REASONS.contains(&reason);
    if unbound_admission {
        return DeployError::refused(reason);
    }
    DeployError::unknown("pg_probe_error_scope_mismatch")
}

fn validate_ok_probe_frame(
    resp: ProbeResponse,
    doc: &OwnerCustodyDoc,
) -> DRes<BTreeMap<String, String>> {
    if resp.error_status.is_some() || resp.error_reason.is_some() {
        return Err(DeployError::unknown("pg_probe_frame_mixed"));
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
    if resp.probed_roles != expected_probed_roles(doc)? {
        return Err(DeployError::unknown("pg_probe_roles_mismatch"));
    }
    Ok(resp.probed_roles)
}

pub(super) fn parse_and_validate_probe_frame(
    stdout: &[u8],
    doc: &OwnerCustodyDoc,
    _default_err_status: DeployStatus,
) -> DRes<BTreeMap<String, String>> {
    let resp = extract_single_probe_frame(stdout)?;
    if !resp.ok {
        return Err(validate_probe_error_frame(&resp, doc));
    }
    validate_ok_probe_frame(resp, doc)
}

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

fn spawn_probe_command(
    req_file: File,
    prof_path: Option<&Path>,
    window: CommandWindow,
) -> DRes<super::process_io::SubprocessOut> {
    let exe = resolve_verified_self_exe()?;
    #[cfg(test)]
    {
        super::tests::deployment_catalog::run_test_probe_child_command(
            &exe, req_file, prof_path, window,
        )
    }
    #[cfg(not(test))]
    {
        let mut cmd = Command::new(exe);
        cmd.env_clear()
            .env("PATH", FIXED_PROBE_PATH)
            .env("LC_ALL", "C");
        if let Some(p) = prof_path {
            cmd.env("LLVM_PROFILE_FILE", p);
        }
        cmd.args(["public-release", "__internal-pg-probe"]);
        run_command_window(cmd, Stdio::from(req_file), window, "pg_probe")
    }
}

pub(super) fn build_probe_request(
    env: &DeployEnv,
    doc: &OwnerCustodyDoc,
    err_status: DeployStatus,
) -> ProbeRequest {
    ProbeRequest {
        qualification_ref: doc.qualification_ref.clone(),
        err_status: err_status.as_str().to_owned(),
        expected_pg_host: env.pg_host.clone(),
        expected_pg_port: env.pg_port,
        expected_database: env.database.clone(),
        expected_role_prefix: env.role_prefix.clone(),
        custody: doc.clone(),
    }
}

fn classify_probe_exit(
    out: super::process_io::SubprocessOut,
    doc: &OwnerCustodyDoc,
    err_status: DeployStatus,
) -> DRes<BTreeMap<String, String>> {
    let parsed = parse_and_validate_probe_frame(&out.stdout, doc, err_status);
    match (out.code, parsed) {
        (Some(0), res) => res,
        (_, Err(e)) if e.reason != "pg_probe_frame_missing" => Err(e),
        _ => Err(DeployError::unknown("pg_probe_child_failed")),
    }
}

pub(super) fn run_bounded_pg_probe(
    env: &DeployEnv,
    doc: &OwnerCustodyDoc,
    err_status: DeployStatus,
    budget: OperationBudget,
) -> DRes<BTreeMap<String, String>> {
    validate_custody_binding(env, doc, None, err_status)?;
    let window = budget.command_window()?;
    let req = build_probe_request(env, doc, err_status);
    let req_file = create_protected_request_memfd(&req)?;
    let prof = derive_probe_profile_path();
    let prof_ref = prof.as_ref().map(|(p, _, _)| p.as_path());
    let out = spawn_probe_command(req_file, prof_ref, window)?;
    finalize_probe_profile(prof.as_ref());
    classify_probe_exit(out, doc, err_status)
}
