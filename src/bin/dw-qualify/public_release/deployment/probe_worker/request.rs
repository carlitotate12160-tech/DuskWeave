//! Inbound bounded PG probe request custody, independent endpoint validation, and DSN checks.

use super::super::input::{DRes, DeployError, DeployStatus, valid_pg_ident};
use super::super::provision_custody::{CANONICAL_ROLE_SPECS, OwnerCustodyDoc};
use rustix::fs::{FileType, fstat};
use rustix::process::geteuid;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::io::Read;
use std::str::FromStr;

pub(in super::super) const MAX_PROBE_REQUEST_BYTES: usize = 32_768;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct ProbeRequest {
    pub qualification_ref: String,
    pub err_status: String,
    pub expected_pg_host: String,
    pub expected_pg_port: u16,
    pub expected_database: String,
    pub expected_role_prefix: String,
    pub custody: OwnerCustodyDoc,
}

pub(in super::super) struct ExpectedCustodyScope<'a> {
    pub qualification_ref: Option<&'a str>,
    pub pg_host: &'a str,
    pub pg_port: u16,
    pub database: &'a str,
    pub role_prefix: &'a str,
}

pub(in super::super) fn parse_err_status(raw: &str) -> DRes<DeployStatus> {
    match raw {
        "REFUSED" => Ok(DeployStatus::Refused),
        "INCOMPLETE" => Ok(DeployStatus::Incomplete),
        "UNKNOWN" => Ok(DeployStatus::Unknown),
        "BLOCKED" => Ok(DeployStatus::Blocked),
        _ => Err(DeployError::refused("probe_request_status_invalid")),
    }
}

fn host_matches_loopback_tcp(cfg: &postgres::Config, expected_host: &str) -> bool {
    matches!(
        cfg.get_hosts(),
        [postgres::config::Host::Tcp(h)]
            if h == expected_host && matches!(h.as_str(), "127.0.0.1" | "::1")
    )
}

fn dsn_credentials_and_db_match(
    cfg: &postgres::Config,
    expected_user: &str,
    expected_db: &str,
) -> bool {
    let has_pw = cfg.get_password().is_some_and(|pw| !pw.is_empty());
    !expected_user.is_empty()
        && has_pw
        && cfg.get_user() == Some(expected_user)
        && cfg.get_dbname() == Some(expected_db)
}

pub(in super::super) fn validate_loopback_dsn(
    dsn: &str,
    expected_user: &str,
    expected_host: &str,
    expected_port: u16,
    expected_db: &str,
    err_status: DeployStatus,
    prefix: &str,
) -> DRes<()> {
    if dsn.trim() != dsn || expected_port == 0 {
        return Err(DeployError::at(err_status, format!("{prefix}_dsn_invalid")));
    }
    let cfg = postgres::Config::from_str(dsn)
        .map_err(|_| DeployError::at(err_status, format!("{prefix}_dsn_invalid")))?;
    if !cfg.get_hostaddrs().is_empty() {
        return Err(DeployError::at(
            err_status,
            format!("{prefix}_dsn_hostaddr_forbidden"),
        ));
    }
    let identity_ok = [
        host_matches_loopback_tcp(&cfg, expected_host),
        cfg.get_ports() == [expected_port],
        dsn_credentials_and_db_match(&cfg, expected_user, expected_db),
    ]
    .into_iter()
    .all(|matches| matches);
    if !identity_ok {
        return Err(DeployError::at(
            err_status,
            format!("{prefix}_dsn_scope_invalid"),
        ));
    }
    Ok(())
}

fn validate_expected_scope(
    exp: &ExpectedCustodyScope<'_>,
    err_status: DeployStatus,
    prefix: &str,
) -> DRes<()> {
    let ok = matches!(exp.pg_host, "127.0.0.1" | "::1")
        && exp.pg_port != 0
        && valid_pg_ident(exp.database)
        && valid_pg_ident(exp.role_prefix);
    if !ok {
        return Err(DeployError::at(
            err_status,
            format!("{prefix}_scope_invalid"),
        ));
    }
    Ok(())
}

fn validate_custody_header(
    doc: &OwnerCustodyDoc,
    exp: &ExpectedCustodyScope<'_>,
    err_status: DeployStatus,
    prefix: &str,
) -> DRes<()> {
    validate_expected_scope(exp, err_status, prefix)?;
    if let Some(qref) = exp.qualification_ref
        && doc.qualification_ref != qref
    {
        return Err(DeployError::at(
            err_status,
            format!("{prefix}_qref_mismatch"),
        ));
    }
    if (doc.pg_host.as_str(), doc.pg_port) != (exp.pg_host, exp.pg_port) {
        return Err(DeployError::at(
            err_status,
            format!("{prefix}_endpoint_mismatch"),
        ));
    }
    let scope_ok = [
        doc.database == exp.database,
        doc.role_prefix == exp.role_prefix,
        valid_pg_ident(&doc.admin_role),
        doc.logins.len() == CANONICAL_ROLE_SPECS.len(),
    ]
    .into_iter()
    .all(|matches| matches);
    if !scope_ok {
        return Err(DeployError::at(
            err_status,
            format!("{prefix}_scope_invalid"),
        ));
    }
    validate_loopback_dsn(
        &doc.admin_dsn,
        &doc.admin_role,
        exp.pg_host,
        exp.pg_port,
        exp.database,
        err_status,
        prefix,
    )
}

fn validate_custody_login(
    doc: &OwnerCustodyDoc,
    exp: &ExpectedCustodyScope<'_>,
    spec: &super::super::provision_custody::CanonicalRoleSpec,
    seen_roles: &mut BTreeSet<String>,
    err_status: DeployStatus,
    prefix: &str,
) -> DRes<()> {
    let login = doc
        .logins
        .get(spec.key)
        .ok_or_else(|| DeployError::at(err_status, format!("{prefix}_login_missing")))?;
    let login_ok = valid_pg_ident(&login.role)
        && login.group == spec.group
        && login.dsn_leaf == spec.dsn_leaf
        && seen_roles.insert(login.role.clone());
    if !login_ok {
        return Err(DeployError::at(
            err_status,
            format!("{prefix}_login_invalid"),
        ));
    }
    validate_loopback_dsn(
        &login.dsn,
        &login.role,
        exp.pg_host,
        exp.pg_port,
        exp.database,
        err_status,
        prefix,
    )
}

pub(in super::super) fn validate_custody_identity(
    doc: &OwnerCustodyDoc,
    exp: &ExpectedCustodyScope<'_>,
    err_status: DeployStatus,
    prefix: &str,
) -> DRes<()> {
    validate_custody_header(doc, exp, err_status, prefix)?;
    let mut seen_roles = BTreeSet::new();
    seen_roles.insert(doc.admin_role.clone());
    for spec in &CANONICAL_ROLE_SPECS {
        validate_custody_login(doc, exp, spec, &mut seen_roles, err_status, prefix)?;
    }
    Ok(())
}

pub(in super::super) fn validate_probe_request(req: &ProbeRequest) -> DRes<DeployStatus> {
    let err_status = parse_err_status(&req.err_status)?;
    let exp = ExpectedCustodyScope {
        qualification_ref: Some(&req.qualification_ref),
        pg_host: &req.expected_pg_host,
        pg_port: req.expected_pg_port,
        database: &req.expected_database,
        role_prefix: &req.expected_role_prefix,
    };
    validate_custody_identity(&req.custody, &exp, DeployStatus::Refused, "probe_request")?;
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

pub(super) fn read_protected_stdin_request() -> DRes<ProbeRequest> {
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
