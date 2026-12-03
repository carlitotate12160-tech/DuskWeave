//! Verification of the 29 PostgreSQL 0041 stored functions, complete signatures, configs, and ACLs.

use super::super::descriptor::sha256_hex;
use super::input::{DRes, DeployError, DeployStatus};
use super::migrations::{
    BROKER_FUNCS, ExpectedProc, PRIVATE_FUNCS, TERRAIN_FUNCS, extract_final_procs,
    normalize_search_path,
};
use super::provision_custody::{CANONICAL_ROLE_SPECS, OwnerCustodyDoc};
use postgres::Client;

const PROC_QUERY_SQL: &str = concat!(
    "SELECT p.oid, l.lanname, p.prosecdef, p.provolatile::text, p.proconfig, p.prosrc, ",
    "p.pronargs, pg_catalog.pg_get_userbyid(p.proowner), p.prokind::text, p.proretset, ",
    "p.pronargdefaults, pg_catalog.format_type(p.prorettype, NULL), ",
    "ARRAY(SELECT pg_catalog.format_type(t, NULL) FROM unnest(p.proargtypes) WITH ORDINALITY AS a(t, ord) ORDER BY ord), ",
    "p.proargmodes::text[] ",
    "FROM pg_catalog.pg_proc p ",
    "JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace ",
    "JOIN pg_catalog.pg_language l ON l.oid = p.prolang ",
    "WHERE n.nspname = $1 AND p.proname = $2"
);

fn expected_exec_group(qual: &str) -> DRes<Option<&'static str>> {
    if BROKER_FUNCS.contains(&qual) {
        Ok(Some("dw_m1_broker"))
    } else if TERRAIN_FUNCS.contains(&qual) {
        Ok(Some("dw_m1_terrain"))
    } else if PRIVATE_FUNCS.contains(&qual) {
        Ok(None)
    } else {
        Err(DeployError::unknown(format!("unclassified_proc:{qual}")))
    }
}

fn build_roles_to_check(
    doc: &OwnerCustodyDoc,
    err_status: DeployStatus,
) -> DRes<Vec<(String, String)>> {
    let mut roles_to_check: Vec<(String, String)> = CANONICAL_ROLE_SPECS
        .iter()
        .map(|s| (s.group.to_owned(), s.group.to_owned()))
        .collect();
    for spec in &CANONICAL_ROLE_SPECS {
        let login = doc
            .logins
            .get(spec.key)
            .ok_or_else(|| DeployError::at(err_status, "missing_custody_login"))?;
        roles_to_check.push((login.role.clone(), spec.group.to_owned()));
    }
    Ok(roles_to_check)
}

fn exact_proconfig_matches(proconfig: Option<Vec<String>>, expected_sp: &str) -> bool {
    let Some(items) = proconfig else {
        return false;
    };
    if items.len() != 1 {
        return false;
    }
    items[0]
        .strip_prefix("search_path=")
        .is_some_and(|v| normalize_search_path(v) == expected_sp)
}

fn modes_match(actual: Option<Vec<String>>, expected: &[char]) -> bool {
    match actual {
        None => expected.iter().all(|&m| m == 'i'),
        Some(modes) => {
            modes.len() == expected.len()
                && modes
                    .iter()
                    .zip(expected.iter())
                    .all(|(a, b)| a.len() == 1 && a.starts_with(*b))
        }
    }
}

fn verify_proc_signature(
    row: &postgres::Row,
    exp: &ExpectedProc,
    qual: &str,
    err_status: DeployStatus,
) -> DRes<()> {
    let prokind: String = row.get(8);
    let proretset: bool = row.get(9);
    let pronargdefaults: i16 = row.get(10);
    let return_type: String = row.get(11);
    let arg_types: Vec<String> = row.get(12);
    let arg_modes: Option<Vec<String>> = row.get(13);
    let sig_ok = prokind == "f"
        && proretset == exp.returns_set
        && pronargdefaults == 0
        && return_type == exp.return_type
        && arg_types == exp.arg_types
        && modes_match(arg_modes, &exp.arg_modes);
    if !sig_ok {
        return Err(DeployError::at(
            err_status,
            format!("proc_signature_mismatch:{qual}"),
        ));
    }
    Ok(())
}

