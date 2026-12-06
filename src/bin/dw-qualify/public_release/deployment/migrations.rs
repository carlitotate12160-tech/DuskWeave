//! Embedded immutable 0041 migration corpus, transaction metadata, 29-function inventory, and signature parser.

mod signature;

use super::super::descriptor::sha256_hex;
use super::input::{DRes, DeployError};
use signature::parse_function_signature;
use std::collections::BTreeMap;

pub(super) const SELF_TRANSACTIONAL_MIGRATIONS: [&str; 11] = [
    "0007", "0032", "0033", "0034", "0035", "0036", "0037", "0038", "0039", "0040", "0041",
];

pub(super) fn migration_owns_transaction(num: &str) -> bool {
    SELF_TRANSACTIONAL_MIGRATIONS.contains(&num)
}

pub(super) fn wrap_migration_sql(num: &str, admin_role: &str, body: &str) -> String {
    if migration_owns_transaction(num) {
        format!("SET ROLE {admin_role};\n{body}")
    } else {
        format!("BEGIN;\nSET LOCAL ROLE {admin_role};\n{body}\nCOMMIT;\n")
    }
}

pub(super) const NATIVE_MIGRATIONS_0041: [(&str, &str); 39] = [
    (
        "0001",
        include_str!("../../../../../migrations/0001_mission_registration.sql"),
    ),
    (
        "0002",
        include_str!("../../../../../migrations/0002_planning_assessment.sql"),
    ),
    (
        "0003",
        include_str!("../../../../../migrations/0003_trajectory_planning_history.sql"),
    ),
    (
        "0005",
        include_str!("../../../../../migrations/0005_mission_withdrawal.sql"),
    ),
    (
        "0007",
        include_str!("../../../../../migrations/0007_planning_eligibility.sql"),
    ),
    (
        "0008",
        include_str!("../../../../../migrations/0008_m1_session_fence.sql"),
    ),
    (
        "0009",
        include_str!("../../../../../migrations/0009_m1_prepared_withdrawal.sql"),
    ),
    (
        "0010",
        include_str!("../../../../../migrations/0010_m1_inference_reservation.sql"),
    ),
    (
        "0011",
        include_str!("../../../../../migrations/0011_m1_context_capacity.sql"),
    ),
    (
        "0012",
        include_str!("../../../../../migrations/0012_native_inference.sql"),
    ),
    (
        "0013",
        include_str!("../../../../../migrations/0013_inference_profile_and_continuation.sql"),
    ),
    (
        "0014",
        include_str!("../../../../../migrations/0014_m1_terrain.sql"),
    ),
    (
        "0015",
        include_str!("../../../../../migrations/0015_m1_terrain_context_view.sql"),
    ),
    (
        "0016",
        include_str!("../../../../../migrations/0016_autonomous_inference_profile.sql"),
    ),
    (
        "0017",
        include_str!("../../../../../migrations/0017_autonomous_fixture_run.sql"),
    ),
    (
        "0018",
        include_str!("../../../../../migrations/0018_issued_fixture_terrain.sql"),
    ),
    (
        "0019",
        include_str!("../../../../../migrations/0019_provider_fixture_feedback.sql"),
    ),
    (
        "0020",
        include_str!("../../../../../migrations/0020_m1_run_diagnostics.sql"),
    ),
    (
        "0021",
        include_str!("../../../../../migrations/0021_inference_lifecycle.sql"),
    ),
    (
        "0022",
        include_str!("../../../../../migrations/0022_genai_inference_intent.sql"),
    ),
    (
        "0023",
        include_str!("../../../../../migrations/0023_live_effect_sessions.sql"),
    ),
    (
        "0024",
        include_str!("../../../../../migrations/0024_live_authority_fence.sql"),
    ),
    (
        "0025",
        include_str!("../../../../../migrations/0025_live_dns_attempts.sql"),
    ),
    (
        "0026",
        include_str!("../../../../../migrations/0026_live_dns_results.sql"),
    ),
    (
        "0027",
        include_str!("../../../../../migrations/0027_live_terrain_issuance.sql"),
    ),
    (
        "0028",
        include_str!("../../../../../migrations/0028_genai_live_permission.sql"),
    ),
    (
        "0029",
        include_str!("../../../../../migrations/0029_genai_live_intent.sql"),
    ),
    (
        "0030",
        include_str!("../../../../../migrations/0030_genai_live_run.sql"),
    ),
    (
        "0031",
        include_str!("../../../../../migrations/0031_proposal_admission_diagnostics.sql"),
    ),
    (
        "0032",
        include_str!("../../../../../migrations/0032_catalog_resolution.sql"),
    ),
    (
        "0033",
        include_str!("../../../../../migrations/0033_deepseek_pro_profile.sql"),
    ),
    (
        "0034",
        include_str!("../../../../../migrations/0034_run_lease_coordination.sql"),
    ),
    (
        "0035",
        include_str!("../../../../../migrations/0035_pro_budget_c_v2.sql"),
    ),
    (
        "0036",
        include_str!("../../../../../migrations/0036_live_context_purpose.sql"),
    ),
    (
        "0037",
        include_str!("../../../../../migrations/0037_https_loop.sql"),
    ),
    (
        "0038",
        include_str!("../../../../../migrations/0038_https_lab.sql"),
    ),
    (
        "0039",
        include_str!("../../../../../migrations/0039_https_provider_fixture.sql"),
    ),
    (
        "0040",
        include_str!("../../../../../migrations/0040_https_public_admission.sql"),
    ),
    (
        "0041",
        include_str!("../../../../../migrations/0041_https_public_head_lineage.sql"),
    ),
];

