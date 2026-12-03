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
    "p.proargmodes::text[], p.proargnames ",
    "FROM pg_catalog.pg_proc p ",
    "JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace ",
    "JOIN pg_catalog.pg_language l ON l.oid = p.prolang ",
    "WHERE n.nspname = $1 AND p.proname = $2"
);

pub(super) fn extract_required_bool(
    row: &postgres::Row,
    col: usize,
    err_status: DeployStatus,
    reason: &str,
) -> DRes<bool> {
    row.try_get::<_, Option<bool>>(col)
        .map_err(|_| DeployError::at(err_status, reason))?
        .ok_or_else(|| DeployError::at(err_status, reason))
}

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

fn names_match(actual: Option<Vec<String>>, expected: &[Option<String>]) -> bool {
    let all_unnamed = expected.iter().all(Option::is_none);
    match actual {
        None => all_unnamed,
        Some(names) => {
            !all_unnamed
                && names.len() == expected.len()
                && names.iter().zip(expected.iter()).all(|(a, exp)| match exp {
                    Some(name) => a == name,
                    None => a.is_empty(),
                })
        }
    }
}

fn row_field<'a, T: postgres::types::FromSql<'a>>(
    row: &'a postgres::Row,
    col: usize,
    err_status: DeployStatus,
    reason: &str,
) -> DRes<T> {
    row.try_get(col)
        .map_err(|_| DeployError::at(err_status, reason))
}

fn proc_call_shape_matches(
    row: &postgres::Row,
    exp: &ExpectedProc,
    qual: &str,
    err_status: DeployStatus,
) -> DRes<bool> {
    let tag = format!("proc_signature_decode_failed:{qual}");
    let prokind: String = row_field(row, 8, err_status, &tag)?;
    let proretset: bool = row_field(row, 9, err_status, &tag)?;
    let pronargdefaults: i16 = row_field(row, 10, err_status, &tag)?;
    Ok((prokind.as_str(), proretset, pronargdefaults) == ("f", exp.returns_set, 0))
}

fn verify_proc_signature(
    row: &postgres::Row,
    exp: &ExpectedProc,
    qual: &str,
    err_status: DeployStatus,
) -> DRes<()> {
    let shape_ok = proc_call_shape_matches(row, exp, qual, err_status)?;
    let tag = format!("proc_signature_decode_failed:{qual}");
    let return_type: String = row_field(row, 11, err_status, &tag)?;
    let arg_types: Vec<String> = row_field(row, 12, err_status, &tag)?;
    let arg_modes: Option<Vec<String>> = row_field(row, 13, err_status, &tag)?;
    let arg_names: Option<Vec<String>> = row_field(row, 14, err_status, &tag)?;
    let sig_ok = [
        shape_ok,
        return_type == exp.return_type,
        arg_types == exp.arg_types,
        modes_match(arg_modes, &exp.arg_modes),
        names_match(arg_names, &exp.arg_names),
    ]
    .into_iter()
    .all(|v| v);
    if !sig_ok {
        return Err(DeployError::at(
            err_status,
            format!("proc_signature_mismatch:{qual}"),
        ));
    }
    Ok(())
}

