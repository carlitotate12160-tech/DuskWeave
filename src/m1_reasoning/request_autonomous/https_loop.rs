//! HTTPS-loop semantic material: the exact legacy reconstruction that historical calls
//! were bound to, plus the explicitly versioned corrected public branch. The immutable
//! ContextPack selects the branch (`remaining_capacity.effects`); no stored artifact is rewritten.
use super::super::schema;
use crate::m1_https::{INTENT_DNS_UDP, INTENT_HTTPS_HEAD_V1, VERSION_HTTPS_LOOP};
#[cfg(test)]
use public_effects::VERSION as PUBLIC_EFFECTS_VERSION;
use serde_json::{Value, json};

#[path = "https_loop/public_effects.rs"]
mod public_effects;

pub(super) const PUBLIC_HTTPS_INSTRUCTIONS: &str = "DuskWeave m1_https_loop_v1 public: propose one objective-led hypothesis, alternative, expected and falsifying observation, uncertainty, rationale and next intent over this immutable pack. APT41, Lazarus and Volt Typhoon are behavioral lenses, not permission. Use exact references[].id (asset_N, endpoint_N, terrain_N, previous_decision, mission) and manifests[].reference values only; propose an effect only when its manifest availability is qualified. DNS is unavailable in this run: no DNS acquisition or refresh can be proposed, and dependency_refresh is always none. A terrain_N source operator_reviewed_dns is operator-supplied DNS intake, not something this run observed. https-head-v1 tests one endpoint_N with one HEAD request; its outcome shows only that bounded endpoint observation and is not access, a foothold, whole-host reachability or objective fulfillment. remaining_capacity call and token figures describe inference only; effects holds separate HEAD and episode capacity and original time bounds. The effects snapshot is not a reservation or grant, and admission rechecks actual time, capacity and authority. A previous_decision hypothesis is earlier cognition, not an observed environment or access fact. retain, defer, stop, observe_more with a null manifest_reference or view_request, and synthesize_candidate_implementation as a capability-gap explanation keep their existing meanings and grant no effect. Never invent hostnames, IPv4s, paths, availability, access or scope. Return concise safe explanation only; output grants no dispatch.";

pub(super) const HTTPS_LOOP_INSTRUCTIONS: &str = "DuskWeave m1_https_loop_v1: propose one objective-led hypothesis, alternative, expected and falsifying observation, uncertainty, rationale and next intent over this immutable pack. APT41, Lazarus and Volt Typhoon are behavioral lenses, not permission. Use exact references[].id (asset_N, endpoint_N, terrain_N, previous_decision, mission) and qualified manifests[].reference (dns_udp, https-head-v1) values only. Never invent hostnames, IPv4s, paths, availability, access or scope. validate with https-head-v1 requires one asset_N and its issued endpoint_N, and may set dependency_refresh to none or dns_once_if_stale; all other categories must set dependency_refresh to none. Return concise safe explanation only; output grants no dispatch.";

/// Which semantic construction the immutable pack selects. An absent envelope is the
/// historical contract; a present one must be the known, well-formed public revision.
pub(in crate::m1_reasoning) fn https_loop_material(
    p: &Value,
    ids: &[String],
) -> Result<(String, Value), &'static str> {
    let Some(effects) = p["remaining_capacity"].get("effects") else {
        return Ok((
            HTTPS_LOOP_INSTRUCTIONS.to_owned(),
            https_schema(p, ids, true)?,
        ));
    };
    if !public_effects::closed(p, effects) {
        return Err("request_encode");
    }
    Ok((
        PUBLIC_HTTPS_INSTRUCTIONS.to_owned(),
        https_schema(p, ids, false)?,
    ))
}

