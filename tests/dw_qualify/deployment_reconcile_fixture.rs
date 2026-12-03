//! Reusable fresh-process reconciliation fixture context and exact-result assertion runner.

use super::super::input::{DeployEnv, DeployStatus};
use super::super::test_hooks;
use super::deployment_fixture::TestWorkspace;
use super::deployment_harness::{emit_completion_witness, run_fresh_phase_child_with_witness};
use super::deployment_resources::OwnedTempDir;
use serde::{Deserialize, Serialize};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::ExitCode;

pub(super) const RECONCILE_CTX_ENV: &str = "TEST_PDC_RECONCILE_CTX";

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct ReconcileCtx {
    pub ws_root: PathBuf,
    pub report_root: PathBuf,
    pub config_root: PathBuf,
    pub install_bin_dir: PathBuf,
    pub active_manifest: PathBuf,
    pub lock_path: PathBuf,
    pub op_dir: PathBuf,
    pub op_exe: PathBuf,
    pub op_commit: String,
    pub op_tree: String,
    pub op_sha256: String,
    pub baseline_commit: String,
    pub database: String,
    pub role_prefix: String,
    pub pg_container: String,
    pub pg_host: String,
    pub pg_port: u16,
    pub require_log_driver_none: bool,
    pub expected_preparation_sha256: String,
    pub expected_exit_code: u8,
}

impl ReconcileCtx {
    pub(super) fn from_workspace(
        ws: &TestWorkspace,
        env: &DeployEnv,
        expected_preparation_sha256: String,
    ) -> Self {
        Self {
            ws_root: ws.root.clone(),
            report_root: ws.report_root.clone(),
            config_root: ws.config_root.clone(),
            install_bin_dir: ws.install_bin_dir.clone(),
            active_manifest: ws.active_manifest.clone(),
            lock_path: ws.lock_path.clone(),
            op_dir: ws.op_dir.clone(),
            op_exe: ws.op_exe.clone(),
            op_commit: ws.op_commit.clone(),
            op_tree: ws.op_tree.clone(),
            op_sha256: ws.op_sha256.clone(),
            baseline_commit: ws.op_baseline_commit.clone(),
            database: env.database.clone(),
            role_prefix: env.role_prefix.clone(),
            pg_container: env.pg_container.clone(),
            pg_host: env.pg_host.clone(),
            pg_port: env.pg_port,
            require_log_driver_none: env.require_log_driver_none,
            expected_preparation_sha256,
            expected_exit_code: 0,
        }
    }

    pub(super) fn to_env(&self) -> DeployEnv {
        let mut env = DeployEnv::production();
        env.stop_at = self.ws_root.clone();
        env.expected_uids = vec![0];
        env.operator_exe_uids = vec![0];
        env.operator_source_root = self.op_dir.clone();
        env.operator_baseline_commit = Some(self.baseline_commit.clone());
        env.operator_exe_override = Some(self.op_exe.clone());
        env.report_root = self.report_root.clone();
        env.config_root = self.config_root.clone();
        env.install_bin_dir = self.install_bin_dir.clone();
        env.active_manifest_path = self.active_manifest.clone();
        env.lock_path = self.lock_path.clone();
        env.core_uid_path = self.ws_root.join("srv/duskweave/.core-account-uid");
        env.sudoers_path = self.ws_root.join("sudoers");
        env.expected_sudoers =
            "nobody ALL=(root) NOPASSWD: /usr/local/libexec/duskweave/dw-boundary-launcher \"\"\n"
                .to_owned();
        env.verify_visudo = false;
        env.live_dns_owner_path = self.ws_root.join("etc/duskweave/m1/.live-dns-owner");
        env.control_root = self.ws_root.join("run/duskweave/m1");
        env.launcher_root = self.ws_root.join("run/duskweave/launcher");
        env.netns_dir = self.ws_root.join("run/netns");
        env.proc_root = self.ws_root.join("proc");
        env.passwd_path = self.ws_root.join("passwd");
        env.group_path = self.ws_root.join("group");
        env.core_account_name = "nobody".to_owned();
        env.pg_container = self.pg_container.clone();
        env.pg_host = self.pg_host.clone();
        env.pg_port = self.pg_port;
        env.require_log_driver_none = self.require_log_driver_none;
        env.expected_pg_image = None;
        env.retained_dbs = Vec::new();
        env.allow_synthetic_bundle = true;
        env.require_root_euid = true;
        env.database = self.database.clone();
        env.role_prefix = self.role_prefix.clone();
        env
    }
}