pub(super) const BROKER_FUNCS: [&str; 20] = [
    "execution.inference_profile_matches",
    "execution.inference_reservation",
    "execution.inference_window_ms",
    "execution.run_start",
    "execution.run_current",
    "execution.run_unknown",
    "execution.run_stop",
    "execution.mark_https_loop_effect_unknown",
    "execution.live_https_loop_dns_reserve",
    "execution.live_https_loop_head_reserve",
    "execution.live_attempt_current",
    "execution.live_attempt_may_start",
    "execution.live_attempt_head_phase",
    "execution.live_attempt_dns_result",
    "execution.live_attempt_head_result",
    "execution.live_attempt_stop",
    "execution.read_https_loop_head_result",
    "execution.run_summary_without_diagnostics",
    "terrain.current_dns_context_view",
    "execution.block_https_loop_head",
];

pub(super) const TERRAIN_FUNCS: [&str; 1] = ["terrain.accept_https_observation"];

pub(super) const PRIVATE_FUNCS: [&str; 8] = [
    "execution.genai_expected_intent",
    "execution.genai_binding_valid",
    "execution.assert_successor_pack",
    "execution.assert_autonomous_pack",
    "execution.assert_current_pack_terrain",
    "cognition.successor_reasoning_identity",
    "execution.private_live_attempt_bound",
    "execution.private_live_https_result_shape",
];

#[derive(Debug, Clone)]
pub(super) struct ExpectedProc {
    pub schema: String,
    pub name: String,
    pub lang: String,
    pub prosecdef: bool,
    pub provolatile: char,
    pub search_path: String,
    pub body_sha256: String,
    pub arg_count: i16,
    pub arg_names: Vec<Option<String>>,
    pub arg_types: Vec<String>,
    pub arg_modes: Vec<char>,
    pub return_type: String,
    pub returns_set: bool,
}

pub(super) fn normalize_search_path(raw: &str) -> String {
    raw.chars().filter(|c| !c.is_ascii_whitespace()).collect()
}

fn find_next_create_function(sql: &str, from: usize) -> Option<(usize, usize)> {
    let slice = &sql[from..];
    let p1 = slice.find("CREATE OR REPLACE FUNCTION ");
    let p2 = slice.find("CREATE FUNCTION ");
    match (p1, p2) {
        (Some(a), Some(b)) if a <= b => {
            Some((from + a, from + a + "CREATE OR REPLACE FUNCTION ".len()))
        }
        (Some(a), None) => Some((from + a, from + a + "CREATE OR REPLACE FUNCTION ".len())),
        (_, Some(b)) => Some((from + b, from + b + "CREATE FUNCTION ".len())),
        (None, None) => None,
    }
}

fn find_matching_paren(s: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (idx, b) in s.bytes().enumerate() {
        if b == b'(' {
            depth += 1;
        } else if b == b')' {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(idx);
            }
        }
    }
    None
}

fn extract_lang(hdr: &str) -> DRes<String> {
    let pos = hdr
        .find("LANGUAGE ")
        .ok_or_else(|| DeployError::unknown("migration_func_missing_language"))?;
    let rest = hdr[pos + "LANGUAGE ".len()..].trim_start();
    let tok: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect();
    if tok.is_empty() {
        return Err(DeployError::unknown("migration_func_empty_language"));
    }
    Ok(tok)
}

fn extract_search_path(hdr: &str) -> DRes<String> {
    let pos = hdr
        .find("SET search_path")
        .ok_or_else(|| DeployError::unknown("migration_func_missing_search_path"))?;
    let after_eq = hdr[pos..]
        .split_once('=')
        .map(|x| x.1)
        .ok_or_else(|| DeployError::unknown("migration_func_malformed_search_path"))?;
    let line = after_eq.lines().next().unwrap_or("");
    Ok(normalize_search_path(line))
}

