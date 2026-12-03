//! Closed non-secret PostgreSQL role/database acquisition observations and validation.

use super::super::input::{DRes, DeployError, valid_pg_ident};
use super::super::provision_custody::{CANONICAL_ROLE_SPECS, OwnerCustodyDoc};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in super::super) struct RoleAcquisition {
    pub name: String,
    pub oid: u32,
    pub marker: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in super::super) struct CreatedRolesBatch {
    pub admin_role: String,
    pub admin_oid: u32,
    pub roles: Vec<RoleAcquisition>,
    pub retained_service_groups: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in super::super) struct DbAcquisition {
    pub name: String,
    pub oid: u32,
    pub owner_oid: u32,
}

fn is_safe_marker_part(s: &str, max_len: usize, allow_dash: bool) -> bool {
    !s.is_empty()
        && s.len() <= max_len
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || (allow_dash && b == b'-'))
}

pub(super) fn build_role_operation_marker(qref: &str, suffix: &str) -> DRes<String> {
    if !is_safe_marker_part(qref, 64, true) || !is_safe_marker_part(suffix, 16, false) {
        return Err(DeployError::refused("role_operation_marker_invalid"));
    }
    Ok(format!("dw_pdc_op:{qref}:{suffix}"))
}

fn expected_role_names(doc: &OwnerCustodyDoc) -> DRes<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    if !valid_pg_ident(&doc.admin_role) {
        return Err(DeployError::incomplete("custody_admin_role_invalid"));
    }
    names.insert(doc.admin_role.clone());
    for spec in &CANONICAL_ROLE_SPECS {
        let login = doc
            .logins
            .get(spec.key)
            .ok_or_else(|| DeployError::incomplete("missing_login"))?;
        if !valid_pg_ident(&login.role) || login.role == spec.group {
            return Err(DeployError::incomplete("custody_login_role_invalid"));
        }
        names.insert(login.role.clone());
    }
    if names.len() != 7 {
        return Err(DeployError::incomplete("custody_role_set_duplicate"));
    }
    Ok(names)
}

fn trimmed_non_empty_lines(out: &str) -> Vec<&str> {
    out.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect()
}

fn split_acquisition_fields<'a>(
    line: &'a str,
    prefix: &str,
    malformed_tag: &str,
    row_tag: &str,
) -> DRes<(&'a str, &'a str, &'a str)> {
    let rest = line
        .strip_prefix(prefix)
        .ok_or_else(|| DeployError::unknown(malformed_tag))?;
    let parts: Vec<&str> = rest.split('|').collect();
    if parts.len() != 3 {
        return Err(DeployError::unknown(row_tag));
    }
    Ok((parts[0], parts[1], parts[2]))
}

fn parse_positive_oid(raw: &str, tag: &str) -> DRes<u32> {
    raw.parse::<u32>()
        .ok()
        .filter(|&v| v > 0)
        .ok_or_else(|| DeployError::unknown(tag))
}

fn parse_role_acq_line(
    line: &str,
    expected: &BTreeSet<String>,
    expected_marker: &str,
) -> DRes<RoleAcquisition> {
    let (name, oid_s, marker) = split_acquisition_fields(
        line,
        "role_acq|",
        "role_acq_output_malformed",
        "role_acq_row_malformed",
    )?;
    if !expected.contains(name) {
        return Err(DeployError::unknown("role_acq_unexpected_role"));
    }
    let oid = parse_positive_oid(oid_s, "role_acq_oid_invalid")?;
    if expected_marker.is_empty() || marker != expected_marker {
        return Err(DeployError::unknown("role_acq_marker_mismatch"));
    }
    Ok(RoleAcquisition {
        name: name.to_owned(),
        oid,
        marker: marker.to_owned(),
    })
}

