//! Execution phases and summary construction for `dw-qualify public-release prepare-deployment`.

use super::super::custody::{CustodyCtx, create_exclusive_dir_in, fsync_dirs, open_dir_nofollow};
use super::super::descriptor::{
    DESCRIPTOR_FILENAME, ErrorStatus, ExpectedVerifyPins, MAX_DESCRIPTOR_BYTES,
    PublicReleaseDescriptor, parse_and_validate, verify_external_pins,
};
use super::super::package::verify_release;
use super::super::sanitize_process_env;
use super::super::source::{OperatorPins, verify_operator_source};
use super::binding::{BindingInputs, finalize_unapplied_binding};
use super::files::{
    PhaseJournal, acquire_prepare_lock, publish_phase_journal, read_strict_json_in,
    write_root_json_exclusive,
};
use super::host::{HostSinks, observe_host_sinks};
use super::host_pg::{check_quiescence, qualify_pg_service};
use super::image::verify_image_via_inspection_container;
use super::input::{
    DRes, DeployEnv, DeployError, DeployStatus, PreparationIntent, PrepareInput, build_intent,
    check_root_euid, new_random_uuid_v4,
};
use super::install::{InstallInputs, InstallOutcome, backup_stage_and_install};
use super::install_observe::{
    ActiveManifestObs, PreviousBinaryRecord, observe_active_manifest, observe_previous_binaries,
};
use super::process::{OperationBudget, docker_available_check};
use super::provision::provision_database_0041;
use super::provision_custody::OwnerCustodyDoc;
use rustix::fd::OwnedFd;
use rustix::fs::{AtFlags, statat};
use rustix::io::Errno;
use serde::Serialize;
use std::path::Path;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize)]
pub(super) struct PrepareSummary {
    pub status: String,
    pub qualification_ref: String,
    pub intent_sha256: String,
    pub candidate_manifest_sha256: String,
    pub candidate_sql_row_sha256: String,
    pub backup_manifest_sha256: String,
    pub environment_sha256: String,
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

fn ensure_dir_absent<'a>(
    target: &'a Path,
    env: &DeployEnv,
    tag: &str,
) -> DRes<(&'a Path, &'a str)> {
    let parent = target
        .parent()
        .ok_or_else(|| DeployError::refused(format!("{tag}_missing_parent")))?;
    let leaf = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| DeployError::refused(format!("{tag}_invalid_leaf")))?;
    let parent_fd = open_dir_nofollow(parent, &env.expected_uids, &env.stop_at)?;
    if !matches!(
        statat(&parent_fd, leaf.as_bytes(), AtFlags::SYMLINK_NOFOLLOW),
        Err(Errno::NOENT)
    ) {
        return Err(DeployError::refused(format!("{tag}_collision")));
    }
    Ok((parent, leaf))
}

fn ensure_no_collisions(env: &DeployEnv) -> DRes<(&Path, &str)> {
    let report = ensure_dir_absent(&env.report_root, env, "report_root")?;
    ensure_dir_absent(&env.config_root, env, "config_root")?;
    Ok(report)
}

fn prepare_inputs_and_operator(args: &[&str], env: &DeployEnv) -> DRes<PrepareInput> {
    sanitize_process_env()?;
    let now_ms = env.now_ms()?;
    let input = PrepareInput::parse(args, now_ms)?;
    check_root_euid(env)?;
    let op_pins = OperatorPins {
        operator_commit: &input.operator_commit,
        operator_tree: &input.operator_tree,
        operator_sha256: &input.operator_sha256,
    };
    verify_operator_source(
        &env.operator_source_root,
        &op_pins,
        &env.expected_uids,
        &env.operator_exe_uids,
        &env.stop_at,
        env.operator_baseline_commit.as_deref(),
        env.operator_exe_override.as_deref(),
    )?;
    Ok(input)
}

pub(super) fn load_verified_package_fd(
    package_dir: &Path,
    verify_pins: &ExpectedVerifyPins<'_>,
    env: &DeployEnv,
) -> DRes<(OwnedFd, PublicReleaseDescriptor)> {
    verify_release(
        package_dir,
        verify_pins,
        Some(&env.expected_uids),
        Some(&env.stop_at),
        env.allow_synthetic_bundle,
    )?;
    super::after_verify_pkg(package_dir);
    let pkg_dir = open_dir_nofollow(package_dir, &env.expected_uids, &env.stop_at)?;
    let (_parsed, raw, desc_sha): (PublicReleaseDescriptor, _, _) = read_strict_json_in(
        &pkg_dir,
        DESCRIPTOR_FILENAME,
        &env.expected_uids,
        &[0o444, 0o400],
        MAX_DESCRIPTOR_BYTES,
        DeployStatus::Refused,
    )?;
    if desc_sha != verify_pins.expected_descriptor_sha256 {
        return Err(DeployError::refused("descriptor_sha256_mismatch"));
    }
    let validated = parse_and_validate(&raw, env.allow_synthetic_bundle)?;
    verify_external_pins(&validated, verify_pins)?;
    Ok((pkg_dir, validated))
}

