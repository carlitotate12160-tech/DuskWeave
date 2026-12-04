//! Custody-first PostgreSQL 0041 database, canonical group, and scoped-login provisioning.

pub(super) mod acquisition;
mod cluster;

use super::super::custody::{CustodyCtx, create_exclusive_dir_in, fsync_dirs, open_dir_nofollow};
use super::super::descriptor::ErrorStatus;
use super::files::{PhaseJournal, publish_phase_journal, write_root_json_exclusive};
use super::host::CoreAccount;
use super::input::{DRes, DeployEnv, DeployError, DeployStatus, os_random_hex, valid_pg_ident};
use super::migrations::{NATIVE_MIGRATIONS_0041, wrap_migration_sql};
use super::process::{OperationBudget, run_psql_protected_stdin};
use super::provision_custody::{
    OwnerCustodyDoc, build_custody_doc, verify_config_custody_readonly, write_core_runtime_files,
};
use rustix::fd::{AsFd, OwnedFd};
use rustix::fs::{AtFlags, Mode, fchmod, fchown, statat};
use rustix::io::Errno;
use std::path::Path;

#[cfg(test)]
pub(super) use cluster::{
    build_create_closed_db_sql, build_role_transaction_sql, check_pg_preconditions,
    create_roles_and_closed_db,
};

fn split_parent_leaf<'a>(path: &'a Path, tag: &str) -> DRes<(&'a Path, &'a str)> {
    let parent = path
        .parent()
        .ok_or_else(|| DeployError::refused(format!("{tag}_missing_parent")))?;
    let leaf = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| DeployError::refused(format!("{tag}_invalid_leaf")))?;
    Ok((parent, leaf))
}

fn open_absent_config_parent(env: &DeployEnv) -> DRes<(OwnedFd, &str)> {
    let (parent, leaf) = split_parent_leaf(&env.config_root, "config_root")?;
    let parent_fd = open_dir_nofollow(parent, &env.expected_uids, &env.stop_at)?;
    if !matches!(
        statat(&parent_fd, leaf.as_bytes(), AtFlags::SYMLINK_NOFOLLOW),
        Err(Errno::NOENT)
    ) {
        return Err(DeployError::refused("config_root_collision"));
    }
    Ok((parent_fd, leaf))
}

fn seal_config_dir_perms(cfg_dir: &OwnedFd, parent_fd: &OwnedFd, core: &CoreAccount) -> DRes<()> {
    let root_uid = rustix::fs::Uid::from_raw(rustix::process::geteuid().as_raw());
    let core_gid = rustix::fs::Gid::from_raw(core.gid);
    fchown(cfg_dir.as_fd(), Some(root_uid), Some(core_gid))
        .map_err(|_| DeployError::incomplete("config_root_chown_failed"))?;
    fchmod(cfg_dir.as_fd(), Mode::from_bits_truncate(0o750))
        .map_err(|_| DeployError::incomplete("config_root_chmod_failed"))?;
    fsync_dirs(&[cfg_dir, parent_fd])?;
    Ok(())
}

fn create_config_root_and_custody(
    env: &DeployEnv,
    core: &CoreAccount,
    doc: &OwnerCustodyDoc,
) -> DRes<OwnedFd> {
    let (parent_fd, leaf) = open_absent_config_parent(env)?;
    let ctx = CustodyCtx::new(&env.expected_uids, ErrorStatus::Refused);
    let cfg_dir = create_exclusive_dir_in(&parent_fd, leaf, 0o700, ctx)?;
    write_root_json_exclusive(
        &cfg_dir,
        "owner-custody.json",
        doc,
        0o400,
        &env.expected_uids,
    )?;
    seal_config_dir_perms(&cfg_dir, &parent_fd, core)?;
    Ok(cfg_dir)
}

pub(super) fn apply_single_migration(
    env: &DeployEnv,
    admin_role: &str,
    num: &str,
    body: &str,
    budget: OperationBudget,
) -> DRes<()> {
    let scratch = env
        .lock_path
        .parent()
        .ok_or_else(|| DeployError::incomplete("lock_missing_parent"))?;
    let sql = wrap_migration_sql(num, admin_role, body);
    match run_psql_protected_stdin(
        &env.pg_container,
        &env.database,
        &sql,
        scratch,
        &env.expected_uids,
        &env.stop_at,
        budget,
    ) {
        Ok(_) => Ok(()),
        Err(err) => Err(match err.status {
            DeployStatus::Incomplete => DeployError::incomplete(format!("migration_failed:{num}")),
            DeployStatus::Unknown => {
                DeployError::unknown(format!("migration_unknown:{num}:{}", err.reason))
            }
            status => DeployError::at(status, format!("migration_refused:{num}:{}", err.reason)),
        }),
    }
}

