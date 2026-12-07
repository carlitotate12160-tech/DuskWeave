//! Terminal dev-deploy completion: receipt, completion journal, durability, final freshness, and
//! terminal quarantine. Holds no installation or database authority of its own.

use super::super::super::super::custody::fsync_dirs;
use super::super::super::files::PhaseJournal;
use super::super::super::host::HostSinks;
use super::super::super::input::{DRes, DeployEnv, DeployError};
use super::super::super::process::OperationBudget;
use super::super::PreparedDevDeploy;
use super::super::evidence::{DevDeployReceipt, record_journal, write_op_json};
use super::super::input::DevDeployRequest;
use super::{
    PublishBindingArgs, check_host_and_window_fresh, publish_and_verify_binding, quarantine_failure,
};
use rustix::fd::OwnedFd;
use std::collections::BTreeMap;

/// Original operation bounds carried unchanged through the whole terminal tail.
struct TerminalTail<'a> {
    env: &'a DeployEnv,
    report_fd: &'a OwnedFd,
    op_fd: &'a OwnedFd,
    req: &'a DevDeployRequest,
    host: &'a HostSinks,
    budget: OperationBudget,
}

#[allow(clippy::too_many_arguments)]
pub(in super::super) fn finish_dev_publication(
    env: &DeployEnv,
    report_fd: &OwnedFd,
    op_fd: &OwnedFd,
    req: &DevDeployRequest,
    prep: &PreparedDevDeploy,
    journal: &mut PhaseJournal,
    installed_hashes: BTreeMap<String, String>,
    witness_sha: String,
    budget: OperationBudget,
) -> DRes<DevDeployReceipt> {
    journal.phase = "native_verified".to_owned();
    record_journal(op_fd, journal, &env.expected_uids)?;
    let (manifest, m_sha, _sql_row, sentinel) = publish_and_verify_binding(
        env,
        &PublishBindingArgs {
            report_fd,
            op_dir: op_fd,
            req,
            members: &prep.members,
            installed: &installed_hashes,
            host: &prep.host,
            custody: &prep.custody,
        },
        budget,
    )?;
    let receipt = DevDeployReceipt {
        status: "READY_DEV_HOST".to_owned(),
        operation_id: req.operation_id.clone(),
        qualification_ref: manifest.qualification_ref,
        ready_for_authorized_run: true,
        public_effect_verified: false,
        pilot_ready: false,
        manifest_sha256: m_sha,
        image_digest: req.image_digest.clone(),
        database: prep.custody.database.clone(),
        admin_role: prep.custody.admin_role.clone(),
        installed_hashes,
        native_witness_sha256: witness_sha,
        core_sentinel_disposition: sentinel,
    };
    let tail = TerminalTail {
        env,
        report_fd,
        op_fd,
        req,
        host: &prep.host,
        budget,
    };
    finalize_published_operation(&tail, &receipt, journal)?;
    Ok(receipt)
}

fn finalize_published_operation(
    tail: &TerminalTail<'_>,
    receipt: &DevDeployReceipt,
    journal: &mut PhaseJournal,
) -> DRes<()> {
    publish_terminal_evidence(tail, receipt, journal)
        .map_err(|(tag, err)| quarantine_completion(tail, journal, err, tag))
}

fn publish_success_journal(tail: &TerminalTail<'_>, journal: &mut PhaseJournal) -> DRes<()> {
    journal.phase = "completed".to_owned();
    journal.status = "SUCCEEDED".to_owned();
    journal.database_custody_written = true;
    super::super::super::check_test_unknown("dev_completion_journal")?;
    record_journal(tail.op_fd, journal, &tail.env.expected_uids)
}

fn publish_terminal_evidence(
    tail: &TerminalTail<'_>,
    receipt: &DevDeployReceipt,
    journal: &mut PhaseJournal,
) -> Result<(), (&'static str, DeployError)> {
    write_op_json(
        tail.op_fd,
        "deploy-receipt.json",
        receipt,
        &tail.env.expected_uids,
    )
    .map_err(|e| ("post_publish_receipt", e))?;
    publish_success_journal(tail, journal).map_err(|e| ("post_publish_journal", e))?;
    fsync_dirs(&[tail.op_fd, tail.report_fd])
        .map_err(|e| ("post_publish_durability", DeployError::from(e)))?;
    #[cfg(test)]
    if let Some(hook) = super::super::super::test_hooks::take_terminal_hook() {
        hook(tail.budget);
    }
    // Last step before READY: slow durable writes cannot outlive the window or the budget.
    check_host_and_window_fresh(tail.env, tail.host, tail.req, tail.budget)
        .map_err(|e| ("post_publish_freshness", e))
}

/// The failure record and the demoted journal each independently withhold readiness from
/// `--inspect`, including when manifest invalidation cannot be confirmed.
fn quarantine_completion(
    tail: &TerminalTail<'_>,
    journal: &mut PhaseJournal,
    primary: DeployError,
    tag: &str,
) -> DeployError {
    let err = quarantine_failure(
        tail.env,
        tail.op_fd,
        &tail.req.operation_id,
        primary,
        true,
        tag,
    );
    journal.phase = "completion_failed".to_owned();
    journal.status = err.status.as_str().to_owned();
    journal.reason = Some(err.reason.clone());
    // Best effort: the returned error is already non-success whether or not this lands.
    let _ = record_journal(tail.op_fd, journal, &tail.env.expected_uids);
    err
}
