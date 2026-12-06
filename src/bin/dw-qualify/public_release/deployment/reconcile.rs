//! Fresh-process read-only reconciliation of complete immutable unapplied public HTTPS preparation state.

use super::super::custody::open_dir_nofollow;
use super::super::descriptor::{
    ExpectedVerifyPins, PURPOSE, PublicReleaseDescriptor, RUN_PROFILE, SCHEMA_REVISION,
};
use super::super::sanitize_process_env;
use super::super::source::{OperatorPins, verify_operator_source};
use super::binding::PreparationReceipt;
use super::catalog::verify_catalog_and_logins;
use super::files::{PhaseJournal, open_existing_reconcile_lock, read_strict_json_in};
use super::host::{HostSinks, observe_host_sinks};
use super::host_pg::{check_quiescence, qualify_pg_service};
use super::image::inspect_image_metadata;
use super::input::{
    DRes, DeployEnv, DeployError, DeployStatus, MAX_INTENT_BYTES, PreparationIntent,
    ReconcileInput, check_root_euid, env_path, validate_window_bounds,
};
use super::install::verify_installed_binaries;
use super::prepare::load_verified_package_fd;
use super::process::{OperationBudget, docker_available_check};
use super::provision_custody::{OwnerCustodyDoc, verify_config_custody_readonly};
use super::reconcile_checks::{verify_backup_preserved, verify_candidate_files};
use duskweave::m1_inference_profile::resolver_binding;
use rustix::fd::OwnedFd;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, Serialize)]
pub(super) struct ReconcileSummary {
    pub status: String,
    pub qualification_ref: String,
    pub preparation_sha256: String,
    pub candidate_manifest_sha256: String,
    pub candidate_sql_row_sha256: String,
    pub backup_manifest_sha256: String,
    pub image_digest: String,
    pub database: String,
    pub role_prefix: String,
    pub admin_role: String,
    pub current_qualified: bool,
    pub native_qualification: String,
    pub pilot_ready: bool,
    pub applied_manifest: bool,
    pub applied_sql_row: bool,
}

fn verify_terminal_phase_journal(
    journal: &PhaseJournal,
    intent: &PreparationIntent,
    receipt: &PreparationReceipt,
) -> DRes<()> {
    let ok = journal.qualification_ref == intent.qualification_ref
        && journal.phase == "prepared_unapplied"
        && journal.status == "PREPARED_UNAPPLIED"
        && journal.replaced_leaves == receipt.replaced_leaves
        && journal.database_custody_written
        && journal.reason.is_none();
    if !ok {
        return Err(DeployError::refused("reconcile_terminal_journal_invalid"));
    }
    Ok(())
}

fn verify_intent_vs_env_and_cli(
    intent: &PreparationIntent,
    receipt: &PreparationReceipt,
    intent_sha: &str,
    input: &ReconcileInput,
    env: &DeployEnv,
) -> DRes<()> {
    let profile_ok = (
        intent.purpose.as_str(),
        intent.run_profile.as_str(),
        intent.schema_revision.as_str(),
    ) == (PURPOSE, RUN_PROFILE, SCHEMA_REVISION)
        && resolver_binding(RUN_PROFILE, &intent.resolver_ipv4);
    if !profile_ok {
        return Err(DeployError::refused("intent_profile_or_resolver_invalid"));
    }
    let op_match = (
        &intent.operator_commit,
        &intent.operator_tree,
        &intent.operator_sha256,
    ) == (
        &input.operator_commit,
        &input.operator_tree,
        &input.operator_sha256,
    );
    let layout_match = [
        intent.database == env.database,
        intent.role_prefix == env.role_prefix,
        intent.pg_container == env.pg_container,
        intent.config_root == env_path(&env.config_root),
        intent.install_bin_dir == env_path(&env.install_bin_dir),
        intent.active_manifest_path == env_path(&env.active_manifest_path),
        intent.backup_dir == env_path(&env.report_root.join("install-backup")),
    ]
    .into_iter()
    .all(|b| b);
    let rcpt_match = [
        receipt.status == "PREPARED_UNAPPLIED",
        !receipt.current_qualified,
        receipt.native_qualification == "UNVERIFIED",
        !receipt.pilot_ready,
        !receipt.applied_manifest,
        !receipt.applied_sql_row,
        receipt.intent_sha256 == intent_sha,
        receipt.qualification_ref == intent.qualification_ref,
        receipt.image_digest == intent.image_digest,
        receipt.database == intent.database,
        receipt.role_prefix == intent.role_prefix,
    ]
    .into_iter()
    .all(|b| b);
    if !(op_match && layout_match && rcpt_match) {
        return Err(DeployError::refused("reconcile_intent_or_receipt_mismatch"));
    }
    Ok(())
}

