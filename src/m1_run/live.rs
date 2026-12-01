//! Live request identity admission, separate from deployment or execution grants.
use super::*;

impl RunRequest {
    pub fn live(&self) -> bool {
        if self.https_loop() {
            return self.execution_mode == "live"
                && [
                    crate::m1_inference_profile::HTTPS_LAB_RUN_PROFILE,
                    crate::m1_inference_profile::HTTPS_PUBLIC_RUN_PROFILE,
                ]
                .contains(&self.run_profile.as_str());
        }
        self.version == "m1_autonomous_run_request_v4"
    }

    pub(super) fn validate_live(&self) -> Res<()> {
        if self.https_loop() {
            return self.validate_https_live();
        }
        let valid = [
            [
                crate::m1_inference_profile::LIVE_RUN_PROFILE,
                crate::m1_inference_profile::LAB_RUN_PROFILE,
            ]
            .contains(&self.run_profile.as_str()),
            self.inference_profile.as_deref().is_some_and(|name| {
                crate::m1_inference_profile::live_binding(
                    &self.run_profile,
                    &self.execution_mode,
                    name,
                )
            }),
            !self.run_id.is_nil(),
            self.deadline_at_ms > 0,
            self.seed_names.len() == 1,
            self.seed_names.len() == self.context.candidates.len(),
            self.live_binding
                .as_ref()
                .is_some_and(|b| b.validate_for(&self.run_profile).is_ok()),
        ];
        if !valid.into_iter().all(|v| v) {
            return Err(Fail::Input("invalid_run_request"));
        }
        self.validate_seeds()?;
        if self.run_profile == crate::m1_inference_profile::LAB_RUN_PROFILE
            && self.seed_names[0]
                .name
                .strip_suffix(".duskweave.test")
                .is_none_or(|s| s.is_empty())
        {
            return Err(Fail::Input("invalid_run_seeds"));
        }
        Ok(())
    }

    fn validate_https_live(&self) -> Res<()> {
        let is_lab = self.run_profile == crate::m1_inference_profile::HTTPS_LAB_RUN_PROFILE;
        let seed_ok = !is_lab
            || self
                .seed_names
                .first()
                .is_some_and(|seed| seed.name == crate::m1_inference_profile::HTTPS_LAB_HOSTNAME);
        let valid = [
            self.inference_profile.as_deref().is_some_and(|name| {
                crate::m1_inference_profile::live_binding(
                    &self.run_profile,
                    &self.execution_mode,
                    name,
                )
            }),
            [
                crate::m1_inference_profile::HTTPS_LAB_RUN_PROFILE,
                crate::m1_inference_profile::HTTPS_PUBLIC_RUN_PROFILE,
            ]
            .contains(&self.run_profile.as_str()),
            !self.run_id.is_nil(),
            self.deadline_at_ms > 0,
            self.seed_names.len() == 1,
            self.seed_names.len() == self.context.candidates.len(),
            seed_ok,
            self.live_binding
                .as_ref()
                .is_some_and(|binding| binding.validate_for(&self.run_profile).is_ok()),
        ];
        if !valid.into_iter().all(|v| v) {
            return Err(Fail::Input("invalid_run_request"));
        }
        self.validate_seeds()
    }
}