fn verify_and_read_package(
    input: &PrepareInput,
    env: &DeployEnv,
) -> DRes<(OwnedFd, PublicReleaseDescriptor)> {
    let verify_pins = ExpectedVerifyPins {
        expected_descriptor_sha256: &input.expected_descriptor_sha256,
        expected_commit: &input.expected_commit,
        expected_tree: &input.expected_tree,
        expected_driver_commit: &input.expected_driver_commit,
        expected_driver_tree: &input.expected_driver_tree,
        expected_image_digest: &input.expected_image_digest,
    };
    load_verified_package_fd(&input.package_dir, &verify_pins, env)
}

fn prepare_preflight_checks(env: &DeployEnv, budget: OperationBudget) -> DRes<HostSinks> {
    docker_available_check(budget)?;
    qualify_pg_service(env, budget)?;
    observe_host_sinks(env, budget)
}

struct PrepareSnapshot<'a> {
    report_parent: &'a Path,
    report_leaf: &'a str,
    old_bins: Vec<PreviousBinaryRecord>,
    old_manifest: ActiveManifestObs,
    qref: Uuid,
    qref_str: String,
}

fn collect_prepare_snapshot<'a>(
    env: &'a DeployEnv,
    budget: OperationBudget,
) -> DRes<PrepareSnapshot<'a>> {
    let (report_parent, report_leaf) = ensure_no_collisions(env)?;
    check_quiescence(env, false, budget)?;
    let old_bins = observe_previous_binaries(env)?;
    let fresh_now_ms = env.now_ms()?;
    let old_manifest = observe_active_manifest(env, fresh_now_ms)?;
    let qref = new_random_uuid_v4()?;
    let qref_str = qref.to_string();
    Ok(PrepareSnapshot {
        report_parent,
        report_leaf,
        old_bins,
        old_manifest,
        qref,
        qref_str,
    })
}

fn init_report_and_journal(
    snap: &PrepareSnapshot<'_>,
    input: &PrepareInput,
    env: &DeployEnv,
    image_ref: &str,
) -> DRes<(OwnedFd, PreparationIntent, String)> {
    let r_parent_fd = open_dir_nofollow(snap.report_parent, &env.expected_uids, &env.stop_at)?;
    let ctx = CustodyCtx::new(&env.expected_uids, ErrorStatus::Refused);
    let report_dir = create_exclusive_dir_in(&r_parent_fd, snap.report_leaf, 0o700, ctx)?;
    let intent = build_intent(snap.qref, input, env, image_ref);
    let (intent_sha, _) = write_root_json_exclusive(
        &report_dir,
        "preparation-intent.json",
        &intent,
        0o400,
        &env.expected_uids,
    )?;
    let start_journal = PhaseJournal {
        qualification_ref: snap.qref_str.clone(),
        phase: "prepare_started".to_owned(),
        status: "INCOMPLETE".to_owned(),
        replaced_leaves: Vec::new(),
        database_custody_written: false,
        reason: None,
    };
    publish_phase_journal(&report_dir, &start_journal, &env.expected_uids)?;
    fsync_dirs(&[&report_dir, &r_parent_fd])?;
    Ok((report_dir, intent, intent_sha))
}

fn journal_status_for(status: DeployStatus) -> String {
    if status == DeployStatus::Unknown {
        "UNKNOWN".to_owned()
    } else {
        "INCOMPLETE".to_owned()
    }
}

fn verify_image_after_intent(
    env: &DeployEnv,
    report_dir: &OwnedFd,
    desc: &PublicReleaseDescriptor,
    qref_str: &str,
    budget: OperationBudget,
) -> DRes<()> {
    let Err(err) = verify_image_via_inspection_container(env, desc, qref_str, budget) else {
        return Ok(());
    };
    let failed_journal = PhaseJournal {
        qualification_ref: qref_str.to_owned(),
        phase: "prepare_started".to_owned(),
        status: journal_status_for(err.status),
        replaced_leaves: Vec::new(),
        database_custody_written: false,
        reason: Some(err.reason.clone()),
    };
    if publish_phase_journal(report_dir, &failed_journal, &env.expected_uids).is_err() {
        return Err(DeployError::unknown(format!(
            "phase_journal_custody_unresolved:{}",
            err.reason
        )));
    }
    Err(err)
}