fn record_role_acq_row(
    line: &str,
    expected: &BTreeSet<String>,
    expected_marker: &str,
    seen_oids: &mut BTreeSet<u32>,
    roles: &mut BTreeMap<String, RoleAcquisition>,
) -> DRes<()> {
    let acq = parse_role_acq_line(line, expected, expected_marker)?;
    if !seen_oids.insert(acq.oid) {
        return Err(DeployError::unknown("role_acq_duplicate_oid"));
    }
    if roles.insert(acq.name.clone(), acq).is_some() {
        return Err(DeployError::unknown("role_acq_duplicate_name"));
    }
    Ok(())
}

fn collect_role_acq_rows(
    lines: &[&str],
    expected: &BTreeSet<String>,
    expected_marker: &str,
) -> DRes<(BTreeMap<String, RoleAcquisition>, bool)> {
    let mut seen_oids = BTreeSet::new();
    let mut roles = BTreeMap::new();
    let mut saw_commit_ack = false;
    for &line in lines {
        if saw_commit_ack {
            return Err(DeployError::unknown(
                "role_acq_trailing_output_after_commit",
            ));
        }
        if line == "role_tx_committed:ok" {
            saw_commit_ack = true;
            continue;
        }
        record_role_acq_row(line, expected, expected_marker, &mut seen_oids, &mut roles)?;
    }
    Ok((roles, saw_commit_ack))
}

pub(in super::super) fn parse_and_validate_role_acquisitions(
    out: &str,
    doc: &OwnerCustodyDoc,
    expected_marker: &str,
    retained_service_groups: Vec<String>,
) -> DRes<CreatedRolesBatch> {
    let expected = expected_role_names(doc)?;
    let lines = trimmed_non_empty_lines(out);
    let (roles, saw_commit_ack) = collect_role_acq_rows(&lines, &expected, expected_marker)?;
    if !saw_commit_ack {
        return Err(DeployError::unknown("role_tx_commit_unacknowledged"));
    }
    if roles.len() != 7 {
        return Err(DeployError::unknown("role_acq_incomplete_set"));
    }
    let Some(admin) = roles.get(&doc.admin_role) else {
        return Err(DeployError::unknown("role_acq_missing_admin"));
    };
    Ok(CreatedRolesBatch {
        admin_role: doc.admin_role.clone(),
        admin_oid: admin.oid,
        roles: roles.into_values().collect(),
        retained_service_groups,
    })
}

pub(in super::super) fn parse_and_validate_db_acquisition(
    out: &str,
    expected_db: &str,
    expected_admin_oid: u32,
) -> DRes<DbAcquisition> {
    let lines = trimmed_non_empty_lines(out);
    if lines.len() != 1 {
        return Err(DeployError::unknown("db_acq_row_count_invalid"));
    }
    let (name, oid_s, dba_s) = split_acquisition_fields(
        lines[0],
        "db_acq|",
        "db_acq_output_malformed",
        "db_acq_row_malformed",
    )?;
    if name != expected_db {
        return Err(DeployError::unknown("db_acq_name_mismatch"));
    }
    let oid = parse_positive_oid(oid_s, "db_acq_oid_invalid")?;
    let owner_oid = parse_positive_oid(dba_s, "db_acq_owner_oid_invalid")?;
    if owner_oid != expected_admin_oid {
        return Err(DeployError::unknown("db_acq_owner_mismatch"));
    }
    Ok(DbAcquisition {
        name: name.to_owned(),
        oid,
        owner_oid,
    })
}

pub(in super::super) fn validate_bootstrap_principals(
    doc: &OwnerCustodyDoc,
    roles: &CreatedRolesBatch,
    db: &DbAcquisition,
) -> DRes<()> {
    let groups_ok = roles
        .retained_service_groups
        .iter()
        .all(|g| CANONICAL_ROLE_SPECS.iter().any(|s| s.group == g));
    let match_ok = roles.admin_role == doc.admin_role
        && roles.roles.len() == 7
        && db.name == doc.database
        && db.owner_oid == roles.admin_oid
        && groups_ok;
    if !match_ok {
        return Err(DeployError::unknown(
            "bootstrap_acquisition_invariant_failed",
        ));
    }
    Ok(())
}