fn verify_reconcile_source(args: &[&str], env: &DeployEnv) -> DRes<ReconcileInput> {
    sanitize_process_env()?;
    let input = ReconcileInput::parse(args)?;
    check_root_euid(env)?;
    let pins = OperatorPins {
        operator_commit: &input.operator_commit,
        operator_tree: &input.operator_tree,
        operator_sha256: &input.operator_sha256,
    };
    verify_operator_source(
        &env.operator_source_root,
        &pins,
        &env.expected_uids,
        &env.operator_exe_uids,
        &env.stop_at,
        env.operator_baseline_commit.as_deref(),
        env.operator_exe_override.as_deref(),
    )?;
    Ok(input)
}

fn verify_reconcile_services(
    env: &DeployEnv,
    intent: &PreparationIntent,
    budget: OperationBudget,
) -> DRes<()> {
    docker_available_check(budget)?;
    inspect_image_metadata(&intent.image_digest, budget)?;
    qualify_pg_service(env, budget)
}

fn load_reconcile_docs(
    report_dir: &OwnedFd,
    input: &ReconcileInput,
    env: &DeployEnv,
) -> DRes<(PreparationIntent, PreparationReceipt, String)> {
    let (intent, _, intent_sha): (PreparationIntent, _, _) = read_strict_json_in(
        report_dir,
        "preparation-intent.json",
        &env.expected_uids,
        &[0o400],
        MAX_INTENT_BYTES,
        DeployStatus::Refused,
    )?;
    if intent_sha != input.expected_preparation_sha256 {
        return Err(DeployError::refused("preparation_sha256_mismatch"));
    }
    let (receipt, _, _): (PreparationReceipt, _, _) = read_strict_json_in(
        report_dir,
        "preparation-receipt.json",
        &env.expected_uids,
        &[0o400],
        MAX_INTENT_BYTES,
        DeployStatus::Refused,
    )?;
    verify_intent_vs_env_and_cli(&intent, &receipt, &intent_sha, input, env)?;
    let (journal, _, _): (PhaseJournal, _, _) = read_strict_json_in(
        report_dir,
        "phase-journal.json",
        &env.expected_uids,
        &[0o400],
        MAX_INTENT_BYTES,
        DeployStatus::Refused,
    )?;
    verify_terminal_phase_journal(&journal, &intent, &receipt)?;
    Ok((intent, receipt, intent_sha))
}

fn load_reconcile_package(
    intent: &PreparationIntent,
    env: &DeployEnv,
) -> DRes<PublicReleaseDescriptor> {
    let v_pins = ExpectedVerifyPins {
        expected_descriptor_sha256: &intent.descriptor_sha256,
        expected_commit: &intent.build_source_commit,
        expected_tree: &intent.build_source_tree,
        expected_driver_commit: &intent.driver_commit,
        expected_driver_tree: &intent.driver_tree,
        expected_image_digest: &intent.image_digest,
    };
    let (_pkg_dir, desc) = load_verified_package_fd(Path::new(&intent.package_dir), &v_pins, env)?;
    Ok(desc)
}

fn verify_protected_custody_before_db(
    env: &DeployEnv,
    host: &HostSinks,
    intent: &PreparationIntent,
    receipt: &PreparationReceipt,
) -> DRes<OwnerCustodyDoc> {
    let (custody, env_sha) =
        verify_config_custody_readonly(env, &host.core, None, DeployStatus::Refused)?;
    if custody.qualification_ref != intent.qualification_ref {
        return Err(DeployError::refused(
            "reconcile_custody_qualification_ref_mismatch",
        ));
    }
    if env_sha != receipt.environment_sha256 {
        return Err(DeployError::refused(
            "reconcile_environment_sha256_mismatch",
        ));
    }
    if (&custody.database, &custody.role_prefix, &custody.admin_role)
        != (&intent.database, &intent.role_prefix, &receipt.admin_role)
    {
        return Err(DeployError::refused("reconcile_custody_metadata_mismatch"));
    }
    Ok(custody)
}

