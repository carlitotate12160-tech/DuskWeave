//! Public HTTPS effect snapshot wire type and its truthful manifest/capacity projection.
//!
//! The snapshot is read by the Broker's accounting port inside the ContextPack's own
//! snapshot transaction. It describes remaining HEAD and episode capacity and the
//! original authority bounds; it is never a reservation, grant or refreshed premise.
use super::{AutonomousContext, EndpointBinding, HttpsContextBasis};
use crate::m1_https::{INTENT_DNS_UDP, INTENT_HTTPS_HEAD_V1};
use crate::{Fail, Res};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const PUBLIC_EFFECTS_VERSION: &str = "m1_public_https_effect_snapshot_v1";
/// Decision step 4 is terminal: it may explain and record but never offers an effect.
const LAST_EFFECT_STEP: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HeadAccounting {
    run_limit: u32,
    run_charged: u32,
    campaign_limit: u32,
    campaign_charged: u32,
    remaining: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EpisodeAccounting {
    run_limit: u32,
    run_charged: u32,
    campaign_limit: u32,
    campaign_charged: u32,
    remaining: u32,
    new_episode_required: bool,
}

/// Closed snapshot of public HEAD/episode accounting and original authority bounds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicEffectSnapshot {
    version: String,
    evaluated_at: i64,
    step_index: u32,
    head: HeadAccounting,
    episodes: EpisodeAccounting,
    run_deadline_at_ms: i64,
    authority_until_ms: i64,
}

fn remainder(limit: u32, charged: u32) -> u32 {
    limit.saturating_sub(charged)
}

impl PublicEffectSnapshot {
    pub(crate) fn from_value(raw: Value) -> Res<Self> {
        serde_json::from_value(raw).map_err(|_| Fail::Store("contract_decode"))
    }

    fn validate(&self, evaluated_at: i64) -> Res<()> {
        let head = &self.head;
        let episodes = &self.episodes;
        let sound = [
            self.version == PUBLIC_EFFECTS_VERSION,
            self.evaluated_at == evaluated_at,
            (1..=4).contains(&self.step_index),
            head.remaining
                == remainder(head.run_limit, head.run_charged)
                    .min(remainder(head.campaign_limit, head.campaign_charged)),
            episodes.remaining
                == remainder(episodes.run_limit, episodes.run_charged).min(remainder(
                    episodes.campaign_limit,
                    episodes.campaign_charged,
                )),
            0 < self.authority_until_ms && self.authority_until_ms <= self.run_deadline_at_ms,
        ];
        sound
            .into_iter()
            .all(|v| v)
            .then_some(())
            .ok_or(Fail::State("context_basis_mismatch"))
    }

    fn unavailable(&self, evaluated_at: i64) -> bool {
        self.step_index > LAST_EFFECT_STEP
            || self.authority_until_ms <= evaluated_at.saturating_mul(1000)
    }

    fn exhausted(&self) -> bool {
        self.head.remaining == 0
            || (self.episodes.new_episode_required && self.episodes.remaining == 0)
    }
}

pub(super) fn is_public(a: &AutonomousContext) -> bool {
    a.binding.run_profile == crate::m1_inference_profile::HTTPS_PUBLIC_RUN_PROFILE
}

/// A public run requires its snapshot; every other profile must not carry one.
pub(super) fn check_basis(ctx: &HttpsContextBasis, a: &AutonomousContext) -> Res<()> {
    match (is_public(a), &ctx.public_effects) {
        (true, Some(snapshot)) => snapshot.validate(ctx.basis.evaluated_at),
        (false, None) => Ok(()),
        (true, None) => Err(Fail::Store("context_capacity_unavailable")),
        (false, Some(_)) => Err(Fail::State("context_basis_mismatch")),
    }
}

fn head_availability(
    snapshot: &PublicEffectSnapshot,
    endpoints: &[EndpointBinding],
    evaluated_at: i64,
) -> &'static str {
    if snapshot.unavailable(evaluated_at) {
        return "unavailable";
    }
    if endpoints.is_empty() {
        return "requires_dns_premise";
    }
    if snapshot.exhausted() {
        return "budget_exhausted";
    }
    if !endpoints.iter().any(|ep| ep.is_fresh_at(evaluated_at)) {
        return "stale_premise";
    }
    "qualified"
}

/// DNS is never acquirable or refreshable in this revision; HEAD availability is explicit.
pub(super) fn manifests(
    a: &AutonomousContext,
    snapshot: &PublicEffectSnapshot,
    endpoints: &[EndpointBinding],
    evaluated_at: i64,
) -> Value {
    json!([
        {
            "availability": "unavailable",
            "execution_mode": "live",
            "profile": crate::m1_dns::PROFILE,
            "qualification_ref": a.binding.qualification_ref,
            "reference": INTENT_DNS_UDP,
            "release_sha256": a.binding.release_sha256,
            "schema": crate::m1_dns::SCHEMA,
            "transport": "udp"
        },
        {
            "availability": head_availability(snapshot, endpoints, evaluated_at),
            "execution_mode": "live",
            "profile": crate::m1_inference_profile::HTTPS_HEAD_PROFILE,
            "qualification_ref": a.binding.qualification_ref,
            "reference": INTENT_HTTPS_HEAD_V1,
            "release_sha256": a.binding.release_sha256,
            "schema": crate::m1_https::VERSION_HTTPS_IPC,
            "transport": "tcp_tls_http11_head"
        }
    ])
}

