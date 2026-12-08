//! Root-operated ARM64 dev-host deployment orchestration (`dw-qualify dev-deploy`).

mod candidate;
mod database;
mod evidence;
mod input;
mod native;
mod publication;

use super::super::emit_json;
use super::super::sanitize_process_env;
use super::catalog::verify_compatible_catalog_preamble;
use super::emit_deploy_error;
use super::files::{PhaseJournal, acquire_prepare_lock};
use super::host::observe_host_sinks;
use super::host_pg::{check_quiescence, qualify_pg_service};
use super::input::{DRes, DeployEnv, DeployError, DeployStatus, check_root_euid, system_now_ms};
use super::install_observe::observe_previous_binaries;
use super::process::{OperationBudget, docker_available_check};
use super::provision_custody::verify_config_custody_readonly;
use candidate::verify_dev_candidate;
use database::probe_compatible_db;
pub(super) use evidence::{DevDeployReceipt, DevInspectReport};
use evidence::{create_operation_dir, inspect_operation, record_journal, write_op_json};
use input::{DEV_REPORT_ROOT, DevCliCommand, parse_dev_cli_args, read_protected_dev_request};
use native::verify_native_boundary;
use publication::{
    StageInstallArgs, finish_dev_publication, install_stage_disable_old,
    observe_existing_active_manifest,
};
use std::path::Path;
use std::process::ExitCode;

pub(super) fn production_dev_env() -> DeployEnv {
    let mut env = DeployEnv::production();
    env.report_root = DEV_REPORT_ROOT.into();
    env.operator_baseline_commit = None;
    env
}

#[cfg(test)]
pub(super) fn run_dev_deploy_with_now(
    args: &[&str],
    base_env: &DeployEnv,
    now_ms: i64,
) -> DRes<DevDeployReceipt> {
    let DevCliCommand::Deploy { input_path } = parse_dev_cli_args(args)? else {
        return Err(DeployError::refused("dev_deploy_wrong_mode"));
    };
    run_dev_deploy_file(&input_path, base_env, now_ms, OperationBudget::new())
}

#[cfg(test)]
pub(super) fn run_dev_deploy_with_budget(
    args: &[&str],
    env: &DeployEnv,
    now_ms: i64,
    budget: OperationBudget,
) -> DRes<DevDeployReceipt> {
    let DevCliCommand::Deploy { input_path } = parse_dev_cli_args(args)? else {
        return Err(DeployError::refused("dev_deploy_wrong_mode"));
    };
    run_dev_deploy_file(&input_path, env, now_ms, budget)
}

fn run_dev_deploy_file(
    input_path: &Path,
    base_env: &DeployEnv,
    now_ms: i64,
    budget: OperationBudget,
) -> DRes<DevDeployReceipt> {
    check_root_euid(base_env)?;
    let _lock = acquire_prepare_lock(base_env)?;
    let (req, _) = read_protected_dev_request(base_env, input_path, now_ms)?;
    let mut env = base_env.clone();
    env.operator_source_root = Path::new(&req.source_root).to_path_buf();
    env.operator_baseline_commit = None;
    execute_dev_deploy(&env, &req, now_ms, budget)
}

struct PreparedDevDeploy {
    members: [super::super::descriptor::MemberEntry; 4],
    host: super::host::HostSinks,
    custody: super::provision_custody::OwnerCustodyDoc,
    old_bins: Vec<super::install_observe::PreviousBinaryRecord>,
    old_manifest: super::install_observe::ActiveManifestObs,
    art_dir: rustix::fd::OwnedFd,
}

fn verify_host_and_compatible_pg(
    env: &DeployEnv,
    req: &input::DevDeployRequest,
    now_ms: i64,
    budget: OperationBudget,
) -> DRes<(
    super::host::HostSinks,
    super::provision_custody::OwnerCustodyDoc,
)> {
    docker_available_check(budget)?;
    let host = observe_host_sinks(env, budget)?;
    let (custody, _) =
        verify_config_custody_readonly(env, &host.core, None, DeployStatus::Refused)?;
    qualify_pg_service(env, budget)?;
    verify_compatible_catalog_preamble(env, &custody, DeployStatus::Refused, budget)?;
    let _roles = probe_compatible_db(env, &req.operation_id, &custody, now_ms, budget)?;
    Ok((host, custody))
}

fn prepare_dev_deploy(
    env: &DeployEnv,
    req: &input::DevDeployRequest,
    now_ms: i64,
    budget: OperationBudget,
) -> DRes<PreparedDevDeploy> {
    let members = req.binaries.to_member_entries();
    let (host, custody) = verify_host_and_compatible_pg(env, req, now_ms, budget)?;
    let old_bins = observe_previous_binaries(env)?;
    let old_manifest = observe_existing_active_manifest(env, now_ms)?;
    check_quiescence(env, false, budget)?;
    let art_dir = verify_dev_candidate(env, req, &members, budget)?;
    Ok(PreparedDevDeploy {
        members,
        host,
        custody,
        old_bins,
        old_manifest,
        art_dir,
    })
}

