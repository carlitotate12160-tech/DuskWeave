//! Guarded-state exclusion, recheck, qualification insertion, and commit. Nothing else.

use super::super::super::binding::CandidateSqlRow;
use super::super::super::catalog::verify_dev_reusable_state;
use super::super::super::catalog_probes::connect_login;
use super::super::super::input::{DRes, DeployError, DeployStatus, system_now_ms};
use super::super::super::provision_custody::OwnerCustodyDoc;
#[cfg(test)]
use super::super::run_test_commit_hook as before_commit;
use uuid::Uuid;

const INSERT_QUAL_SQL: &str = "INSERT INTO execution.live_qualifications (qualification_ref, run_profile, purpose, release_sha256, launcher_sha256, capture_sha256, exporter_sha256, image_digest, manifest_sha256, boot_id, resolver_ipv4, valid_from_ms, valid_until_ms) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11::text::inet, $12, $13)";

/// PostgreSQL locks the listed tables left to right; the order is fixed. The mode conflicts with
/// ordinary writes and with itself, and lasts until commit or rollback.
const LOCK_GUARDED_STATE_SQL: &str = "LOCK TABLE execution.autonomous_control, execution.https_loop_steps, execution.live_effect_control, execution.live_qualifications, execution.session_fences IN SHARE ROW EXCLUSIVE MODE";

#[cfg(not(test))]
fn before_commit() {}

fn check_window_after_lock(row: &CandidateSqlRow) -> DRes<()> {
    let now_ms = system_now_ms()?;
    if now_ms < row.valid_from_ms || now_ms >= row.valid_until_ms {
        return Err(DeployError::incomplete(
            "validity_window_exhausted_before_insert",
        ));
    }
    Ok(())
}

pub(super) fn commit_qualification_insert(
    doc: &OwnerCustodyDoc,
    exp: &CandidateSqlRow,
    qref: Uuid,
    boot: Uuid,
    now_ms: i64,
) -> DRes<()> {
    let mut admin = connect_login(&doc.admin_dsn, "admin_insert", DeployStatus::Incomplete)?;
    // READ COMMITTED: each state query after the lock wait sees a fresh snapshot.
    let mut tx = admin
        .build_transaction()
        .isolation_level(postgres::IsolationLevel::ReadCommitted)
        .start()
        .map_err(|_| DeployError::incomplete("sql_tx_begin_failed"))?;
    tx.batch_execute(LOCK_GUARDED_STATE_SQL)
        .map_err(|_| DeployError::incomplete("sql_guarded_state_lock_failed"))?;
    verify_dev_reusable_state(&mut tx, DeployStatus::Incomplete, now_ms)?;
    check_window_after_lock(exp)?;
    let params: [&(dyn postgres::types::ToSql + Sync); 13] = [
        &qref,
        &exp.run_profile,
        &exp.purpose,
        &exp.release_sha256,
        &exp.launcher_sha256,
        &exp.capture_sha256,
        &exp.exporter_sha256,
        &exp.image_digest,
        &exp.manifest_sha256,
        &boot,
        &exp.resolver_ipv4,
        &exp.valid_from_ms,
        &exp.valid_until_ms,
    ];
    tx.execute(INSERT_QUAL_SQL, &params)
        .map_err(|_| DeployError::incomplete("sql_qualification_insert_failed"))?;
    before_commit();
    tx.commit()
        .map_err(|_| DeployError::unknown("sql_qualification_commit_uncertain"))
}
