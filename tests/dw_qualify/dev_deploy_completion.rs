//! Real terminal-tail faults, late success after the last durable write, and quarantine evidence.

use super::super::dev_deploy::{
    DevDeployReceipt, clear_test_hooks, run_dev_deploy, run_dev_deploy_with_budget,
    run_dev_inspect_with_now,
};
use super::super::host::resolve_core_account;
use super::super::input::{DRes, DeployEnv, DeployStatus, new_random_uuid_v4, system_now_ms};
use super::super::process::OperationBudget;
use super::super::test_hooks;
use super::deployment_fixture::TestWorkspace;
use super::deployment_resources::run_psql_admin_strict;
use super::dev_deploy::helpers;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Clears every thread-local deployment hook, also when an assertion fails.
pub(super) struct HookReset;

impl Drop for HookReset {
    fn drop(&mut self) {
        clear_test_hooks();
        test_hooks::set_terminal_hook(None);
        test_hooks::set_clocks(None, None);
        test_hooks::set_fail_stage(None);
        test_hooks::set_unknown_fail_stage(None);
    }
}

pub(super) struct DevFixture {
    pub ws: TestWorkspace,
    pub env: DeployEnv,
    art: PathBuf,
    native: PathBuf,
}

pub(super) struct DevAttempt {
    pub op_id: String,
    pub now: i64,
    pub valid_until: i64,
    request: PathBuf,
}

impl DevFixture {
    pub(super) fn new(tag: &str) -> Self {
        let ws = TestWorkspace::create(tag, true, true);
        let env = ws.deploy_env(false);
        let core = resolve_core_account(&env).unwrap();
        let _ = helpers::provision_test_pg(&env, &new_random_uuid_v4().unwrap().to_string(), &core);
        let art = helpers::write_dev_artifacts(&ws, "art_t", 21);
        let native = helpers::write_native_exe(&ws.root, "nat_t");
        Self {
            ws,
            env,
            art,
            native,
        }
    }

    /// Expires earlier grants and removes the active manifest so another deploy is admissible.
    pub(super) fn attempt(&self) -> DevAttempt {
        let now = system_now_ms().unwrap();
        run_psql_admin_strict(
            self.ws.pg_container.as_deref().unwrap(),
            &self.ws.database,
            &format!(
                "UPDATE execution.live_qualifications SET valid_until_ms = {};",
                now - 5_000
            ),
        )
        .unwrap();
        let _ = fs::remove_file(&self.ws.active_manifest);
        let op_id = new_random_uuid_v4().unwrap().to_string();
        let valid_until = now + 600_000;
        let request = helpers::write_protected_req(
            &self.ws,
            &format!("req-{op_id}.json"),
            &op_id,
            &self.art,
            &self.native,
            now - 10_000,
            valid_until,
        );
        DevAttempt {
            op_id,
            now,
            valid_until,
            request,
        }
    }

    pub(super) fn deploy(&self, a: &DevAttempt) -> DRes<DevDeployReceipt> {
        helpers::install_pass_hooks();
        run_dev_deploy(&["--input", a.request.to_str().unwrap()], &self.env, a.now)
    }

    fn deploy_within(&self, a: &DevAttempt, budget: OperationBudget) -> DRes<DevDeployReceipt> {
        helpers::install_pass_hooks();
        run_dev_deploy_with_budget(
            &["--input", a.request.to_str().unwrap()],
            &self.env,
            a.now,
            budget,
        )
    }

    fn evidence(&self, a: &DevAttempt, leaf: &str) -> serde_json::Value {
        serde_json::from_slice(&fs::read(self.ws.report_root.join(&a.op_id).join(leaf)).unwrap())
            .unwrap()
    }

    /// An earlier READY receipt exists, yet neither the journal nor `--inspect` promotes it.
    fn assert_not_ready(&self, a: &DevAttempt, disposition: &str) {
        assert_eq!(
            self.evidence(a, "deploy-receipt.json")["status"],
            "READY_DEV_HOST"
        );
        let journal = self.evidence(a, "phase-journal.json");
        assert_eq!(journal["phase"], "completion_failed");
        assert_eq!(journal["status"], "UNKNOWN");
        let view = run_dev_inspect_with_now(&a.op_id, &self.env, a.now).unwrap();
        assert_eq!(view.effective_disposition, disposition);
        assert!(view.failure_record.is_some());
    }
}