/// Effect capacity stays separate from inference capacity under `remaining_capacity`.
pub(super) fn attach_effects(raw: &mut Value, snapshot: &PublicEffectSnapshot) -> Res<()> {
    let effects = serde_json::to_value(snapshot).map_err(|_| Fail::Store("context_encode"))?;
    raw["remaining_capacity"]
        .as_object_mut()
        .ok_or(Fail::Store("context_encode"))?
        .insert("effects".into(), effects);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mission::AssetRef;
    use uuid::Uuid;

    const NOW: i64 = 1_700_000_100;

    fn snapshot(
        step: u32,
        head_left: u32,
        episodes_left: u32,
        new_episode: bool,
    ) -> PublicEffectSnapshot {
        PublicEffectSnapshot {
            version: PUBLIC_EFFECTS_VERSION.into(),
            evaluated_at: NOW,
            step_index: step,
            head: HeadAccounting {
                run_limit: 2,
                run_charged: 2 - head_left,
                campaign_limit: 2,
                campaign_charged: 2 - head_left,
                remaining: head_left,
            },
            episodes: EpisodeAccounting {
                run_limit: 3,
                run_charged: 3 - episodes_left,
                campaign_limit: 3,
                campaign_charged: 3 - episodes_left,
                remaining: episodes_left,
                new_episode_required: new_episode,
            },
            run_deadline_at_ms: (NOW + 500) * 1000,
            authority_until_ms: (NOW + 400) * 1000,
        }
    }

    fn endpoint(valid_until: i64) -> EndpointBinding {
        EndpointBinding {
            local_id: "endpoint_0".into(),
            asset_ref: AssetRef(Uuid::from_u128(0x21)),
            hostname: "probe.example.invalid".into(),
            ipv4: "93.184.216.34".into(),
            port: 443,
            approved_path: "/".into(),
            method: "HEAD".into(),
            parent_claim_id: Uuid::from_u128(0x55),
            parent_claim_revision: 1,
            resolver_ipv4: "1.1.1.1".into(),
            vantage_ref: Uuid::from_u128(7),
            perceived_at: NOW - 5,
            lowest_ttl_seconds: Some(120),
            valid_until,
        }
    }

    #[test]
    fn head_availability_follows_one_closed_precedence() {
        let fresh = [endpoint(NOW + 60)];
        let stale = [endpoint(NOW - 1)];
        let cases = [
            (snapshot(1, 2, 3, true), &fresh[..], "qualified"),
            (snapshot(1, 2, 3, true), &stale[..], "stale_premise"),
            (snapshot(1, 2, 3, true), &[][..], "requires_dns_premise"),
            (snapshot(1, 0, 3, true), &fresh[..], "budget_exhausted"),
            (snapshot(1, 2, 0, true), &fresh[..], "budget_exhausted"),
            // An already assigned episode does not need new-episode capacity.
            (snapshot(2, 1, 0, false), &fresh[..], "qualified"),
            // The terminal decision never offers an effect despite numeric capacity.
            (snapshot(4, 2, 3, true), &fresh[..], "unavailable"),
        ];
        for (snap, endpoints, expected) in cases {
            assert_eq!(head_availability(&snap, endpoints, NOW), expected);
        }
        let mut expired = snapshot(1, 2, 3, true);
        expired.authority_until_ms = NOW * 1000;
        assert_eq!(head_availability(&expired, &fresh, NOW), "unavailable");
    }

    #[test]
    fn validation_rejects_wrong_clock_arithmetic_and_version() {
        assert!(snapshot(1, 2, 3, true).validate(NOW).is_ok());
        assert!(snapshot(1, 2, 3, true).validate(NOW + 1).is_err());
        let mut wrong_remaining = snapshot(1, 1, 3, true);
        wrong_remaining.head.remaining = 2;
        assert!(wrong_remaining.validate(NOW).is_err());
        let mut unknown = snapshot(1, 2, 3, true);
        unknown.version = "m1_public_https_effect_snapshot_v2".into();
        assert!(unknown.validate(NOW).is_err());
        assert!(snapshot(5, 2, 3, true).validate(NOW).is_err());
        let mut inverted = snapshot(1, 2, 3, true);
        inverted.authority_until_ms = inverted.run_deadline_at_ms + 1;
        assert!(inverted.validate(NOW).is_err());
    }

    #[test]
    fn snapshot_wire_is_closed_and_attached_beside_inference_capacity() {
        let snap = snapshot(1, 2, 3, true);
        let mut raw = json!({"remaining_capacity": {"reservation_granted": false}});
        attach_effects(&mut raw, &snap).unwrap();
        assert_eq!(raw["remaining_capacity"]["reservation_granted"], false);
        let wire = raw["remaining_capacity"]["effects"].clone();
        assert_eq!(
            PublicEffectSnapshot::from_value(wire.clone()).unwrap(),
            snap
        );
        let mut extra = wire.clone();
        extra["unexpected"] = json!(true);
        assert!(PublicEffectSnapshot::from_value(extra).is_err());
        let mut negative = wire;
        negative["head"]["remaining"] = json!(-1);
        assert!(PublicEffectSnapshot::from_value(negative).is_err());
    }
}