fn verify_proc_metadata(
    row: &postgres::Row,
    exp: &ExpectedProc,
    admin_role: &str,
    qual: &str,
    err_status: DeployStatus,
) -> DRes<u32> {
    let oid: u32 = row.get(0);
    let lang: String = row.get(1);
    let secdef: bool = row.get(2);
    let vol: String = row.get(3);
    let proconfig: Option<Vec<String>> = row.get(4);
    let prosrc: String = row.get(5);
    let nargs: i16 = row.get(6);
    let owner: String = row.get(7);
    let sp_ok = exact_proconfig_matches(proconfig, &exp.search_path);
    let body_sha = sha256_hex(prosrc.replace("\r\n", "\n").as_bytes());
    let actual = (lang, secdef, vol, sp_ok, nargs, owner, body_sha);
    let expected = (
        exp.lang.clone(),
        exp.prosecdef,
        exp.provolatile.to_string(),
        true,
        exp.arg_count,
        admin_role.to_owned(),
        exp.body_sha256.clone(),
    );
    if actual != expected {
        return Err(DeployError::at(
            err_status,
            format!("proc_definition_mismatch:{qual}"),
        ));
    }
    verify_proc_signature(row, exp, qual, err_status)?;
    Ok(oid)
}

fn check_proc_role_exec(
    client: &mut Client,
    oid: u32,
    qual: &str,
    role_name: &str,
    role_grp: &str,
    allowed_group: Option<&str>,
    err_status: DeployStatus,
) -> DRes<()> {
    let can_exec: bool = client
        .query_one(
            "SELECT pg_catalog.has_function_privilege($1, $2::oid, 'EXECUTE')",
            &[&role_name, &oid],
        )
        .map_err(|_| DeployError::at(err_status, "proc_role_acl_failed"))?
        .get(0);
    if can_exec != (allowed_group == Some(role_grp)) {
        return Err(DeployError::at(
            err_status,
            format!("proc_acl_mismatch:{qual}"),
        ));
    }
    Ok(())
}

fn verify_proc_acls(
    client: &mut Client,
    oid: u32,
    qual: &str,
    roles_to_check: &[(String, String)],
    err_status: DeployStatus,
) -> DRes<()> {
    let pub_exec: bool = client
        .query_one(
            "SELECT pg_catalog.has_function_privilege('public', $1::oid, 'EXECUTE')",
            &[&oid],
        )
        .map_err(|_| DeployError::at(err_status, "proc_public_acl_failed"))?
        .get(0);
    if pub_exec {
        return Err(DeployError::at(
            err_status,
            format!("proc_public_execute_exposed:{qual}"),
        ));
    }
    let allowed_group = expected_exec_group(qual)?;
    for (role_name, role_grp) in roles_to_check {
        check_proc_role_exec(
            client,
            oid,
            qual,
            role_name,
            role_grp,
            allowed_group,
            err_status,
        )?;
    }
    Ok(())
}

fn verify_one_proc(
    client: &mut Client,
    qual: &str,
    exp: &ExpectedProc,
    admin_role: &str,
    roles_to_check: &[(String, String)],
    err_status: DeployStatus,
) -> DRes<()> {
    let rows = client
        .query(PROC_QUERY_SQL, &[&exp.schema, &exp.name])
        .map_err(|_| DeployError::at(err_status, format!("proc_query_failed:{qual}")))?;
    if rows.len() != 1 {
        return Err(DeployError::at(
            err_status,
            format!("proc_count_mismatch:{qual}"),
        ));
    }
    let oid = verify_proc_metadata(&rows[0], exp, admin_role, qual, err_status)?;
    verify_proc_acls(client, oid, qual, roles_to_check, err_status)
}

pub(super) fn verify_29_procs_and_acls(
    client: &mut Client,
    doc: &OwnerCustodyDoc,
    err_status: DeployStatus,
) -> DRes<()> {
    client
        .batch_execute("SET search_path = pg_catalog;")
        .map_err(|_| DeployError::at(err_status, "proc_search_path_setup_failed"))?;
    let expected = extract_final_procs()?;
    let roles_to_check = build_roles_to_check(doc, err_status)?;
    for qual in BROKER_FUNCS
        .iter()
        .chain(TERRAIN_FUNCS.iter())
        .chain(PRIVATE_FUNCS.iter())
    {
        let exp = expected
            .get(*qual)
            .ok_or_else(|| DeployError::unknown("proc_inventory_gap"))?;
        verify_one_proc(
            client,
            qual,
            exp,
            &doc.admin_role,
            &roles_to_check,
            err_status,
        )?;
    }
    Ok(())
}