// `refresh_allowed` is the historical contract; the corrected public revision passes false.
fn https_schema(p: &Value, ids: &[String], refresh_allowed: bool) -> Result<Value, &'static str> {
    let mut s = schema(ids);
    s["properties"]["version"]["enum"] = json!([VERSION_HTTPS_LOOP]);
    let refs = p["manifests"].as_array().ok_or("request_encode")?;
    apply_https_variants(&mut s, refs, refresh_allowed)?;
    Ok(s)
}

fn qualified_manifest(refs: &[Value], name: &str) -> bool {
    refs.iter()
        .any(|m| m["reference"] == name && m["availability"] == "qualified")
}

// The corrected public revision never offers DNS or a dependency refresh.
fn apply_https_variants(
    s: &mut Value,
    refs: &[Value],
    refresh_allowed: bool,
) -> Result<(), &'static str> {
    let has_dns = refresh_allowed && qualified_manifest(refs, INTENT_DNS_UDP);
    let variants = s["properties"]["next_intent"]["anyOf"]
        .as_array_mut()
        .ok_or("request_encode")?;
    for v in variants.iter_mut() {
        update_https_variant(v, has_dns)?;
    }
    if qualified_manifest(refs, INTENT_HTTPS_HEAD_V1) {
        variants.push(https_validate_variant(variants, refresh_allowed)?);
    }
    Ok(())
}

fn https_validate_variant(
    variants: &[Value],
    refresh_allowed: bool,
) -> Result<Value, &'static str> {
    let mut v = variants
        .iter()
        .find(|v| v["properties"]["category"]["enum"][0] == "validate")
        .cloned()
        .ok_or("request_encode")?;
    v["properties"]["manifest_reference"] = json!({"type":"string","enum":[INTENT_HTTPS_HEAD_V1]});
    let refresh: &[&str] = if refresh_allowed {
        &["none", "dns_once_if_stale"]
    } else {
        &["none"]
    };
    v["properties"]["dependency_refresh"] = json!({"type":"string","enum":refresh});
    push_required_refresh(&mut v)?;
    Ok(v)
}

fn push_required_refresh(v: &mut Value) -> Result<(), &'static str> {
    let req = v["required"].as_array_mut().ok_or("request_encode")?;
    req.push(json!("dependency_refresh"));
    req.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    Ok(())
}