fn apply_0041_migrations(env: &DeployEnv, admin_role: &str, budget: OperationBudget) -> DRes<()> {
    for (num, body) in NATIVE_MIGRATIONS_0041 {
        apply_single_migration(env, admin_role, num, body, budget)?;
    }
    super::check_test_unknown("after_0041_migration_commit")?;
    Ok(())
}

fn publish_provision_failure_journal(
    env: &DeployEnv,
    report_dir: &OwnedFd,
    qref: &str,
    replaced_leaves: &[String],
    database_custody_written: bool,
    err: DeployError,
) -> DeployError {
    let status = if err.status == DeployStatus::Unknown {
        "UNKNOWN"
    } else {
        "INCOMPLETE"
    };
    let journal = PhaseJournal {
        qualification_ref: qref.to_owned(),
        phase: "provision_failed".to_owned(),
        status: status.to_owned(),
        replaced_leaves: replaced_leaves.to_vec(),
        database_custody_written,
        reason: Some(err.reason.clone()),
    };
    if publish_phase_journal(report_dir, &journal, &env.expected_uids).is_err() {
        return DeployError::unknown(format!("phase_journal_custody_unresolved:{}", err.reason));
    }
    err
}

fn setup_custody_and_roles(
    env: &DeployEnv,
    report_dir: &OwnedFd,
    qref: &str,
    core: &CoreAccount,
    replaced_leaves: &[String],
    suffix: &str,
    budget: OperationBudget,
) -> DRes<(OwnedFd, OwnerCustodyDoc)> {
    let existing_groups = cluster::check_pg_preconditions(env, suffix, budget)?;
    let doc = build_custody_doc(qref, env, suffix)?;
    let cfg_dir = create_config_root_and_custody(env, core, &doc)?;
    let journal = PhaseJournal {
        qualification_ref: qref.to_owned(),
        phase: "custody_written".to_owned(),
        status: "INCOMPLETE".to_owned(),
        replaced_leaves: replaced_leaves.to_vec(),
        database_custody_written: true,
        reason: None,
    };
    publish_phase_journal(report_dir, &journal, &env.expected_uids)?;
    let res = cluster::create_roles_and_closed_db(env, &doc, &existing_groups, budget).and_then(
        |(roles_batch, db_acq)| {
            acquisition::validate_bootstrap_principals(&doc, &roles_batch, &db_acq)
        },
    );
    if let Err(err) = res {
        return Err(publish_provision_failure_journal(
            env,
            report_dir,
            qref,
            replaced_leaves,
            true,
            err,
        ));
    }
    Ok((cfg_dir, doc))
}

fn finalize_provisioned_db(
    env: &DeployEnv,
    cfg_dir: &OwnedFd,
    core: &CoreAccount,
    doc: &OwnerCustodyDoc,
    budget: OperationBudget,
) -> DRes<String> {
    apply_0041_migrations(env, &doc.admin_role, budget)?;
    budget.check_remaining()?;
    let env_sha = write_core_runtime_files(env, cfg_dir, core, doc)?;
    let (_verified_doc, verified_env_sha) =
        verify_config_custody_readonly(env, core, Some(doc), DeployStatus::Incomplete)?;
    if verified_env_sha != env_sha {
        return Err(DeployError::incomplete(
            "environment_sha256_readback_mismatch",
        ));
    }
    Ok(env_sha)
}

pub(super) fn provision_database_0041(
    env: &DeployEnv,
    report_dir: &OwnedFd,
    qref: &str,
    core: &CoreAccount,
    replaced_leaves: &[String],
    budget: OperationBudget,
) -> DRes<(OwnerCustodyDoc, String)> {
    if (
        valid_pg_ident(&env.database),
        valid_pg_ident(&env.role_prefix),
    ) != (true, true)
    {
        return Err(DeployError::refused("database_or_role_prefix_invalid"));
    }
    let suffix = os_random_hex(4)?;
    let (cfg_dir, doc) = setup_custody_and_roles(
        env,
        report_dir,
        qref,
        core,
        replaced_leaves,
        &suffix,
        budget,
    )?;
    match finalize_provisioned_db(env, &cfg_dir, core, &doc, budget) {
        Ok(env_sha) => Ok((doc, env_sha)),
        Err(err) => Err(publish_provision_failure_journal(
            env,
            report_dir,
            qref,
            replaced_leaves,
            true,
            err,
        )),
    }
}
