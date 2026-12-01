//! Source eligibility follows the admitted inference mode.
use super::*;
use crate::m1_https::VERSION_HTTPS_LOOP;
use crate::m1_inference_profile::HTTPS_PUBLIC_RUN_PROFILE;

#[derive(Deserialize)]
struct PermissionTuple {
    version: String,
    run_profile: Option<String>,
    execution_mode: Option<String>,
}

fn base_source_kind(execution_mode: Option<&str>) -> Option<TerrainSourceKind> {
    match execution_mode {
        Some("controlled_fixture") => Some(TerrainSourceKind::FixtureDnsAcquisition),
        Some("live") => Some(TerrainSourceKind::IssuedDnsAcquisition),
        None => Some(TerrainSourceKind::OperatorReviewedDns),
        _ => None,
    }
}

fn source_kind_allowed_tuple(
    version: Option<&str>,
    run_profile: Option<&str>,
    execution_mode: Option<&str>,
    kind: TerrainSourceKind,
) -> bool {
    if kind == TerrainSourceKind::OperatorReviewedDns
        && (version, run_profile, execution_mode)
            == (
                Some(VERSION_HTTPS_LOOP),
                Some(HTTPS_PUBLIC_RUN_PROFILE),
                Some("live"),
            )
    {
        return true;
    }
    base_source_kind(execution_mode) == Some(kind)
}