fn extract_provolatile(hdr: &str) -> char {
    if hdr.contains("IMMUTABLE") {
        'i'
    } else if hdr.contains("STABLE") {
        's'
    } else {
        'v'
    }
}

fn split_proc_sig(rest: &str) -> DRes<(&str, &str, &str, &str, usize)> {
    let open_p = rest
        .find('(')
        .ok_or_else(|| DeployError::unknown("migration_func_missing_paren"))?;
    let qual = rest[..open_p].trim();
    let (schema, name) = qual
        .split_once('.')
        .ok_or_else(|| DeployError::unknown("migration_func_unqualified_name"))?;
    let close_rel = find_matching_paren(&rest[open_p..])
        .ok_or_else(|| DeployError::unknown("migration_func_unclosed_paren"))?;
    let args_raw = &rest[open_p + 1..open_p + close_rel];
    Ok((qual, schema, name, args_raw, open_p + close_rel + 1))
}

fn extract_proc_body<'a>(after_args: &'a str, qual: &str) -> DRes<(&'a str, &'a str, usize)> {
    let as_pos = after_args
        .find("AS $$")
        .ok_or_else(|| DeployError::unknown(format!("migration_func_missing_dollar:{qual}")))?;
    let hdr = &after_args[..as_pos];
    let body_start = as_pos + "AS $$".len();
    let body_end_rel = after_args[body_start..]
        .find("$$")
        .ok_or_else(|| DeployError::unknown(format!("migration_func_unclosed_body:{qual}")))?;
    let body = &after_args[body_start..body_start + body_end_rel];
    Ok((hdr, body, body_start + body_end_rel + 2))
}

pub(super) fn parse_one_proc(sql: &str, name_start: usize) -> DRes<(String, ExpectedProc, usize)> {
    let rest = &sql[name_start..];
    let (qual, schema, name, args_raw, after_sig) = split_proc_sig(rest)?;
    let (hdr, body, body_rel_end) = extract_proc_body(&rest[after_sig..], qual)?;
    let sig = parse_function_signature(args_raw, hdr, qual)?;
    let arg_count = i16::try_from(sig.arg_types.len())
        .map_err(|_| DeployError::unknown(format!("migration_func_arg_overflow:{qual}")))?;
    let proc_info = ExpectedProc {
        schema: schema.to_owned(),
        name: name.to_owned(),
        lang: extract_lang(hdr)?,
        prosecdef: hdr.contains("SECURITY DEFINER"),
        provolatile: extract_provolatile(hdr),
        search_path: extract_search_path(hdr)?,
        body_sha256: sha256_hex(body.as_bytes()),
        arg_count,
        arg_names: sig.arg_names,
        arg_types: sig.arg_types,
        arg_modes: sig.arg_modes,
        return_type: sig.return_type,
        returns_set: sig.returns_set,
    };
    let next_cursor = name_start + after_sig + body_rel_end;
    Ok((qual.to_owned(), proc_info, next_cursor))
}

fn is_selected_29_proc(qual: &str) -> bool {
    BROKER_FUNCS.contains(&qual) || TERRAIN_FUNCS.contains(&qual) || PRIVATE_FUNCS.contains(&qual)
}

fn scan_migration_procs(sql: &str, map: &mut BTreeMap<String, ExpectedProc>) -> DRes<()> {
    let mut cursor = 0usize;
    while let Some((_stmt_start, name_start)) = find_next_create_function(sql, cursor) {
        let rest = &sql[name_start..];
        let (qual, _, _, _, after_sig) = split_proc_sig(rest)?;
        let (_, _, body_rel_end) = extract_proc_body(&rest[after_sig..], qual)?;
        if is_selected_29_proc(qual) {
            let (q, proc_info, _) = parse_one_proc(sql, name_start)?;
            map.insert(q, proc_info);
        }
        cursor = name_start + after_sig + body_rel_end;
    }
    Ok(())
}

pub(super) fn extract_final_procs() -> DRes<BTreeMap<String, ExpectedProc>> {
    let mut map = BTreeMap::new();
    for (_id, raw) in NATIVE_MIGRATIONS_0041 {
        scan_migration_procs(&raw.replace("\r\n", "\n"), &mut map)?;
    }
    if let Some(req) = BROKER_FUNCS
        .iter()
        .chain(TERRAIN_FUNCS.iter())
        .chain(PRIVATE_FUNCS.iter())
        .find(|req| !map.contains_key(**req))
    {
        return Err(DeployError::unknown(format!("missing_embedded_proc:{req}")));
    }
    Ok(map)
}
