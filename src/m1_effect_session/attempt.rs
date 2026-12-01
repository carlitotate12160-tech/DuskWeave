//! Attempt-scoped session state and traits for multi-attempt `m1_https_loop_v1` LAB runs.
use super::EffectPhase;
use crate::m1_https::HttpsHeadResult;
use crate::m1_https::ipc::{HttpsIpcRequest, HttpsPhase, HttpsSafeResult};
use crate::{Fail, Res};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AttemptKind {
    Dns,
    RefreshDns,
    Head,
}

impl AttemptKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dns => "dns",
            Self::RefreshDns => "refresh_dns",
            Self::Head => "head",
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HttpsAttemptSession {
    pub run_id: Uuid,
    pub step_index: u32,
    pub attempt_id: Uuid,
    pub request: HttpsIpcRequest,
    pub result_ref: Uuid,
    pub phase: EffectPhase,
    pub possibly_started: bool,
    pub granted_phase: Option<HttpsPhase>,
    pub attempt_deadline_at_ms: i64,
    pub result: Option<HttpsSafeResult>,
    pub disposal_confirmed: bool,
}

impl HttpsAttemptSession {
    fn phase_start_ok(&self) -> bool {
        match self.phase {
            EffectPhase::Reserved => !self.possibly_started && !self.disposal_confirmed,
            EffectPhase::Stopped => true,
            EffectPhase::Closed => self.disposal_confirmed,
            EffectPhase::MayStart | EffectPhase::ResultRecorded => {
                self.possibly_started && self.granted_phase.is_some()
            }
        }
    }

    fn phase_result_ok(&self) -> bool {
        match self.phase {
            EffectPhase::Reserved | EffectPhase::MayStart => self.result.is_none(),
            EffectPhase::ResultRecorded => self.result.is_some(),
            EffectPhase::Stopped | EffectPhase::Closed => true,
        }
    }

    pub fn validate_history(&self) -> Res<()> {
        self.request.validate_shape()?;
        let valid = [
            !self.run_id.is_nil(),
            (1..=4).contains(&self.step_index),
            self.step_index == self.request.step_index,
            !self.attempt_id.is_nil(),
            self.attempt_id == self.request.attempt,
            !self.result_ref.is_nil(),
            self.result_ref == self.request.result_id,
            self.attempt_deadline_at_ms > 0,
            self.attempt_deadline_at_ms <= self.request.episode_deadline_at_ms,
            self.phase_start_ok(),
            self.phase_result_ok(),
            self.possibly_started || (self.granted_phase.is_none() && self.result.is_none()),
        ];
        if !valid.into_iter().all(|v| v) {
            return Err(Fail::Store("live_effect_decode"));
        }
        self.validate_stored_result()
    }

    fn validate_stored_result(&self) -> Res<()> {
        if let Some(result) = &self.result {
            let granted = self
                .granted_phase
                .ok_or(Fail::Store("live_effect_decode"))?;
            result
                .validate_historical_for(&self.request, granted)
                .map_err(|_| Fail::Store("live_effect_decode"))?;
            result
                .into_head_result(&self.request)
                .map_err(|_| Fail::Store("live_effect_decode"))?;
        }
        Ok(())
    }

    pub fn launchable(&self) -> bool {
        [
            self.phase == EffectPhase::Reserved,
            !self.possibly_started,
            self.granted_phase.is_none(),
            self.result.is_none(),
            !self.disposal_confirmed,
        ]
        .into_iter()
        .all(|v| v)
    }
}

pub trait HttpsAttemptStore {
    fn reserve_head(&mut self, run: Uuid, step_index: u32) -> Res<HttpsAttemptSession>;
    fn inspect_head(&mut self, attempt: Uuid) -> Res<HttpsAttemptSession>;
    fn current_deadline(&mut self, session: &HttpsAttemptSession) -> Res<i64>;
    fn may_start(&mut self, session: &HttpsAttemptSession) -> Res<i64>;
    fn advance_phase(&mut self, session: &HttpsAttemptSession, phase: HttpsPhase) -> Res<i64>;
    fn record_result(
        &mut self,
        session: &HttpsAttemptSession,
        result: &HttpsSafeResult,
        head_result: &HttpsHeadResult,
    ) -> Res<()>;
    fn stop(&mut self, session: &HttpsAttemptSession) -> Res<()>;
    fn close_disposed(&mut self, session: &HttpsAttemptSession) -> Res<()>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::m1_https::ipc::{HttpsLimits, HttpsOutcome};
    use crate::m1_https::result::PUBLIC_SCOPE_LIMITATION;
    use crate::m1_https::{INTENT_HTTPS_HEAD_V1, RedirectDisposition};
    use crate::m1_inference_profile::HTTPS_PUBLIC_RUN_PROFILE;