impl TerrainPublicView {
    pub(super) fn validate_source_mode(&self, mission: &MissionRegistered) -> Res<()> {
        let tuple = mission
            .fields
            .m1_inference_permission()
            .and_then(|perm| serde_json::to_value(perm).ok())
            .and_then(|val| serde_json::from_value::<PermissionTuple>(val).ok());
        let (ver, rp, mode) = match &tuple {
            Some(t) => (
                Some(t.version.as_str()),
                t.run_profile.as_deref(),
                t.execution_mode.as_deref(),
            ),
            None => (None, None, None),
        };
        if self
            .claims
            .iter()
            .any(|c| !source_kind_allowed_tuple(ver, rp, mode, c.source_kind))
        {
            return Err(Fail::Input("terrain_source_mode_mismatch"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::m1_inference_profile::{
        FIXTURE_PRO_V2_PROFILE, HTTPS_LAB_RESOLVER, HTTPS_LAB_RUN_PROFILE,
        HTTPS_PUBLIC_RUN_PROFILE, LAB_RUN_PROFILE, LIVE_RUN_PROFILE, PRO_V2_PROFILE, RUN_PROFILE,
    };
    use crate::mission::Mission;
    use serde_json::{Value, json};

    fn uid(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn base_limits() -> Value {
        json!({
            "context_bytes": 8192, "candidates": 8, "request_bytes": 16384,
            "configuration_bytes": 16384, "response_bytes": 65536, "calls_per_decision": 2,
            "output_tokens_per_call": 8192, "decision_wall_time_ms": 249000,
            "per_call_wall_time_ms": 122000, "soft_completion_ms": 120000,
            "shared_wall_time_ms": 244000, "phase_wall_time_ms": 254000,
            "cancel_grace_ms": 2000, "accounting_window_ms": 3000,
            "connect_time_ms": 5000, "proposal_bytes": 8192, "repair_bytes": 2048,
            "text_field_bytes": 1024, "repair_error_codes": 8, "json_depth": 32,
            "collection_entries": 64, "concurrency": 1
        })
    }

    fn field_classes(autonomous: bool) -> Value {
        let mut classes = vec![
            "mission_question_constraints",
            "scoped_opaque_references",
            "owner_qualified_summaries",
            "admitted_operator_premises",
            "manifest_availability",
            "omissions_unknown",
            "capacity",
            "admitted_repair_fields_codes",
        ];
        if autonomous {
            classes.push("admitted_campaign_decision_feedback");
        }
        json!(classes)
    }

    fn permission_json(
        version: &str,
        run_profile: Option<&str>,
        mode: Option<&str>,
        profile: &str,
        recipient: &str,
        resolver: Option<&str>,
    ) -> Value {
        let mut perm = json!({
            "version": version,
            "permission_id": uid(0x10), "engagement_id": uid(0x1), "campaign_id": uid(0x2),
            "operator_ref": uid(0x3), "authority_ref": uid(0x4), "authority_revision": 1,
            "mission_revision": 1, "goal_ref": uid(0x5), "exercise_mode": "blind",
            "recipient": recipient, "profile": profile,
            "field_classes": field_classes(run_profile.is_some()),
            "starts_at": 1700000001, "ends_at": 1700086399,
            "provider_terms_ref": uid(0x6), "provider_terms_approved": true,
            "campaign_limits": {
                "calls": 8, "request_bytes": 131072, "response_bytes": 524288,
                "output_token_capacity": 65536, "wall_time_ms": 996000
            },
            "operation_limits": base_limits()
        });
        if let Some(rp) = run_profile {
            perm["run_profile"] = json!(rp);
        }
        if let Some(m) = mode {
            perm["execution_mode"] = json!(m);
        }
        if let Some(res) = resolver {
            perm["live_binding"] = json!({
                "qualification_ref": uid(0x20), "release_sha256": "a".repeat(64),
                "resolver_ipv4": res
            });
        }
        perm
    }

    fn mission_with_permission(perm: Value, resolver: &str) -> MissionRegistered {
        let asset = uid(0x7);
        let reg = json!({
            "engagement_id": uid(0x1), "campaign_id": uid(0x2),
            "operator_ref": uid(0x3), "authority_ref": uid(0x4),
            "authority_revision": 1, "goal_ref": uid(0x5),
            "included_assets": [asset], "excluded_assets": [],
            "exercise_mode": "blind", "starts_at": 1700000000, "ends_at": 1700086400,
            "m1_permission": {
                "policy_version": 1, "ct_base_domain": "example.invalid",
                "provider_disclosure": "crt_sh", "vantage_ref": uid(0x8),
                "resolver_ipv4": resolver, "approved_path": "/",
                "starts_at": 1700000001, "ends_at": 1700086399,
                "excluded_names": [], "concurrency": 1,
                "contact_rules": [{"asset_ref": asset, "rule": {"exact": "probe.example.invalid"}, "priority": 1}],
                "discovery_rules": [{"label_suffix": "example.invalid"}],
                "campaign_limits": {"episodes": 3, "provider_calls": 8, "dns_questions": 3, "dns_followups": 1, "tcp_connections": 2, "head_requests": 2}
            },
            "m1_inference_permission": perm
        });
        let input = crate::input::parse_register(&serde_json::to_vec(&reg).unwrap()).unwrap();
        let (_, event) = Mission::register(
            &input,
            OperationId(uid(0x30)),
            EventId(uid(0x31)),
            1700000010,
        )
        .unwrap();
        event
    }

    fn view_with_source(kind: TerrainSourceKind) -> TerrainPublicView {
        let ids = TerrainIds::derive(
            EngagementId(uid(0x1)),
            CampaignId(uid(0x2)),
            OperationId(uid(0x40)),
        )
        .unwrap();
        TerrainPublicView {
            engagement_id: EngagementId(uid(0x1)),
            campaign_id: CampaignId(uid(0x2)),
            mission_revision: 1,
            registration_operation_id: OperationId(uid(0x30)),
            registration_event_id: EventId(uid(0x31)),
            vantage_ref: uid(0x8),
            evaluated_at: 1700000020,
            selected_assets: vec![AssetRef(uid(0x7))],
            omitted_by_claim_limit: 0,
            claims: vec![TerrainClaimSummary {
                claim_id: ids.claim_id,
                claim_revision: 1,
                previous_claim_revision: 0,
                operation_id: OperationId(uid(0x40)),
                event_id: ids.event_id,
                observation_id: ids.observation_id,
                material_id: ids.material_id,
                evaluation_id: ids.evaluation_id,
                asset_ref: AssetRef(uid(0x7)),
                vantage_ref: uid(0x8),
                source_kind: kind,
                claim_kind: CLAIM_KIND_DNS_IPV4.into(),
                trust_tier: TrustTier::Tier1,
                claim_status: TerrainClaimStatus::Observed,
                effective_status: EffectiveClaimStatus::Observed,
                corroborated: false,
                conflicted: false,
                integrity_hold: false,
                hold_frontier: None,
                temporal_frontier: 1700000015,
                perceived_at: 1700000015,
                uncertainty_seconds: 0,
                evaluated_at: 1700000020,
                valid_until: Some(1700000045),
                lowest_ttl_seconds: Some(30),
                answer_count: 1,
                completeness: DnsCompleteness::Complete,
                limitations: vec![DnsLimitation::SingleVantageOnly],
                outcome: EvaluationOutcome::QualifiedDnsClaim,
                freshness: ClaimFreshness::Fresh,
                routing_usable: true,
            }],
        }
    }

    fn assert_mismatch(mission: &MissionRegistered, kind: TerrainSourceKind) {
        assert_eq!(
            view_with_source(kind)
                .validate_source_mode(mission)
                .unwrap_err(),
            Fail::Input("terrain_source_mode_mismatch")
        );
    }

    fn assert_match(mission: &MissionRegistered, kind: TerrainSourceKind) {
        assert!(view_with_source(kind).validate_source_mode(mission).is_ok());
    }

    #[test]
    fn public_https_live_tuple_accepts_operator_and_issued_only() {
        let ep = "https://api.deepseek.com/responses";
        let perm = permission_json(
            "m1_https_loop_v1",
            Some(HTTPS_PUBLIC_RUN_PROFILE),
            Some("live"),
            PRO_V2_PROFILE,
            ep,
            Some("1.1.1.1"),
        );
        let m = mission_with_permission(perm, "1.1.1.1");
        assert_match(&m, TerrainSourceKind::OperatorReviewedDns);
        assert_match(&m, TerrainSourceKind::IssuedDnsAcquisition);
        assert_mismatch(&m, TerrainSourceKind::FixtureDnsAcquisition);
    }

    #[test]
    fn mixed_or_missing_tuple_fields_do_not_activate_operator_exception() {
        let mixed = [
            (
                Some("m1_inference_permission_v6"),
                Some(HTTPS_PUBLIC_RUN_PROFILE),
                Some("live"),
            ),
            (
                Some("m1_https_loop_v1"),
                Some(LIVE_RUN_PROFILE),
                Some("live"),
            ),
            (
                Some("m1_https_loop_v1"),
                Some(HTTPS_LAB_RUN_PROFILE),
                Some("live"),
            ),
            (
                Some("m1_https_loop_v1"),
                Some(HTTPS_PUBLIC_RUN_PROFILE),
                Some("controlled_fixture"),
            ),
            (None, Some(HTTPS_PUBLIC_RUN_PROFILE), Some("live")),
            (Some("m1_https_loop_v1"), None, Some("live")),
            (
                Some("m1_https_loop_v1"),
                Some(HTTPS_PUBLIC_RUN_PROFILE),
                Some("bogus"),
            ),
        ];
        for (ver, rp, mode) in mixed {
            assert!(!source_kind_allowed_tuple(
                ver,
                rp,
                mode,
                TerrainSourceKind::OperatorReviewedDns
            ));
        }
        assert!(source_kind_allowed_tuple(
            Some("m1_inference_permission_v1"),
            None,
            None,
            TerrainSourceKind::OperatorReviewedDns
        ));
        assert!(source_kind_allowed_tuple(
            None,
            None,
            None,
            TerrainSourceKind::OperatorReviewedDns
        ));
    }

    #[test]
    fn legacy_fixture_and_lab_lanes_keep_strict_source_rules() {
        use TerrainSourceKind::*;
        let ep_fx = "http://127.0.0.1:18083/responses";
        let ep_pub = "https://api.deepseek.com/responses";
        let fx = FIXTURE_PRO_V2_PROFILE;
        let cases = [
            (
                "m1_inference_permission_v5",
                Some(RUN_PROFILE),
                "controlled_fixture",
                fx,
                ep_fx,
                None,
                FixtureDnsAcquisition,
            ),
            (
                "m1_https_loop_v1",
                Some("m1_https_loop_v1"),
                "controlled_fixture",
                fx,
                ep_fx,
                None,
                FixtureDnsAcquisition,
            ),
            (
                "m1_inference_permission_v6",
                Some(LIVE_RUN_PROFILE),
                "live",
                PRO_V2_PROFILE,
                ep_pub,
                Some("1.1.1.1"),
                IssuedDnsAcquisition,
            ),
            (
                "m1_https_loop_v1",
                Some(HTTPS_LAB_RUN_PROFILE),
                "live",
                fx,
                ep_fx,
                Some(HTTPS_LAB_RESOLVER),
                IssuedDnsAcquisition,
            ),
        ];
        for (v, rp, md, pf, ep, rs, expected) in cases {
            let resv = rs.unwrap_or(HTTPS_LAB_RESOLVER);
            let m = mission_with_permission(permission_json(v, rp, Some(md), pf, ep, rs), resv);
            for k in [
                OperatorReviewedDns,
                FixtureDnsAcquisition,
                IssuedDnsAcquisition,
            ] {
                if k == expected {
                    assert_match(&m, k);
                } else {
                    assert_mismatch(&m, k);
                }
            }
        }
        let mut p = permission_json(
            "m1_inference_permission_v6",
            Some(LAB_RUN_PROFILE),
            Some("live"),
            "fixture-genai-responses-v1",
            ep_fx,
            Some(HTTPS_LAB_RESOLVER),
        );
        for (k, v) in [
            ("output_tokens_per_call", 4096),
            ("decision_wall_time_ms", 129000),
            ("per_call_wall_time_ms", 62000),
            ("soft_completion_ms", 60000),
            ("shared_wall_time_ms", 124000),
            ("phase_wall_time_ms", 134000),
        ] {
            p["operation_limits"][k] = json!(v);
        }
        assert_mismatch(
            &mission_with_permission(p, HTTPS_LAB_RESOLVER),
            OperatorReviewedDns,
        );
    }
}