pub(super) enum ExpectedReconcileOutcome<'a> {
    ConsistentUnapplied,
    Error {
        status: DeployStatus,
        reason: &'a str,
    },
}

impl ExpectedReconcileOutcome<'_> {
    fn exit_code(&self) -> u8 {
        match self {
            Self::ConsistentUnapplied => 0,
            Self::Error { status, .. } => match status {
                DeployStatus::Refused => 2,
                DeployStatus::Incomplete => 3,
                DeployStatus::Unknown => 4,
                DeployStatus::Blocked => 5,
            },
        }
    }

    fn status_str(&self) -> &'static str {
        match self {
            Self::ConsistentUnapplied => "CONSISTENT_UNAPPLIED",
            Self::Error { status, .. } => status.as_str(),
        }
    }
}

pub(super) fn maybe_run_reconcile_child(expected_scenario: &str) -> bool {
    let Ok(ctx_path) = std::env::var(RECONCILE_CTX_ENV) else {
        return false;
    };
    rustix::process::umask(rustix::fs::Mode::from_bits_truncate(0o022));
    let raw = fs::read_to_string(&ctx_path).expect("read reconcile ctx");
    let ctx: ReconcileCtx = serde_json::from_str(&raw).expect("parse reconcile ctx");
    test_hooks::set_env(Some(ctx.to_env()));
    test_hooks::set_clocks(None, None);
    test_hooks::set_fail_stage(None);
    let args = [
        "reconcile-deployment",
        "--operator-commit",
        &ctx.op_commit,
        "--operator-tree",
        &ctx.op_tree,
        "--operator-sha256",
        &ctx.op_sha256,
        "--expected-preparation-sha256",
        &ctx.expected_preparation_sha256,
    ];
    let code = super::super::super::run(&args);
    test_hooks::set_env(None);
    assert_eq!(
        code,
        ExitCode::from(ctx.expected_exit_code),
        "fresh reconcile child exit code mismatch"
    );
    emit_completion_witness(expected_scenario);
    true
}

fn extract_reconcile_json(child_out: &str, expected_status: &str) -> serde_json::Value {
    let needle = format!("\"status\":\"{expected_status}\"");
    let line = child_out
        .lines()
        .find_map(|l| {
            let idx = l.find('{')?;
            let slice = &l[idx..];
            slice.contains(&needle).then_some(slice)
        })
        .unwrap_or_else(|| {
            panic!(
                "missing reconcile JSON line for status {expected_status} in stdout:\n{child_out}"
            )
        });
    serde_json::from_str(line).expect("parse reconcile JSON")
}

pub(super) fn run_fresh_reconcile(
    module_path_str: &str,
    fn_name: &str,
    label: &str,
    base_ctx: &ReconcileCtx,
    expected: ExpectedReconcileOutcome<'_>,
) -> serde_json::Value {
    let mut ctx = base_ctx.clone();
    ctx.expected_exit_code = expected.exit_code();
    let ctx_dir = OwnedTempDir::new("rec_ctx");
    let ctx_path = ctx_dir.path().join("reconcile-ctx.json");
    fs::write(&ctx_path, serde_json::to_vec(&ctx).expect("serialize ctx")).expect("write ctx");
    fs::set_permissions(&ctx_path, fs::Permissions::from_mode(0o400)).expect("chmod ctx");
    let ctx_str = ctx_path.to_string_lossy().into_owned();
    let child_out = run_fresh_phase_child_with_witness(
        module_path_str,
        fn_name,
        label,
        &[(RECONCILE_CTX_ENV, &ctx_str)],
    );
    let json = extract_reconcile_json(&child_out, expected.status_str());
    match expected {
        ExpectedReconcileOutcome::ConsistentUnapplied => {
            assert_eq!(json["status"], "CONSISTENT_UNAPPLIED");
            assert_eq!(json["current_qualified"], false);
            assert_eq!(json["native_qualification"], "UNVERIFIED");
            assert_eq!(json["pilot_ready"], false);
            assert_eq!(json["applied_manifest"], false);
            assert_eq!(json["applied_sql_row"], false);
        }
        ExpectedReconcileOutcome::Error { status, reason } => {
            assert_eq!(json["status"], status.as_str());
            assert_eq!(json["reason"], reason);
        }
    }
    json
}