fn update_https_variant(v: &mut Value, has_dns: bool) -> Result<(), &'static str> {
    let is_observe = v["properties"]["category"]["enum"][0].as_str() == Some("observe_more");
    v["properties"]["dependency_refresh"] = json!({"type":"string","enum":["none"]});
    push_required_refresh(v)?;
    if is_observe && has_dns {
        v["properties"]["manifest_reference"] =
            json!({"anyOf":[{"type":"null"},{"type":"string","enum":[INTENT_DNS_UDP]}]});
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn digest(text: &str) -> String {
        Sha256::digest(text.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn refresh_enums(schema: &Value) -> Vec<Value> {
        schema["properties"]["next_intent"]["anyOf"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["properties"]["dependency_refresh"]["enum"].clone())
            .collect()
    }

    fn effects() -> Value {
        json!({
            "version": PUBLIC_EFFECTS_VERSION, "evaluated_at": 1_700_000_100, "step_index": 1,
            "head": {"run_limit": 2, "run_charged": 0, "campaign_limit": 2, "campaign_charged": 0, "remaining": 2},
            "episodes": {"run_limit": 3, "run_charged": 0, "campaign_limit": 3, "campaign_charged": 0,
                "remaining": 3, "new_episode_required": true},
            "run_deadline_at_ms": 1_700_000_600_000i64, "authority_until_ms": 1_700_000_500_000i64
        })
    }

    fn public_pack(head: &str, dns: &str) -> Value {
        json!({
            "run_profile": crate::m1_inference_profile::HTTPS_PUBLIC_RUN_PROFILE,
            "execution_mode": "live",
            "evaluated_at": 1_700_000_100,
            "remaining_capacity": {"effects": effects()},
            "manifests": [
                {"reference": "dns_udp", "availability": dns},
                {"reference": "https-head-v1", "availability": head}
            ]
        })
    }

    fn validate_head_variants(schema: &Value) -> Vec<&Value> {
        schema["properties"]["next_intent"]["anyOf"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v["properties"]["manifest_reference"]["enum"] == json!(["https-head-v1"]))
            .collect()
    }

    #[test]
    fn legacy_instruction_bytes_and_refresh_contract_are_preserved() {
        assert_eq!(
            digest(HTTPS_LOOP_INSTRUCTIONS),
            "70b384baceaffc3e089e9029fba6cb9297c1b3f7f81f11011530ae11dcfb7d37"
        );
        let pack = json!({"manifests": [
            {"reference": "dns_udp", "availability": "qualified"},
            {"reference": "https-head-v1", "availability": "qualified"}]});
        let ids = ["asset_0".to_owned(), "endpoint_0".to_owned()];
        let (instructions, schema) = https_loop_material(&pack, &ids).unwrap();
        assert_eq!(instructions, HTTPS_LOOP_INSTRUCTIONS);
        let head = validate_head_variants(&schema);
        assert_eq!(
            head[0]["properties"]["dependency_refresh"]["enum"],
            json!(["none", "dns_once_if_stale"])
        );
    }

    #[test]
    fn https_schema_forbids_refresh_when_manifest_null_or_unavailable() {
        let pack_unavail = json!({
            "manifests": [
                {"reference": "dns_udp", "availability": "qualified"},
                {"reference": "https-head-v1", "availability": "requires_dns_premise"}
            ]
        });
        let (_, schema_unavail) = https_loop_material(&pack_unavail, &["asset_0".into()]).unwrap();
        assert!(
            refresh_enums(&schema_unavail)
                .iter()
                .all(|e| *e == json!(["none"]))
        );
        let pack_qual = json!({
            "manifests": [
                {"reference": "dns_udp", "availability": "qualified"},
                {"reference": "https-head-v1", "availability": "qualified"}
            ]
        });
        let (_, schema_qual) =
            https_loop_material(&pack_qual, &["asset_0".into(), "endpoint_0".into()]).unwrap();
        for v in schema_qual["properties"]["next_intent"]["anyOf"]
            .as_array()
            .unwrap()
        {
            if v["properties"]["manifest_reference"]["type"] == "null" {
                assert_eq!(
                    v["properties"]["dependency_refresh"]["enum"],
                    json!(["none"])
                );
            } else if v["properties"]["category"]["enum"] == json!(["validate"]) {
                assert_eq!(
                    v["properties"]["manifest_reference"],
                    json!({"type": "string", "enum": ["https-head-v1"]})
                );
                assert_eq!(
                    v["properties"]["dependency_refresh"]["enum"],
                    json!(["none", "dns_once_if_stale"])
                );
            }
        }
    }

    #[test]
    fn public_schema_offers_head_only_when_qualified_and_never_dns_or_refresh() {
        let ids = ["asset_0".to_owned(), "endpoint_0".to_owned()];
        let (instructions, schema) =
            https_loop_material(&public_pack("qualified", "qualified"), &ids).unwrap();
        assert_eq!(instructions, PUBLIC_HTTPS_INSTRUCTIONS);
        let head = validate_head_variants(&schema);
        assert_eq!(head.len(), 1);
        assert_eq!(
            head[0]["properties"]["dependency_refresh"]["enum"],
            json!(["none"])
        );
        let text = serde_json::to_string(&schema).unwrap();
        // Even a forged "qualified" DNS manifest cannot offer DNS in the corrected revision.
        assert!(!text.contains("dns_udp") && !text.contains("dns_once_if_stale"));
        assert!(refresh_enums(&schema).iter().all(|e| *e == json!(["none"])));
        for head in [
            "budget_exhausted",
            "stale_premise",
            "requires_dns_premise",
            "unavailable",
        ] {
            let (_, closed) = https_loop_material(&public_pack(head, "unavailable"), &ids).unwrap();
            assert!(validate_head_variants(&closed).is_empty(), "{head}");
        }
    }

    #[test]
    fn nested_accounting_must_be_closed_and_arithmetically_consistent() {
        let ids = ["asset_0".to_owned()];
        let edits = [
            ("/remaining_capacity/effects/head", json!({})),
            ("/remaining_capacity/effects/episodes", json!({})),
            ("/remaining_capacity/effects/head/remaining", json!(1)),
            ("/remaining_capacity/effects/head/run_charged", json!(-1)),
            ("/remaining_capacity/effects/head/run_limit", json!(2.5)),
            ("/remaining_capacity/effects/head/run_limit", json!(3)),
            ("/remaining_capacity/effects/episodes/run_limit", json!(2)),
            (
                "/remaining_capacity/effects/head/campaign_charged",
                json!("0"),
            ),
            (
                "/remaining_capacity/effects/episodes/new_episode_required",
                json!(1),
            ),
            ("/remaining_capacity/effects/step_index", json!(0)),
            ("/remaining_capacity/effects/step_index", json!(5)),
            ("/remaining_capacity/effects/evaluated_at", json!(1)),
            (
                "/remaining_capacity/effects/authority_until_ms",
                json!(1_700_000_600_001i64),
            ),
            ("/remaining_capacity/effects/run_deadline_at_ms", json!(0)),
            ("/remaining_capacity/effects/head/remaining", Value::Null),
        ];
        for (pointer, value) in edits {
            let mut pack = public_pack("qualified", "unavailable");
            *pack.pointer_mut(pointer).unwrap() = value;
            assert_eq!(
                https_loop_material(&pack, &ids),
                Err("request_encode"),
                "{pointer}"
            );
        }
    }

    #[test]
    fn expired_or_exhausted_but_consistent_snapshot_still_builds_no_action_semantics() {
        let ids = ["asset_0".to_owned()];
        let mut pack = public_pack("budget_exhausted", "unavailable");
        pack["remaining_capacity"]["effects"]["head"] = json!({"run_limit": 2, "run_charged": 2, "campaign_limit": 2, "campaign_charged": 2, "remaining": 0});
        pack["remaining_capacity"]["effects"]["authority_until_ms"] = json!(1_000);
        pack["remaining_capacity"]["effects"]["run_deadline_at_ms"] = json!(1_000);
        let (instructions, schema) = https_loop_material(&pack, &ids).unwrap();
        assert_eq!(instructions, PUBLIC_HTTPS_INSTRUCTIONS);
        assert!(validate_head_variants(&schema).is_empty());
    }

    #[test]
    fn unknown_null_malformed_or_wrong_profile_envelopes_fail_closed() {
        let ids = ["asset_0".to_owned()];
        let edits = [
            ("/remaining_capacity/effects", Value::Null),
            ("/remaining_capacity/effects", json!({})),
            ("/remaining_capacity/effects", json!(PUBLIC_EFFECTS_VERSION)),
            (
                "/remaining_capacity/effects/version",
                json!("m1_public_https_effect_snapshot_v2"),
            ),
            ("/remaining_capacity/effects/extra", json!(1)),
            ("/remaining_capacity/effects/head", json!(2)),
            ("/run_profile", json!("autonomous-https-genai-lab-v1")),
            ("/execution_mode", json!("controlled_fixture")),
        ];
        for (pointer, value) in edits {
            let mut pack = public_pack("qualified", "unavailable");
            match pack.pointer_mut(pointer) {
                Some(slot) => *slot = value,
                None => pack["remaining_capacity"]["effects"]["extra"] = value,
            }
            assert_eq!(
                https_loop_material(&pack, &ids),
                Err("request_encode"),
                "{pointer}"
            );
        }
    }
}