fn verify_reconciled_database(
    env: &DeployEnv,
    intent: &PreparationIntent,
    receipt: &PreparationReceipt,
    custody: &OwnerCustodyDoc,
    budget: OperationBudget,
) -> DRes<()> {
    verify_reconcile_services(env, intent, budget)?;
    check_quiescence(env, true, budget)?;
    let probed = verify_catalog_and_logins(env, custody, DeployStatus::Refused, budget)?;
    if probed != receipt.probed_roles {
        return Err(DeployError::refused("reconcile_probed_roles_mismatch"));
    }
    Ok(())
}

fn verify_reconcile_host_and_db(
    env: &DeployEnv,
    report_dir: &OwnedFd,
    desc: &PublicReleaseDescriptor,
    intent: &PreparationIntent,
    receipt: &PreparationReceipt,
    budget: OperationBudget,
) -> DRes<(HostSinks, BTreeMap<String, String>)> {
    let host = observe_host_sinks(env, budget)?;
    let installed_hashes = verify_installed_binaries(env, desc, DeployStatus::Refused)?;
    if installed_hashes != receipt.installed_hashes {
        return Err(DeployError::refused("reconcile_installed_hashes_mismatch"));
    }
    verify_backup_preserved(report_dir, receipt, env)?;
    let custody = verify_protected_custody_before_db(env, &host, intent, receipt)?;
    verify_reconciled_database(env, intent, receipt, &custody, budget)?;
    Ok((host, installed_hashes))
}

fn verify_candidates_and_summary(
    report_dir: &OwnedFd,
    candidate: (PreparationIntent, PreparationReceipt, String),
    installed_hashes: &BTreeMap<String, String>,
    host: &HostSinks,
    env: &DeployEnv,
    budget: OperationBudget,
) -> DRes<ReconcileSummary> {
    let (intent, receipt, intent_sha) = candidate;
    verify_candidate_files(report_dir, &intent, &receipt, installed_hashes, host, env)?;
    let now_ms = env.now_ms()?;
    validate_window_bounds(intent.valid_from_ms, intent.valid_until_ms, now_ms)?;
    budget.check_remaining()?;
    Ok(ReconcileSummary {
        status: "CONSISTENT_UNAPPLIED".to_owned(),
        qualification_ref: intent.qualification_ref,
        preparation_sha256: intent_sha,
        candidate_manifest_sha256: receipt.candidate_manifest_sha256,
        candidate_sql_row_sha256: receipt.candidate_sql_row_sha256,
        backup_manifest_sha256: receipt.backup_manifest_sha256,
        image_digest: intent.image_digest,
        database: intent.database,
        role_prefix: intent.role_prefix,
        admin_role: receipt.admin_role,
        current_qualified: false,
        native_qualification: "UNVERIFIED".to_owned(),
        pilot_ready: false,
        applied_manifest: false,
        applied_sql_row: false,
    })
}

fn run_reconcile_locked(
    env: &DeployEnv,
    input: &ReconcileInput,
    budget: OperationBudget,
) -> DRes<ReconcileSummary> {
    budget.check_remaining()?;
    let report_dir = open_dir_nofollow(&env.report_root, &env.expected_uids, &env.stop_at)?;
    let (intent, receipt, intent_sha) = load_reconcile_docs(&report_dir, input, env)?;
    let desc = load_reconcile_package(&intent, env)?;
    let (host, installed_hashes) =
        verify_reconcile_host_and_db(env, &report_dir, &desc, &intent, &receipt, budget)?;
    verify_candidates_and_summary(
        &report_dir,
        (intent, receipt, intent_sha),
        &installed_hashes,
        &host,
        env,
        budget,
    )
}

pub(super) fn run_reconcile_with_budget(
    args: &[&str],
    env: &DeployEnv,
    budget: OperationBudget,
) -> DRes<ReconcileSummary> {
    let input = verify_reconcile_source(args, env)?;
    let _lock = open_existing_reconcile_lock(env)?;
    run_reconcile_locked(env, &input, budget)
}

pub(super) fn run_reconcile(args: &[&str], env: &DeployEnv) -> DRes<ReconcileSummary> {
    run_reconcile_with_budget(args, env, OperationBudget::new())
}
