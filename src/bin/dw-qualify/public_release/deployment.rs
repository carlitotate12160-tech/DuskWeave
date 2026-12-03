//! Autonomous public HTTPS pre-qualification deployment closure (`prepare-deployment`, `reconcile-deployment`).

mod binding;
mod catalog;
mod catalog_probes;
mod catalog_procs;
mod env;
mod files;
mod host;
mod host_pg;
mod image;
mod input;
mod install;
mod install_observe;
mod install_verify;
mod migrations;
mod prepare;
mod probe_worker;
mod process;
mod process_io;
mod provision;
mod provision_custody;
mod reconcile;
mod reconcile_checks;

use super::{ErrorReport, emit_json};
use input::{DRes, DeployEnv, DeployError, DeployStatus};
use prepare::run_prepare;
use reconcile::run_reconcile;
use std::process::ExitCode;

#[cfg(test)]
mod test_hooks {
    use super::{DRes, DeployEnv, DeployError};
    use std::cell::RefCell;

    pub(super) type AfterVerifyPkgHook = Box<dyn FnOnce(&std::path::Path)>;

    #[derive(Default)]
    pub(super) struct Hooks {
        pub env: Option<DeployEnv>,
        pub now_ms: Option<i64>,
        pub pre_commit_now_ms: Option<i64>,
        pub fail_stage: Option<String>,
        pub after_verify_pkg: Option<AfterVerifyPkgHook>,
    }

    thread_local! {
        pub(super) static STATE: RefCell<Hooks> = RefCell::new(Hooks::default());
    }

    pub(super) fn set_env(env: Option<DeployEnv>) {
        STATE.with(|s| s.borrow_mut().env = env);
    }
    pub(super) fn set_clocks(now_ms: Option<i64>, pre_commit_now_ms: Option<i64>) {
        STATE.with(|s| {
            let mut b = s.borrow_mut();
            b.now_ms = now_ms;
            b.pre_commit_now_ms = pre_commit_now_ms;
        });
    }
    pub(super) fn set_fail_stage(stage: Option<String>) {
        STATE.with(|s| s.borrow_mut().fail_stage = stage);
    }
    pub(super) fn set_after_verify_pkg(cb: Option<AfterVerifyPkgHook>) {
        STATE.with(|s| s.borrow_mut().after_verify_pkg = cb);
    }
    pub(super) fn run_after_verify_pkg(pkg_dir: &std::path::Path) {
        let cb = STATE.with(|s| s.borrow_mut().after_verify_pkg.take());
        if let Some(f) = cb {
            f(pkg_dir);
        }
    }
    pub(super) fn active_env() -> DeployEnv {
        STATE
            .with(|s| s.borrow().env.clone())
            .unwrap_or_else(DeployEnv::production)
    }
    pub(super) fn now_ms() -> Option<DRes<i64>> {
        STATE.with(|s| s.borrow().now_ms).map(Ok)
    }
    pub(super) fn pre_commit_now_ms() -> Option<i64> {
        STATE.with(|s| s.borrow().pre_commit_now_ms)
    }
    pub(super) fn check_fail(stage: &str) -> DRes<()> {
        let hit = STATE.with(|s| s.borrow().fail_stage.as_deref() == Some(stage));
        if hit {
            Err(DeployError::incomplete(format!("injected_fault:{stage}")))
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
fn after_verify_pkg(pkg_dir: &std::path::Path) {
    test_hooks::run_after_verify_pkg(pkg_dir);
}
#[cfg(not(test))]
fn after_verify_pkg(_pkg_dir: &std::path::Path) {}

#[cfg(test)]
fn active_env() -> DeployEnv {
    test_hooks::active_env()
}
#[cfg(not(test))]
fn active_env() -> DeployEnv {
    DeployEnv::production()
}

#[cfg(test)]
fn test_now_ms() -> Option<DRes<i64>> {
    test_hooks::now_ms()
}
#[cfg(not(test))]
fn test_now_ms() -> Option<DRes<i64>> {
    None
}

#[cfg(test)]
fn test_pre_commit_now_ms() -> Option<i64> {
    test_hooks::pre_commit_now_ms()
}
#[cfg(not(test))]
fn test_pre_commit_now_ms() -> Option<i64> {
    None
}

#[cfg(test)]
fn check_test_fail(stage: &str) -> DRes<()> {
    test_hooks::check_fail(stage)
}
#[cfg(not(test))]
fn check_test_fail(_stage: &str) -> DRes<()> {
    Ok(())
}

fn emit_deploy_error(err: &DeployError) -> ExitCode {
    emit_json(&ErrorReport {
        status: err.status.as_str(),
        reason: &err.reason,
    });
    match err.status {
        DeployStatus::Refused => ExitCode::from(2),
        DeployStatus::Incomplete => ExitCode::from(3),
        DeployStatus::Unknown => ExitCode::from(4),
        DeployStatus::Blocked => ExitCode::from(5),
    }
}

pub(super) fn run_prepare_cli(args: &[&str]) -> ExitCode {
    let env = active_env();
    match run_prepare(args, &env) {
        Ok(summary) => {
            emit_json(&summary);
            ExitCode::SUCCESS
        }
        Err(err) => emit_deploy_error(&err),
    }
}

pub(super) fn run_reconcile_cli(args: &[&str]) -> ExitCode {
    let env = active_env();
    match run_reconcile(args, &env) {
        Ok(summary) => {
            emit_json(&summary);
            ExitCode::SUCCESS
        }
        Err(err) => emit_deploy_error(&err),
    }
}

pub(super) fn run_internal_probe_cli(args: &[&str]) -> ExitCode {
    probe_worker::run_internal_probe_cli(args)
}

#[cfg(test)]
#[path = "../../../../tests/dw_qualify/deployment.rs"]
mod tests;
