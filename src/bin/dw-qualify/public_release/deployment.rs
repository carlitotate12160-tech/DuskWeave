//! Autonomous public HTTPS pre-qualification deployment closure (`prepare-deployment`, `reconcile-deployment`).

mod binding;
mod candidate_bridge;
mod catalog;
mod catalog_probes;
mod catalog_procs;
mod dev_deploy;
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
    use super::provision::acquisition::{CreatedRolesBatch, DbAcquisition};
    use super::{DRes, DeployEnv, DeployError};
    use std::cell::RefCell;
    use std::collections::BTreeSet;

    pub(super) type AfterVerifyPkgHook = Box<dyn FnOnce(&std::path::Path)>;
    pub(super) type ContainerCreatedHook = Box<dyn FnMut(&str, &str, &str)>;
    pub(super) type TerminalHook = Box<dyn FnOnce(super::process::OperationBudget)>;
    type LostAckHook = (u64, Option<Box<dyn FnOnce()>>);

    #[derive(Clone)]
    pub(super) enum AcquisitionEvent {
        Roles(CreatedRolesBatch),
        Database(DbAcquisition),
    }

    pub(super) type AcqObserverFn = Box<dyn FnMut(AcquisitionEvent)>;

    pub(super) struct ScopedAcqObserver {
        pub id: u64,
        pub database: String,
        pub role_prefix: String,
        pub cb: AcqObserverFn,
    }

    #[derive(Default)]
    pub(super) struct Hooks {
        pub env: Option<DeployEnv>,
        pub now_ms: Option<i64>,
        pub pre_commit_now_ms: Option<i64>,
        pub fail_stage: Option<String>,
        pub unknown_fail_stages: BTreeSet<String>,
        pub after_verify_pkg: Option<AfterVerifyPkgHook>,
        pub container_created: Option<ContainerCreatedHook>,
        pub terminal: Option<TerminalHook>,
        role_ack: Option<LostAckHook>,
        db_ack: Option<LostAckHook>,
        pub next_observer_id: u64,
        pub acq_observers: Vec<ScopedAcqObserver>,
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
    pub(super) fn set_unknown_fail_stage(stage: Option<String>) {
        STATE.with(|s| {
            let mut b = s.borrow_mut();
            match stage {
                Some(name) => {
                    b.unknown_fail_stages.insert(name);
                }
                None => b.unknown_fail_stages.clear(),
            }
        });
    }
    pub(super) fn set_after_verify_pkg(cb: Option<AfterVerifyPkgHook>) {
        STATE.with(|s| s.borrow_mut().after_verify_pkg = cb);
    }
    pub(super) fn set_container_created_hook(cb: Option<ContainerCreatedHook>) {
        STATE.with(|s| s.borrow_mut().container_created = cb);
    }
    pub(super) fn set_terminal_hook(cb: Option<TerminalHook>) {
        STATE.with(|s| s.borrow_mut().terminal = cb);
    }
    pub(super) fn take_terminal_hook() -> Option<TerminalHook> {
        STATE.with(|s| s.borrow_mut().terminal.take())
    }
    pub(super) fn register_lost_ack_hook(stage: &str, cb: Box<dyn FnOnce()>) -> u64 {
        STATE.with(|s| {
            let mut b = s.borrow_mut();
            assert!(!b.unknown_fail_stages.contains(stage));
            b.next_observer_id = b.next_observer_id.wrapping_add(1).max(1);
            let id = b.next_observer_id;
            let slot = match stage {
                "after_role_tx_before_ack" => &mut b.role_ack,
                "after_db_create_before_observe" => &mut b.db_ack,
                _ => panic!("unsupported lost-ACK boundary"),
            };
            assert!(slot.is_none(), "lost-ACK hook already registered");
            *slot = Some((id, Some(cb)));
            b.unknown_fail_stages.insert(stage.to_owned());
            id
        })
    }
    pub(super) fn unregister_lost_ack_hook(id: u64) {
        STATE.with(|s| {
            let mut b = s.borrow_mut();
            let Hooks {
                role_ack,
                db_ack,
                unknown_fail_stages,
                ..
            } = &mut *b;
            for (slot, stage) in [
                (role_ack, "after_role_tx_before_ack"),
                (db_ack, "after_db_create_before_observe"),
            ] {
                if slot.as_ref().is_some_and(|(current, _)| *current == id) {
                    *slot = None;
                    unknown_fail_stages.remove(stage);
                }
            }
        });
    }
    fn run_lost_ack_hook(stage: &str) {
        let cb = STATE.with(|s| {
            let mut b = s.borrow_mut();
            let slot = match stage {
                "after_role_tx_before_ack" => &mut b.role_ack,
                "after_db_create_before_observe" => &mut b.db_ack,
                _ => return None,
            };
            slot.as_mut().and_then(|(_, cb)| cb.take())
        });
        if let Some(f) = cb {
            f();
        }
    }
    pub(super) fn notify_container_created(op_ref: &str, cname: &str, cid: &str) {
        let cb = STATE.with(|s| s.borrow_mut().container_created.take());
        if let Some(mut f) = cb {
            f(op_ref, cname, cid);
            STATE.with(|s| {
                let mut b = s.borrow_mut();
                if b.container_created.is_none() {
                    b.container_created = Some(f);
                }
            });
        }
    }
    pub(super) fn register_acq_observer(
        database: String,
        role_prefix: String,
        cb: AcqObserverFn,
    ) -> u64 {
        STATE.with(|s| {
            let mut b = s.borrow_mut();
            b.next_observer_id = b.next_observer_id.wrapping_add(1).max(1);
            let id = b.next_observer_id;
            b.acq_observers.push(ScopedAcqObserver {
                id,
                database,
                role_prefix,
                cb,
            });
            id
        })
    }
    pub(super) fn unregister_acq_observer(id: u64) {
        STATE.with(|s| s.borrow_mut().acq_observers.retain(|o| o.id != id));
    }
    pub(super) fn notify_acq_observers(database: &str, role_prefix: &str, event: AcquisitionEvent) {
        STATE.with(|s| {
            let mut b = s.borrow_mut();
            for obs in &mut b.acq_observers {
                if obs.database == database && obs.role_prefix == role_prefix {
                    (obs.cb)(event.clone());
                }
            }
        });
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
    pub(super) fn check_unknown_fail(stage: &str) -> DRes<()> {
        let hit = STATE.with(|s| s.borrow().unknown_fail_stages.contains(stage));
        if hit {
            run_lost_ack_hook(stage);
            Err(DeployError::unknown(format!("injected_fault:{stage}")))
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

#[cfg(test)]
fn check_test_unknown(stage: &str) -> DRes<()> {
    test_hooks::check_unknown_fail(stage)
}
#[cfg(not(test))]
fn check_test_unknown(_stage: &str) -> DRes<()> {
    Ok(())
}

#[cfg(test)]
fn observe_roles_acquired(env: &DeployEnv, batch: &provision::acquisition::CreatedRolesBatch) {
    test_hooks::notify_acq_observers(
        &env.database,
        &env.role_prefix,
        test_hooks::AcquisitionEvent::Roles(batch.clone()),
    );
}
#[cfg(not(test))]
fn observe_roles_acquired(_env: &DeployEnv, _batch: &provision::acquisition::CreatedRolesBatch) {}

#[cfg(test)]
fn observe_db_acquired(env: &DeployEnv, db: &provision::acquisition::DbAcquisition) {
    test_hooks::notify_acq_observers(
        &env.database,
        &env.role_prefix,
        test_hooks::AcquisitionEvent::Database(db.clone()),
    );
}
#[cfg(not(test))]
fn observe_db_acquired(_env: &DeployEnv, _db: &provision::acquisition::DbAcquisition) {}

#[cfg(test)]
fn observe_container_created(op_ref: &str, cname: &str, cid: &str) {
    test_hooks::notify_container_created(op_ref, cname, cid);
}
#[cfg(not(test))]
fn observe_container_created(_op_ref: &str, _cname: &str, _cid: &str) {}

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

fn run_prepare_cli(args: &[&str]) -> ExitCode {
    let env = active_env();
    match run_prepare(args, &env) {
        Ok(summary) => {
            emit_json(&summary);
            ExitCode::SUCCESS
        }
        Err(err) => emit_deploy_error(&err),
    }
}

fn run_reconcile_cli(args: &[&str]) -> ExitCode {
    let env = active_env();
    match run_reconcile(args, &env) {
        Ok(summary) => {
            emit_json(&summary);
            ExitCode::SUCCESS
        }
        Err(err) => emit_deploy_error(&err),
    }
}

fn run_internal_probe_cli(args: &[&str]) -> ExitCode {
    probe_worker::run_internal_probe_cli(args)
}

pub(super) fn try_run_cli(cmd: &str, rest: &[&str]) -> Option<ExitCode> {
    match cmd {
        "prepare-deployment" => Some(run_prepare_cli(rest)),
        "reconcile-deployment" => Some(run_reconcile_cli(rest)),
        "candidate-bridge" => Some(candidate_bridge::run_cli(rest)),
        "__internal-pg-probe" => Some(run_internal_probe_cli(rest)),
        _ => None,
    }
}

pub(super) fn run_dev_deploy_cli(args: &[&str]) -> ExitCode {
    dev_deploy::run_cli(args)
}

#[cfg(test)]
#[path = "../../../../tests/dw_qualify/deployment.rs"]
mod tests;