fn init_operation_journal(
    env: &DeployEnv,
    req: &input::DevDeployRequest,
) -> DRes<(rustix::fd::OwnedFd, rustix::fd::OwnedFd, PhaseJournal)> {
    let (report_fd, op_fd) = create_operation_dir(env, &req.operation_id)?;
    write_op_json(&op_fd, "operation-request.json", req, &env.expected_uids)?;
    let journal = PhaseJournal {
        qualification_ref: req.operation_id.clone(),
        phase: "operation_initialized".to_owned(),
        status: "INCOMPLETE".to_owned(),
        replaced_leaves: Vec::new(),
        database_custody_written: false,
        reason: None,
    };
    record_journal(&op_fd, &journal, &env.expected_uids)?;
    Ok((report_fd, op_fd, journal))
}

fn execute_dev_deploy(
    env: &DeployEnv,
    req: &input::DevDeployRequest,
    now_ms: i64,
    budget: OperationBudget,
) -> DRes<DevDeployReceipt> {
    let prep = prepare_dev_deploy(env, req, now_ms, budget)?;
    let (report_fd, op_fd, mut journal) = init_operation_journal(env, req)?;
    let install_out = install_stage_disable_old(
        env,
        &StageInstallArgs {
            op_dir: &op_fd,
            art_dir: &prep.art_dir,
            qref_placeholder: &req.operation_id,
            members: &prep.members,
            old_bins: &prep.old_bins,
            old_manifest: &prep.old_manifest,
        },
        budget,
    )?;
    journal.phase = "binaries_installed".to_owned();
    journal.replaced_leaves = install_out.replaced_leaves;
    record_journal(&op_fd, &journal, &env.expected_uids)?;
    let witness_sha = verify_native_boundary(
        env,
        &op_fd,
        req,
        &install_out.installed_hashes,
        prep.host.boot_id,
        budget,
    )?;
    finish_dev_publication(
        env,
        &report_fd,
        &op_fd,
        req,
        &prep,
        &mut journal,
        install_out.installed_hashes,
        witness_sha,
        budget,
    )
}

pub(super) fn run_dev_inspect_with_now(
    op_id: &str,
    env: &DeployEnv,
    now_ms: i64,
) -> DRes<DevInspectReport> {
    let budget = OperationBudget::new();
    inspect_operation(env, op_id, now_ms, budget)
}

#[cfg(test)]
pub(super) fn run_dev_deploy(
    args: &[&str],
    env: &DeployEnv,
    now_ms: i64,
) -> DRes<DevDeployReceipt> {
    run_dev_deploy_with_now(args, env, now_ms)
}

fn emit_res<T: serde::Serialize>(res: DRes<T>) -> ExitCode {
    match res {
        Ok(val) => {
            emit_json(&val);
            ExitCode::SUCCESS
        }
        Err(err) => emit_deploy_error(&err),
    }
}

fn validate_cli_process_env() -> DRes<()> {
    sanitize_process_env().map_err(|e| DeployError::refused(e.reason))?;
    if let Some(k) = ["LD_PRELOAD", "LD_LIBRARY_PATH"]
        .into_iter()
        .find(|k| std::env::var_os(k).is_some())
    {
        return Err(DeployError::refused(format!("forbidden_env_variable:{k}")));
    }
    Ok(())
}

fn dispatch_cli_cmd(cmd: DevCliCommand, env: &DeployEnv, now_ms: i64) -> ExitCode {
    match cmd {
        DevCliCommand::Deploy { input_path } => emit_res(run_dev_deploy_file(
            &input_path,
            env,
            now_ms,
            OperationBudget::new(),
        )),
        DevCliCommand::Inspect { operation_id } => {
            emit_res(run_dev_inspect_with_now(&operation_id, env, now_ms))
        }
        DevCliCommand::InternalPg => database::run_internal_dev_pg_cli(),
    }
}

pub(super) fn run_cli(args: &[&str]) -> ExitCode {
    if args == ["__internal-dev-pg"] {
        return database::run_internal_dev_pg_cli();
    }
    if let Err(err) = validate_cli_process_env() {
        return emit_deploy_error(&err);
    }
    let env = production_dev_env();
    let now_ms = match system_now_ms() {
        Ok(ms) => ms,
        Err(e) => return emit_deploy_error(&e),
    };
    match parse_dev_cli_args(args) {
        Ok(cmd) => dispatch_cli_cmd(cmd, &env, now_ms),
        Err(err) => emit_deploy_error(&err),
    }
}

#[cfg(test)]
type NativeHook = dyn Fn(&input::NativeVerifierRequest) -> DRes<()>;
#[cfg(test)]
type SentinelHook = dyn Fn(&super::binding::QualificationManifest, &[u8]) -> DRes<String>;
#[cfg(test)]
type PgHook = dyn Fn(&input::DevPgRequest) -> DRes<input::DevPgResponse>;