fn verify_proc_definition(
    row: &postgres::Row,
    exp: &ExpectedProc,
    qual: &str,
    err_status: DeployStatus,
) -> DRes<()> {
    let tag = format!("proc_metadata_decode_failed:{qual}");
    let lang: String = row_field(row, 1, err_status, &tag)?;
    let secdef: bool = row_field(row, 2, err_status, &tag)?;
    let vol: String = row_field(row, 3, err_status, &tag)?;
    let proconfig: Option<Vec<String>> = row_field(row, 4, err_status, &tag)?;
    let prosrc: String = row_field(row, 5, err_status, &tag)?;
    let sp_ok = exact_proconfig_matches(proconfig, &exp.search_path);
    let body_sha = sha256_hex(prosrc.replace("\r\n", "\n").as_bytes());
    let actual = (lang, secdef, vol, sp_ok, body_sha);
    let expected = (
        exp.lang.clone(),
        exp.prosecdef,
        exp.provolatile.to_string(),
        true,
        exp.body_sha256.clone(),
    );
    if actual != expected {
        return Err(DeployError::at(
            err_status,
            format!("proc_definition_mismatch:{qual}"),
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
    let tag = format!("proc_metadata_decode_failed:{qual}");
    let oid: u32 = row_field(row, 0, err_status, &tag)?;
    verify_proc_definition(row, exp, qual, err_status)?;
    let nargs: i16 = row_field(row, 6, err_status, &tag)?;
    let owner: String = row_field(row, 7, err_status, &tag)?;
    if (nargs, owner.as_str()) != (exp.arg_count, admin_role) {
        return Err(DeployError::at(
            err_status,
            format!("proc_definition_mismatch:{qual}"),
        ));
    }
    verify_proc_signature(row, exp, qual, err_status)?;
    Ok(oid)
}

struct ProcAclTarget<'a> {
    oid: u32,
    schema: &'a str,
    qual: &'a str,
}

fn check_proc_role_exec(
    client: &mut Client,
    target: &ProcAclTarget<'_>,
    role_name: &str,
    role_grp: &str,
    allowed_group: Option<&str>,
    err_status: DeployStatus,
) -> DRes<()> {
    let row = client
        .query_one(
            "SELECT pg_catalog.has_function_privilege($1, $2::oid, 'EXECUTE'), \
                    pg_catalog.has_function_privilege($1, $2::oid, 'EXECUTE WITH GRANT OPTION'), \
                    pg_catalog.has_schema_privilege($1, $3, 'USAGE')",
            &[&role_name, &target.oid, &target.schema],
        )
        .map_err(|_| DeployError::at(err_status, "proc_role_acl_failed"))?;
    let qual = target.qual;
    let null_tag = format!("proc_acl_null:{qual}");
    let can_exec = extract_required_bool(&row, 0, err_status, &null_tag)?;
    let can_grant = extract_required_bool(&row, 1, err_status, &null_tag)?;
    let has_usage = extract_required_bool(
        &row,
        2,
        err_status,
        &format!("proc_schema_usage_null:{qual}"),
    )?;
    let should_exec = allowed_group == Some(role_grp);
    for (refused, reason) in [
        (can_grant, "proc_execute_grant_option_exposed"),
        (can_exec != should_exec, "proc_acl_mismatch"),
        (
            (should_exec, has_usage) == (true, false),
            "proc_schema_usage_missing",
        ),
    ] {
        if refused {
            return Err(DeployError::at(err_status, format!("{reason}:{qual}")));
        }
    }
    Ok(())
}

fn verify_proc_public_and_grant_options(
    client: &mut Client,
    oid: u32,
    qual: &str,
    err_status: DeployStatus,
) -> DRes<()> {
    let row = client
        .query_one(
            "SELECT pg_catalog.has_function_privilege('public', $1::oid, 'EXECUTE'), \
                    pg_catalog.has_function_privilege('public', $1::oid, 'EXECUTE WITH GRANT OPTION'), \
                    (SELECT EXISTS (SELECT 1 FROM pg_catalog.aclexplode(p.proacl) a \
                                    WHERE a.is_grantable AND a.grantee <> p.proowner) \
                     FROM pg_catalog.pg_proc p WHERE p.oid = $1::oid)",
            &[&oid],
        )
        .map_err(|_| DeployError::at(err_status, "proc_public_acl_failed"))?;
    let null_tag = format!("proc_public_acl_null:{qual}");
    let pub_exec = extract_required_bool(&row, 0, err_status, &null_tag)?;
    let pub_grant = extract_required_bool(&row, 1, err_status, &null_tag)?;
    let any_grant = extract_required_bool(&row, 2, err_status, &null_tag)?;
    if pub_exec {
        return Err(DeployError::at(
            err_status,
            format!("proc_public_execute_exposed:{qual}"),
        ));
    }
    if [pub_grant, any_grant].contains(&true) {
        return Err(DeployError::at(
            err_status,
            format!("proc_execute_grant_option_exposed:{qual}"),
        ));
    }
    Ok(())
}

fn verify_proc_acls(
    client: &mut Client,
    oid: u32,
    schema: &str,
    qual: &str,
    roles_to_check: &[(String, String)],
    err_status: DeployStatus,
) -> DRes<()> {
    verify_proc_public_and_grant_options(client, oid, qual, err_status)?;
    let target = ProcAclTarget { oid, schema, qual };
    let allowed_group = expected_exec_group(qual)?;
    for (role_name, role_grp) in roles_to_check {
        check_proc_role_exec(
            client,
            &target,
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
    verify_proc_acls(client, oid, &exp.schema, qual, roles_to_check, err_status)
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