fn assert_unknown(res: DRes<DevDeployReceipt>, reason: &str) {
    let err = res.expect_err("terminal tail must not report readiness");
    assert_eq!(
        (err.status, err.reason.as_str()),
        (DeployStatus::Unknown, reason)
    );
}

#[test]
fn dev_deploy_pg_terminal_tail_refuses_late_success_and_quarantines() {
    let _reset = HookReset;
    let fx = DevFixture::new("dd_tail");

    let control = fx.attempt();
    let started = Instant::now();
    let receipt = fx.deploy(&control).expect("clean success control");
    let normal = started.elapsed();
    assert_eq!(receipt.status, "READY_DEV_HOST");
    let view = run_dev_inspect_with_now(&control.op_id, &fx.env, control.now).unwrap();
    assert_eq!(view.effective_disposition, "READY_CANDIDATE");

    // Window expires only after the receipt, journal, and directory syncs are durable.
    let late = fx.attempt();
    let expired = late.valid_until;
    test_hooks::set_terminal_hook(Some(Box::new(move |_| {
        test_hooks::set_clocks(Some(expired), None);
    })));
    assert_unknown(
        fx.deploy(&late),
        "post_publish_freshness_manifest_disabled:validity_window_exhausted_before_completion",
    );
    test_hooks::set_clocks(None, None);
    assert!(!fx.ws.active_manifest.exists());
    fx.assert_not_ready(&late, "MANIFEST_DISABLED_SQL_COMMITTED_REFUSED");

    // Same expiry while invalidation also fails: the matching manifest stays readable.
    let stuck = fx.attempt();
    let expired = stuck.valid_until;
    test_hooks::set_terminal_hook(Some(Box::new(move |_| {
        test_hooks::set_clocks(Some(expired), None);
        test_hooks::set_fail_stage(Some("manifest_disable".to_owned()));
    })));
    assert_unknown(
        fx.deploy(&stuck),
        "post_publish_freshness_manifest_invalidation_unresolved:validity_window_exhausted_before_completion",
    );
    test_hooks::set_clocks(None, None);
    test_hooks::set_fail_stage(None);
    assert!(fx.ws.active_manifest.exists());
    fx.assert_not_ready(&stuck, "UNKNOWN_UNRESOLVED_ACTIVE_MANIFEST_PRESENT");

    // Completion journal publication fails after the receipt, and so does invalidation.
    let torn = fx.attempt();
    test_hooks::set_unknown_fail_stage(Some("dev_completion_journal".to_owned()));
    test_hooks::set_fail_stage(Some("manifest_disable".to_owned()));
    assert_unknown(
        fx.deploy(&torn),
        "post_publish_journal_manifest_invalidation_unresolved:injected_fault:dev_completion_journal",
    );
    test_hooks::set_unknown_fail_stage(None);
    test_hooks::set_fail_stage(None);
    fx.assert_not_ready(&torn, "UNKNOWN_UNRESOLVED_ACTIVE_MANIFEST_PRESENT");

    // The original operation budget, not a replacement, runs out during the tail.
    let slow = fx.attempt();
    let total = (normal * 2 + Duration::from_secs(10)).max(Duration::from_secs(20));
    assert!(
        total <= Duration::from_secs(90),
        "deploy latency exceeds bounded test headroom: {normal:?}"
    );
    test_hooks::set_terminal_hook(Some(Box::new(move |original| {
        original
            .check_remaining()
            .expect("original budget live at terminal publication");
        std::thread::sleep(total);
    })));
    let budget =
        OperationBudget::with_caps(total, Duration::from_secs(30), Duration::from_millis(500));
    assert_unknown(
        fx.deploy_within(&slow, budget),
        "post_publish_freshness_manifest_disabled:operation_deadline_exceeded",
    );
    assert!(!fx.ws.active_manifest.exists());
    fx.assert_not_ready(&slow, "MANIFEST_DISABLED_SQL_COMMITTED_REFUSED");
}
