//! Closed wire check of the public effect snapshot carried by a corrected public pack.
//!
//! This decoder lives on the reasoning side so semantic construction never depends on the
//! context producer. It verifies immutable wire consistency only: it does not attest the
//! historical ledger, compare against today's clock or grant any effect. An expired or
//! exhausted snapshot is a valid informational object; the final authority recomputes
//! actual capacity.
use serde::Deserialize;
use serde_json::Value;

pub(super) const VERSION: &str = "m1_public_https_effect_snapshot_v1";
const RUN_HEAD_CAP: u32 = 2;
const RUN_EPISODE_CAP: u32 = 3;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Head {
    run_limit: u32,
    run_charged: u32,
    campaign_limit: u32,
    campaign_charged: u32,
    remaining: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Episodes {
    run_limit: u32,
    run_charged: u32,
    campaign_limit: u32,
    campaign_charged: u32,
    remaining: u32,
    #[expect(
        dead_code,
        reason = "closed shape: presence and boolean type are the check"
    )]
    new_episode_required: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Effects {
    version: String,
    evaluated_at: i64,
    step_index: u32,
    head: Head,
    episodes: Episodes,
    run_deadline_at_ms: i64,
    authority_until_ms: i64,
}

/// Saturating remainder of the tighter of the run and campaign limits.
fn tighter(run: (u32, u32), campaign: (u32, u32)) -> u32 {
    run.0
        .saturating_sub(run.1)
        .min(campaign.0.saturating_sub(campaign.1))
}

/// True only for the known public revision on a public live pack with consistent wire values.
pub(super) fn closed(pack: &Value, effects: &Value) -> bool {
    let Ok(e) = Effects::deserialize(effects) else {
        return false;
    };
    let (h, ep) = (&e.head, &e.episodes);
    [
        pack["run_profile"] == crate::m1_inference_profile::HTTPS_PUBLIC_RUN_PROFILE,
        pack["execution_mode"] == "live",
        e.version == VERSION,
        pack["evaluated_at"].as_i64() == Some(e.evaluated_at),
        (1..=4).contains(&e.step_index),
        (h.run_limit, ep.run_limit) == (RUN_HEAD_CAP, RUN_EPISODE_CAP),
        h.remaining
            == tighter(
                (h.run_limit, h.run_charged),
                (h.campaign_limit, h.campaign_charged),
            ),
        ep.remaining
            == tighter(
                (ep.run_limit, ep.run_charged),
                (ep.campaign_limit, ep.campaign_charged),
            ),
        0 < e.authority_until_ms && e.authority_until_ms <= e.run_deadline_at_ms,
    ]
    .into_iter()
    .all(|ok| ok)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pack() -> Value {
        json!({
            "run_profile": crate::m1_inference_profile::HTTPS_PUBLIC_RUN_PROFILE,
            "execution_mode": "live", "evaluated_at": 100,
            "remaining_capacity": {"effects": {
                "version": VERSION, "evaluated_at": 100, "step_index": 4,
                "head": {"run_limit": 2, "run_charged": 2, "campaign_limit": 1,
                    "campaign_charged": 5, "remaining": 0},
                "episodes": {"run_limit": 3, "run_charged": 0, "campaign_limit": 3,
                    "campaign_charged": 0, "remaining": 3, "new_episode_required": false},
                "run_deadline_at_ms": 50_000, "authority_until_ms": 50_000}}
        })
    }

    fn check(p: &Value) -> bool {
        closed(p, &p["remaining_capacity"]["effects"])
    }

    #[test]
    fn expired_exhausted_terminal_overcharged_snapshot_is_still_well_formed() {
        assert!(check(&pack()));
    }

    #[test]
    fn counts_must_be_nonnegative_integers_and_shapes_closed() {
        for (pointer, value) in [
            ("/remaining_capacity/effects/head/run_charged", json!(-1)),
            (
                "/remaining_capacity/effects/head/run_charged",
                json!(4_294_967_296i64),
            ),
            ("/remaining_capacity/effects/head/run_charged", json!(1.5)),
            (
                "/remaining_capacity/effects/head/campaign_limit",
                json!("1"),
            ),
            ("/remaining_capacity/effects/head", json!({})),
            ("/remaining_capacity/effects/episodes", Value::Null),
            (
                "/remaining_capacity/effects/episodes/new_episode_required",
                json!(0),
            ),
            ("/remaining_capacity/effects/episodes/extra", json!(1)),
        ] {
            let mut p = pack();
            match p.pointer_mut(pointer) {
                Some(slot) => *slot = value,
                None => p["remaining_capacity"]["effects"]["episodes"]["extra"] = value,
            }
            assert!(!check(&p), "{pointer}");
        }
    }

    #[test]
    fn caps_clock_step_and_arithmetic_are_enforced() {
        for (pointer, value) in [
            ("/remaining_capacity/effects/head/run_limit", json!(3)),
            ("/remaining_capacity/effects/episodes/run_limit", json!(2)),
            ("/remaining_capacity/effects/head/remaining", json!(1)),
            ("/remaining_capacity/effects/episodes/remaining", json!(2)),
            ("/remaining_capacity/effects/step_index", json!(0)),
            ("/remaining_capacity/effects/step_index", json!(5)),
            ("/remaining_capacity/effects/evaluated_at", json!(99)),
            (
                "/remaining_capacity/effects/authority_until_ms",
                json!(50_001),
            ),
            ("/remaining_capacity/effects/authority_until_ms", json!(0)),
            (
                "/remaining_capacity/effects/version",
                json!("m1_public_https_effect_snapshot_v2"),
            ),
            ("/execution_mode", json!("controlled_fixture")),
        ] {
            let mut p = pack();
            *p.pointer_mut(pointer).unwrap() = value;
            assert!(!check(&p), "{pointer}");
        }
    }
}