#[cfg(test)]
thread_local! {
    static TEST_NATIVE_HOOK: std::cell::RefCell<Option<Box<NativeHook>>> = const { std::cell::RefCell::new(None) };
    static TEST_SENTINEL_HOOK: std::cell::RefCell<Option<Box<SentinelHook>>> = const { std::cell::RefCell::new(None) };
    static TEST_PG_HOOK: std::cell::RefCell<Option<Box<PgHook>>> = const { std::cell::RefCell::new(None) };
    static TEST_COMMIT_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(super) fn set_test_hooks(
    native: Option<Box<NativeHook>>,
    sentinel: Option<Box<SentinelHook>>,
    pg: Option<Box<PgHook>>,
) {
    TEST_NATIVE_HOOK.with(|h| *h.borrow_mut() = native);
    TEST_SENTINEL_HOOK.with(|h| *h.borrow_mut() = sentinel);
    TEST_PG_HOOK.with(|h| *h.borrow_mut() = pg);
}

#[cfg(test)]
pub(super) fn test_run_native_verifier(req: &input::NativeVerifierRequest) -> Option<DRes<()>> {
    TEST_NATIVE_HOOK.with(|h| h.borrow().as_ref().map(|f| f(req)))
}

#[cfg(test)]
pub(super) fn test_run_core_sentinel(
    m: &super::binding::QualificationManifest,
    req_bytes: &[u8],
) -> Option<DRes<String>> {
    TEST_SENTINEL_HOOK.with(|h| h.borrow().as_ref().map(|f| f(m, req_bytes)))
}

#[cfg(test)]
pub(super) fn test_invoke_dev_pg(req: &input::DevPgRequest) -> Option<DRes<input::DevPgResponse>> {
    TEST_PG_HOOK.with(|h| h.borrow().as_ref().map(|f| f(req)))
}

/// Runs once while the qualification transaction holds its locks, before commit.
#[cfg(test)]
pub(super) fn set_test_commit_hook(cb: Option<Box<dyn FnOnce()>>) {
    TEST_COMMIT_HOOK.with(|h| *h.borrow_mut() = cb);
}

#[cfg(test)]
fn run_test_commit_hook() {
    if let Some(cb) = TEST_COMMIT_HOOK.with(|h| h.borrow_mut().take()) {
        cb();
    }
}

#[cfg(test)]
pub(super) fn execute_dev_pg_for_test(req: input::DevPgRequest) -> input::DevPgResponse {
    database::execute_dev_pg_request(req)
}

#[cfg(test)]
pub(super) fn clear_test_hooks() {
    set_test_hooks(None, None, None);
}

#[cfg(test)]
pub(super) fn validate_witness_for_test(
    raw: &[u8],
    expected: &input::NativeVerifierRequest,
) -> DRes<String> {
    evidence::validate_witness_bytes(raw, expected)
}

#[cfg(test)]
pub(super) fn classify_sentinel_output_for_test(
    out: &super::process_io::SubprocessOut,
) -> DRes<String> {
    native::classify_sentinel_output(out)
}

#[cfg(test)]
pub(super) fn observe_existing_manifest_for_test(
    env: &DeployEnv,
    now_ms: i64,
) -> DRes<super::install_observe::ActiveManifestObs> {
    publication::observe_existing_active_manifest(env, now_ms)
}

/// Runs the production native-boundary step into a fresh operation directory.
#[cfg(test)]
pub(super) fn verify_native_boundary_for_test(
    env: &DeployEnv,
    req: &input::DevDeployRequest,
    installed: &std::collections::BTreeMap<String, String>,
) -> DRes<String> {
    let (_, op_fd) = create_operation_dir(env, &req.operation_id)?;
    let budget = OperationBudget::new();
    verify_native_boundary(env, &op_fd, req, installed, uuid::Uuid::nil(), budget)
}

#[cfg(test)]
pub(super) fn quarantine_failure_for_test(
    env: &DeployEnv,
    op_dir: &rustix::fd::OwnedFd,
    op_id: &str,
    primary: DeployError,
    possible_committed_sql: bool,
    tag: &str,
) -> DeployError {
    publication::quarantine_failure(env, op_dir, op_id, primary, possible_committed_sql, tag)
}

#[cfg(test)]
pub(super) use candidate::{
    extract_dev_pg_frame, find_exact_selector, read_dev_pg_req_from_fd,
    verify_artifact_dir_custody, verify_libtest_summary, verify_native_test_exe_custody,
    verify_self_exe_custody,
};
#[cfg(test)]
pub(super) use evidence::{NativeCompletionWitness, NativeScenarioOutcome, retain_native_failure};
#[cfg(test)]
pub(super) use input::{
    DevDeployRequest, DevPgOp, DevPgRequest, DevPgResponse, NativeVerifierRequest,
};
#[cfg(test)]
pub(super) use native::{
    discover_verifier_selector, exercise_probe_dir_for_test, run_native_verifier_subprocess,
};
#[cfg(test)]
pub(super) use publication::create_manifest_for_test;