#[allow(clippy::too_many_arguments)]
fn prepare_install_and_database(
    env: &DeployEnv,
    report_dir: &OwnedFd,
    pkg_dir: &OwnedFd,
    desc: &PublicReleaseDescriptor,
    snap: &PrepareSnapshot<'_>,
    host: &HostSinks,
    budget: OperationBudget,
) -> DRes<(InstallOutcome, OwnerCustodyDoc, String)> {
    verify_image_after_intent(env, report_dir, desc, &snap.qref_str, budget)?;
    budget.check_remaining()?;
    let install_out = backup_stage_and_install(
        env,
        report_dir,
        pkg_dir,
        &InstallInputs {
            qref: &snap.qref_str,
            desc,
            old_bins: &snap.old_bins,
            old_manifest: &snap.old_manifest,
        },
        budget,
    )?;
    budget.check_remaining()?;
    let (custody, env_sha) = provision_database_0041(
        env,
        report_dir,
        &snap.qref_str,
        &host.core,
        &install_out.replaced_leaves,
        budget,
    )?;
    budget.check_remaining()?;
    Ok((install_out, custody, env_sha))
}

#[allow(clippy::too_many_arguments)]
fn execute_prepare_phases(
    env: &DeployEnv,
    report_dir: &OwnedFd,
    pkg_dir: &OwnedFd,
    desc: &PublicReleaseDescriptor,
    snap: &PrepareSnapshot<'_>,
    host: &HostSinks,
    intent: &PreparationIntent,
    intent_sha: &str,
    budget: OperationBudget,
) -> DRes<PrepareSummary> {
    let (install_out, custody, env_sha) =
        prepare_install_and_database(env, report_dir, pkg_dir, desc, snap, host, budget)?;
    let receipt = finalize_unapplied_binding(
        env,
        report_dir,
        &BindingInputs {
            intent,
            intent_sha256: intent_sha,
            install: &install_out,
            host,
            prev_manifest: &snap.old_manifest.record,
            custody: &custody,
            env_sha256: &env_sha,
        },
        budget,
    )?;
    Ok(PrepareSummary {
        status: receipt.status,
        qualification_ref: receipt.qualification_ref,
        intent_sha256: intent_sha.to_owned(),
        candidate_manifest_sha256: receipt.candidate_manifest_sha256,
        candidate_sql_row_sha256: receipt.candidate_sql_row_sha256,
        backup_manifest_sha256: receipt.backup_manifest_sha256,
        environment_sha256: receipt.environment_sha256,
        image_digest: receipt.image_digest,
        database: receipt.database,
        role_prefix: receipt.role_prefix,
        admin_role: receipt.admin_role,
        current_qualified: false,
        native_qualification: "UNVERIFIED".to_owned(),
        pilot_ready: false,
        applied_manifest: false,
        applied_sql_row: false,
    })
}

fn run_locked_prepare(
    env: &DeployEnv,
    input: &PrepareInput,
    pkg_dir: &OwnedFd,
    desc: &PublicReleaseDescriptor,
    host: &HostSinks,
    budget: OperationBudget,
) -> DRes<PrepareSummary> {
    let snap = collect_prepare_snapshot(env, budget)?;
    let (report_dir, intent, intent_sha) =
        init_report_and_journal(&snap, input, env, &desc.image_ref)?;
    execute_prepare_phases(
        env,
        &report_dir,
        pkg_dir,
        desc,
        &snap,
        host,
        &intent,
        &intent_sha,
        budget,
    )
}

pub(super) fn run_prepare_with_budget(
    args: &[&str],
    env: &DeployEnv,
    budget: OperationBudget,
) -> DRes<PrepareSummary> {
    let input = prepare_inputs_and_operator(args, env)?;
    let (pkg_dir, desc) = verify_and_read_package(&input, env)?;
    let host = prepare_preflight_checks(env, budget)?;
    let _lock = acquire_prepare_lock(env)?;
    run_locked_prepare(env, &input, &pkg_dir, &desc, &host, budget)
}

pub(super) fn run_prepare(args: &[&str], env: &DeployEnv) -> DRes<PrepareSummary> {
    run_prepare_with_budget(args, env, OperationBudget::new())
}
