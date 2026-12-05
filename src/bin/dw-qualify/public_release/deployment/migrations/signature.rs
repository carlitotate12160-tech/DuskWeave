//! Finite embedded-migration SQL function signature and return-type normalization.

use super::super::input::{DRes, DeployError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ParsedSignature {
    pub arg_names: Vec<Option<String>>,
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

fn normalize_arg_name(raw: &str, qual: &str) -> DRes<String> {
    let lower = raw.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let ok = !bytes.is_empty()
        && bytes.len() <= 63
        && (bytes[0].is_ascii_lowercase() || bytes[0] == b'_')
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_');
    if !ok {
        return Err(DeployError::unknown(format!(
            "migration_func_unsupported_arg_name:{qual}"
        )));
    }
    Ok(lower)
}

fn select_arg_name_and_type<'a>(tokens: &[&'a str], qual: &str) -> DRes<(Option<String>, &'a str)> {
    let input_mode = tokens.first().is_some_and(|t| t.eq_ignore_ascii_case("IN"));
    let rest = &tokens[usize::from(input_mode)..];
    match rest {
        [only] => Ok((None, *only)),
        [name, ty] => Ok((Some(normalize_arg_name(name, qual)?), *ty)),
        _ => Err(DeployError::unknown(format!(
            "migration_func_unsupported_arg_shape:{qual}"
        ))),
    }
}

fn parse_single_arg(raw_arg: &str, qual: &str) -> DRes<(Option<String>, char, String)> {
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
    let (name, type_tok) = select_arg_name_and_type(&tokens, qual)?;
    Ok((name, 'i', normalize_pg_type(type_tok, qual)?))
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
    let mut arg_names = Vec::new();
    let mut arg_types = Vec::new();
    let mut arg_modes = Vec::new();
    for part in split_top_level_commas(args_raw) {
        let (name, mode, ty) = parse_single_arg(part, qual)?;
        arg_names.push(name);
        arg_modes.push(mode);
        arg_types.push(ty);
    }
    let (return_type, returns_set) = parse_return_type(hdr, qual)?;
    Ok(ParsedSignature {
        arg_names,
        arg_types,
        arg_modes,
        return_type,
        returns_set,
    })
}
