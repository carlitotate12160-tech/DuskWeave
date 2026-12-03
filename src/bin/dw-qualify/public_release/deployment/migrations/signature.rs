//! Finite embedded-migration SQL function signature and return-type normalization.

use super::super::input::{DRes, DeployError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ParsedSignature {
    pub arg_types: Vec<String>,
    pub arg_modes: Vec<char>,
    pub return_type: String,
    pub returns_set: bool,
}

fn normalize_pg_type(raw: &str, qual: &str) -> DRes<String> {
    let cleaned = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = cleaned.to_ascii_lowercase();
    match lower.as_str() {
        "int" | "int4" | "integer" => Ok("integer".to_owned()),
        "int8" | "bigint" => Ok("bigint".to_owned()),
        "bool" | "boolean" => Ok("boolean".to_owned()),
        "text" | "jsonb" | "uuid" | "uuid[]" | "void" => Ok(lower),
        "execution.inference_reservations" | "execution.live_effect_sessions" => Ok(lower),
        _ => Err(DeployError::unknown(format!(
            "migration_func_unsupported_type:{qual}"
        ))),
    }
}

fn step_arg_scanner(b: u8, depth: &mut usize) -> bool {
    match b {
        b'(' => *depth += 1,
        b')' => *depth = depth.saturating_sub(1),
        b',' if *depth == 0 => return true,
        _ => {}
    }
    false
}

fn split_top_level_commas(args: &str) -> Vec<&str> {
    let trimmed = args.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (idx, b) in trimmed.bytes().enumerate() {
        if step_arg_scanner(b, &mut depth) {
            parts.push(trimmed[start..idx].trim());
            start = idx + 1;
        }
    }
    parts.push(trimmed[start..].trim());
    parts
}

fn is_forbidden_arg_keyword(tok: &str) -> bool {
    matches!(
        tok.to_ascii_uppercase().as_str(),
        "OUT" | "INOUT" | "VARIADIC" | "DEFAULT"
    )
}

fn select_arg_type_token<'a>(tokens: &[&'a str], qual: &str) -> DRes<&'a str> {
    let rest = match tokens.first() {
        Some(t) if t.eq_ignore_ascii_case("IN") => &tokens[1..],
        _ => tokens,
    };
    match rest {
        [only] => Ok(*only),
        [_name, ty] => Ok(*ty),
        _ => Err(DeployError::unknown(format!(
            "migration_func_unsupported_arg_shape:{qual}"
        ))),
    }
}

fn parse_single_arg(raw_arg: &str, qual: &str) -> DRes<(char, String)> {
    if raw_arg.is_empty() || raw_arg.contains('=') {
        return Err(DeployError::unknown(format!(
            "migration_func_unsupported_arg:{qual}"
        )));
    }
    let tokens: Vec<&str> = raw_arg.split_whitespace().collect();
    if tokens.iter().any(|t| is_forbidden_arg_keyword(t)) {
        return Err(DeployError::unknown(format!(
            "migration_func_unsupported_arg_mode:{qual}"
        )));
    }
    let type_tok = select_arg_type_token(&tokens, qual)?;
    Ok(('i', normalize_pg_type(type_tok, qual)?))
}

fn parse_return_type(hdr: &str, qual: &str) -> DRes<(String, bool)> {
    let pos = hdr
        .find("RETURNS ")
        .ok_or_else(|| DeployError::unknown(format!("migration_func_missing_returns:{qual}")))?;
    let rest = hdr[pos + "RETURNS ".len()..].trim_start();
    let end = rest
        .find("LANGUAGE ")
        .ok_or_else(|| DeployError::unknown(format!("migration_func_missing_language:{qual}")))?;
    let ret_raw = rest[..end].trim();
    let upper = ret_raw.to_ascii_uppercase();
    if upper.starts_with("SETOF ") || upper.starts_with("TABLE") {
        return Err(DeployError::unknown(format!(
            "migration_func_unsupported_return:{qual}"
        )));
    }
    Ok((normalize_pg_type(ret_raw, qual)?, false))
}

pub(super) fn parse_function_signature(
    args_raw: &str,
    hdr: &str,
    qual: &str,
) -> DRes<ParsedSignature> {
    let mut arg_types = Vec::new();
    let mut arg_modes = Vec::new();
    for part in split_top_level_commas(args_raw) {
        let (mode, ty) = parse_single_arg(part, qual)?;
        arg_modes.push(mode);
        arg_types.push(ty);
    }
    let (return_type, returns_set) = parse_return_type(hdr, qual)?;
    Ok(ParsedSignature {
        arg_types,
        arg_modes,
        return_type,
        returns_set,
    })
}