    fn sample_request() -> HttpsIpcRequest {
        let u = |b: u128| Uuid::from_u128(b);
        HttpsIpcRequest {
            schema: "m1_https_ipc_v1".into(),
            kind: "REQUEST".into(),
            attempt: u(1),
            session_generation: 1,
            sequence: 0,
            engagement_id: u(2),
            campaign_id: u(3),
            decision_id: u(4),
            run_id: u(5),
            step_index: 1,
            attempt_kind: "head".into(),
            result_id: u(6),
            profile: INTENT_HTTPS_HEAD_V1.into(),
            execution_mode: "live".into(),
            run_profile: HTTPS_PUBLIC_RUN_PROFILE.into(),
            release_sha256: "a".repeat(64),
            qualification_ref: u(7),
            asset_ref: u(8),
            endpoint_ref: "endpoint_0".into(),
            hostname: "probe.example.invalid".into(),
            ipv4: "93.184.216.34".into(),
            port: 443,
            approved_path: "/".into(),
            method: "HEAD".into(),
            parent_claim_id: u(9),
            parent_claim_revision: 1,
            resolver_ipv4: "1.1.1.1".into(),
            vantage_ref: u(10),
            permission_id: u(11),
            expected_mission_revision: 1,
            authority_evaluated_at_ms: 1_700_000_000_000,
            claim_valid_until_s: 1_700_000_120,
            episode_deadline_at_ms: 1_700_000_005_000,
            deadline_at_ms: 1_700_000_005_000,
            max_duration_ms: 5000,
            limits: HttpsLimits::fixed(),
        }
    }

    fn sample_session(phase: EffectPhase) -> HttpsAttemptSession {
        let request = sample_request();
        HttpsAttemptSession {
            run_id: request.run_id,
            step_index: request.step_index,
            attempt_id: request.attempt,
            result_ref: request.result_id,
            attempt_deadline_at_ms: request.deadline_at_ms,
            request,
            phase,
            possibly_started: false,
            granted_phase: None,
            result: None,
            disposal_confirmed: phase == EffectPhase::Closed,
        }
    }

    fn sample_result(q: &HttpsIpcRequest) -> HttpsSafeResult {
        HttpsSafeResult {
            schema: "m1_https_ipc_v1".into(),
            kind: "RESULT".into(),
            attempt: q.attempt,
            session_generation: q.session_generation,
            sequence: 7,
            outcome: HttpsOutcome::HeadResponse,
            observed_at_ms: q.authority_evaluated_at_ms + 10,
            network_bytes: 256,
            header_bytes: 128,
            status_code: 200,
            tls_category: "none".into(),
            redirect: RedirectDisposition::None,
            limitations: vec![
                PUBLIC_SCOPE_LIMITATION.into(),
                "head_response_does_not_prove_access_or_objective_completion".into(),
            ],
        }
    }

    #[test]
    fn validate_history_handles_never_started_and_malformed_states() {
        let resv = sample_session(EffectPhase::Reserved);
        assert!(resv.validate_history().is_ok() && resv.launchable());

        for phase in [EffectPhase::Stopped, EffectPhase::Closed] {
            let s = sample_session(phase);
            assert!(
                s.validate_history().is_ok(),
                "{phase:?} never-started valid"
            );
            assert!(!s.launchable(), "{phase:?} must never be launchable");

            let mut with_grant = sample_session(phase);
            with_grant.granted_phase = Some(HttpsPhase::Connect);
            assert!(with_grant.validate_history().is_err());

            let mut with_res = sample_session(phase);
            with_res.result = Some(sample_result(&with_res.request));
            assert!(with_res.validate_history().is_err());
        }

        let mut unconfirmed_close = sample_session(EffectPhase::Closed);
        unconfirmed_close.disposal_confirmed = false;
        assert!(unconfirmed_close.validate_history().is_err());

        for phase in [EffectPhase::MayStart, EffectPhase::ResultRecorded] {
            let unstarted = sample_session(phase);
            assert!(unstarted.validate_history().is_err());
            assert!(!unstarted.launchable());
        }

        let mut may_start = sample_session(EffectPhase::MayStart);
        may_start.possibly_started = true;
        assert!(may_start.validate_history().is_err());
        may_start.granted_phase = Some(HttpsPhase::Connect);
        assert!(may_start.validate_history().is_ok() && !may_start.launchable());

        let mut rec_no_res = sample_session(EffectPhase::ResultRecorded);
        rec_no_res.possibly_started = true;
        rec_no_res.granted_phase = Some(HttpsPhase::Head);
        assert!(rec_no_res.validate_history().is_err());

        let mut rec_ok = rec_no_res.clone();
        rec_ok.result = Some(sample_result(&rec_ok.request));
        assert!(rec_ok.validate_history().is_ok() && !rec_ok.launchable());

        let mut closed_after_start = sample_session(EffectPhase::Closed);
        closed_after_start.possibly_started = true;
        closed_after_start.granted_phase = Some(HttpsPhase::Head);
        closed_after_start.result = Some(sample_result(&closed_after_start.request));
        assert!(closed_after_start.validate_history().is_ok() && !closed_after_start.launchable());
    }
}
