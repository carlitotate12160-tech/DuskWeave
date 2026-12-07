//! Bounded self-exe PostgreSQL child for compatible reuse probes, INSERT/readback, and inspection.

use super::super::binding::CandidateSqlRow;
use super::super::catalog::{
    DEV_ACTIVE_STATE_CHECKS, DEV_CURRENT_GRANTS_SQL, execute_compatible_pg_probe,
    verify_compatible_catalog_preamble, verify_dev_reusable_state,
};
use super::super::catalog_probes::connect_login;
use super::super::input::{DRes, DeployEnv, DeployError, DeployStatus};
use super::super::process::OperationBudget;
#[cfg(not(test))]
use super::super::process_io::run_command_window;
use super::super::provision_custody::{
    CANONICAL_ROLE_SPECS, OwnerCustodyDoc, validate_custody_binding,
};
use super::input::{
    DevPgOp, DevPgRequest, DevPgResponse, DevPgResult, SqlStateCounts, write_json_memfd,
};
use postgres::Client;
use std::collections::BTreeMap;
#[cfg(not(test))]
use std::process::{Command, Stdio};
use uuid::Uuid;

pub(super) const DEV_PG_FRAME_PREFIX: &str = "DW_DEV_PG_FRAME:";
pub(super) const MAX_DEV_PG_REQ_BYTES: usize = 131_072;
#[cfg(not(test))]
const FIXED_PG_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
const INSERT_QUAL_SQL: &str = "INSERT INTO execution.live_qualifications (qualification_ref, run_profile, purpose, release_sha256, launcher_sha256, capture_sha256, exporter_sha256, image_digest, manifest_sha256, boot_id, resolver_ipv4, valid_from_ms, valid_until_ms) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11::text::inet, $12, $13)";
const SELECT_QUAL_SQL: &str = "SELECT qualification_ref::text, run_profile, purpose, release_sha256, launcher_sha256, capture_sha256, exporter_sha256, image_digest, manifest_sha256, boot_id::text, host(resolver_ipv4)::text, valid_from_ms, valid_until_ms FROM execution.live_qualifications WHERE qualification_ref = $1";

fn parse_uuid(raw: &str, status: DeployStatus, tag: &str) -> DRes<Uuid> {
    Uuid::parse_str(raw)
        .ok()
        .filter(|u| !u.is_nil())
        .ok_or_else(|| DeployError::at(status, tag))
}

fn decode_sql_row(r: &postgres::Row, st: DeployStatus) -> DRes<CandidateSqlRow> {
    let s: Vec<String> = (0..=10)
        .map(|i| r.try_get::<_, String>(i))
        .collect::<Result<_, _>>()
        .map_err(|_| DeployError::at(st, "sql_readback_col_failed"))?;
    let n: Vec<i64> = (11..=12)
        .map(|i| r.try_get::<_, i64>(i))
        .collect::<Result<_, _>>()
        .map_err(|_| DeployError::at(st, "sql_readback_col_failed"))?;
    Ok(CandidateSqlRow {
        qualification_ref: s[0].clone(),
        run_profile: s[1].clone(),
        purpose: s[2].clone(),
        release_sha256: s[3].clone(),
        launcher_sha256: s[4].clone(),
        capture_sha256: s[5].clone(),
        exporter_sha256: s[6].clone(),
        image_digest: s[7].clone(),
        manifest_sha256: s[8].clone(),
        boot_id: s[9].clone(),
        resolver_ipv4: s[10].clone(),
        valid_from_ms: n[0],
        valid_until_ms: n[1],
    })
}

fn query_sql_row(
    client: &mut Client,
    qref_str: &str,
    st: DeployStatus,
) -> DRes<Option<CandidateSqlRow>> {
    let qref = parse_uuid(qref_str, st, "sql_qref_invalid")?;
    let rows = client
        .query(SELECT_QUAL_SQL, &[&qref])
        .map_err(|_| DeployError::at(st, "sql_qualification_readback_failed"))?;
    rows.first().map(|r| decode_sql_row(r, st)).transpose()
}

fn commit_qualification_insert(
    doc: &OwnerCustodyDoc,
    exp: &CandidateSqlRow,
    qref: Uuid,
    boot: Uuid,
    now_ms: i64,
) -> DRes<()> {
    let mut admin = connect_login(&doc.admin_dsn, "admin_insert", DeployStatus::Incomplete)?;
    let mut tx = admin
        .build_transaction()
        .isolation_level(postgres::IsolationLevel::Serializable)
        .start()
        .map_err(|_| DeployError::incomplete("sql_tx_begin_failed"))?;
    verify_dev_reusable_state(&mut tx, DeployStatus::Incomplete, now_ms)?;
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
    tx.commit()
        .map_err(|_| DeployError::unknown("sql_qualification_commit_uncertain"))
}

fn verify_committed_row(doc: &OwnerCustodyDoc, exp: &CandidateSqlRow) -> DRes<CandidateSqlRow> {
    let mut reader = connect_login(&doc.admin_dsn, "admin_readback", DeployStatus::Unknown)?;
    let row = query_sql_row(&mut reader, &exp.qualification_ref, DeployStatus::Unknown)?
        .ok_or_else(|| DeployError::unknown("sql_qualification_missing_after_commit"))?;
    if &row != exp {
        return Err(DeployError::unknown("sql_qualification_readback_mismatch"));
    }
    Ok(row)
}

fn insert_and_verify_row(
    doc: &OwnerCustodyDoc,
    exp: &CandidateSqlRow,
    now_ms: i64,
) -> DRes<CandidateSqlRow> {
    let qref = parse_uuid(
        &exp.qualification_ref,
        DeployStatus::Incomplete,
        "sql_qref_invalid",
    )?;
    let boot = parse_uuid(
        &exp.boot_id,
        DeployStatus::Incomplete,
        "sql_boot_id_invalid",
    )?;
    commit_qualification_insert(doc, exp, qref, boot, now_ms)?;
    super::super::check_test_fail("sql_lost_ack")?;
    verify_committed_row(doc, exp)
}

fn inspect_pg_state(
    doc: &OwnerCustodyDoc,
    qref: Option<&str>,
    now_ms: i64,
) -> DRes<(Option<CandidateSqlRow>, SqlStateCounts)> {
    let mut admin = connect_login(&doc.admin_dsn, "admin_inspect", DeployStatus::Unknown)?;
    let row = qref
        .map(|q| query_sql_row(&mut admin, q, DeployStatus::Unknown))
        .transpose()?
        .flatten();
    let cnt =
        |c: &mut Client, sql: &str, p: &[&(dyn postgres::types::ToSql + Sync)]| -> DRes<i64> {
            c.query_one(sql, p)
                .and_then(|r| r.try_get(0))
                .map_err(|_| DeployError::unknown("sql_inspect_query_failed"))
        };
    let active: Vec<i64> = DEV_ACTIVE_STATE_CHECKS
        .iter()
        .map(|(sql, _)| cnt(&mut admin, sql, &[]))
        .collect::<DRes<_>>()?;
    let counts = SqlStateCounts {
        active_autonomous_control: active[0],
        active_session_fences: active[1],
        active_or_protected_steps: active[2],
        unconfirmed_effect_control: active[3],
        current_grants: cnt(&mut admin, DEV_CURRENT_GRANTS_SQL, &[&now_ms])?,
    };
    Ok((row, counts))
}

fn check_pg_scope(req: &DevPgRequest) -> DRes<()> {
    let actual = (
        req.custody.database.as_str(),
        req.custody.role_prefix.as_str(),
    );
    let expected = (
        req.expected_database.as_str(),
        req.expected_role_prefix.as_str(),
    );
    if actual != expected {
        return Err(DeployError::refused("dev_pg_scope_mismatch"));
    }
    Ok(())
}

fn dispatch_dev_pg_op(req: &DevPgRequest) -> DRes<DevPgResult> {
    check_pg_scope(req)?;
    match &req.op {
        DevPgOp::ProbeCompatible { now_ms } => {
            execute_compatible_pg_probe(&req.custody, DeployStatus::Refused, *now_ms)
                .map(DevPgResult::Roles)
        }
        DevPgOp::InsertAndReadback { row, now_ms } => {
            insert_and_verify_row(&req.custody, row, *now_ms).map(DevPgResult::Row)
        }
        DevPgOp::Inspect {
            qualification_ref,
            now_ms,
        } => {
            let (row, counts) =
                inspect_pg_state(&req.custody, qualification_ref.as_deref(), *now_ms)?;
            Ok(DevPgResult::Inspect { row, counts })
        }
    }
}

pub(super) fn execute_dev_pg_request(req: DevPgRequest) -> DevPgResponse {
    match dispatch_dev_pg_op(&req) {
        Ok(r) => DevPgResponse {
            ok: true,
            operation_id: req.operation_id,
            database: req.expected_database,
            result: Some(r),
            error_status: None,
            error_reason: None,
        },
        Err(e) => DevPgResponse::err(req.operation_id, req.expected_database, e),
    }
}

#[cfg(not(test))]
fn invoke_pg_child(
    env: &DeployEnv,
    req: &DevPgRequest,
    budget: OperationBudget,
) -> DRes<DevPgResponse> {
    let exe = super::candidate::verify_self_exe_custody(env)?;
    let mut cmd = Command::new(&exe);
    cmd.env_clear()
        .env("PATH", FIXED_PG_PATH)
        .env("LC_ALL", "C")
        .args(["dev-deploy", "__internal-dev-pg"]);
    let fd = write_json_memfd(
        "dw_dev_pg_req",
        MAX_DEV_PG_REQ_BYTES,
        req,
        DeployStatus::Unknown,
    )?;
    super::candidate::extract_dev_pg_frame(
        &run_command_window(cmd, Stdio::from(fd), budget.command_window()?, "dev_pg")?.stdout,
        DEV_PG_FRAME_PREFIX,
    )
}

#[cfg(test)]
fn invoke_pg_child(
    _env: &DeployEnv,
    req: &DevPgRequest,
    _budget: OperationBudget,
) -> DRes<DevPgResponse> {
    let _ = write_json_memfd(
        "dw_dev_pg_req",
        MAX_DEV_PG_REQ_BYTES,
        req,
        DeployStatus::Unknown,
    )?;
    if let Some(custom) = super::test_invoke_dev_pg(req) {
        return custom;
    }
    Ok(execute_dev_pg_request(req.clone()))
}

pub(super) fn run_internal_dev_pg_cli() -> std::process::ExitCode {
    use std::process::ExitCode;
    if super::super::super::sanitize_process_env().is_err() {
        println!("{{\"status\":\"REFUSED\",\"reason\":\"internal_dev_pg_forbidden_env\"}}");
        return ExitCode::from(2);
    }
    if rustix::process::geteuid().as_raw() != 0 {
        println!("{{\"status\":\"REFUSED\",\"reason\":\"root_euid_required\"}}");
        return ExitCode::from(2);
    }
    let resp = super::candidate::read_dev_pg_stdin_req(MAX_DEV_PG_REQ_BYTES).map_or_else(
        |e| DevPgResponse::err(String::new(), String::new(), e),
        execute_dev_pg_request,
    );
    if let Ok(line) = serde_json::to_string(&resp) {
        println!("{DEV_PG_FRAME_PREFIX}{line}");
    }
    if resp.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn run_dev_pg_op(
    env: &DeployEnv,
    op_id: &str,
    doc: &OwnerCustodyDoc,
    op: DevPgOp,
    fallback: DeployStatus,
    budget: OperationBudget,
) -> DRes<DevPgResult> {
    let req = DevPgRequest {
        operation_id: op_id.to_owned(),
        expected_database: env.database.clone(),
        expected_role_prefix: env.role_prefix.clone(),
        custody: doc.clone(),
        op,
    };
    invoke_pg_child(env, &req, budget)?.into_result(fallback, op_id, &env.database)
}

pub(super) fn probe_compatible_db(
    env: &DeployEnv,
    op_id: &str,
    doc: &OwnerCustodyDoc,
    now_ms: i64,
    budget: OperationBudget,
) -> DRes<BTreeMap<String, String>> {
    verify_compatible_catalog_preamble(env, doc, DeployStatus::Refused, budget)?;
    let DevPgResult::Roles(got) = run_dev_pg_op(
        env,
        op_id,
        doc,
        DevPgOp::ProbeCompatible { now_ms },
        DeployStatus::Refused,
        budget,
    )?
    else {
        return Err(DeployError::refused("dev_pg_unexpected_result"));
    };
    let mut exp = BTreeMap::from([("admin".to_owned(), doc.admin_role.clone())]);
    for spec in &CANONICAL_ROLE_SPECS {
        let login = doc
            .logins
            .get(spec.key)
            .ok_or_else(|| DeployError::refused("missing_custody_login"))?;
        exp.insert(spec.key.to_owned(), login.role.clone());
    }
    if got != exp {
        return Err(DeployError::refused("dev_pg_probed_roles_mismatch"));
    }
    Ok(got)
}

pub(super) fn insert_and_readback_qualification(
    env: &DeployEnv,
    op_id: &str,
    doc: &OwnerCustodyDoc,
    row: &CandidateSqlRow,
    now_ms: i64,
    budget: OperationBudget,
) -> DRes<CandidateSqlRow> {
    validate_custody_binding(env, doc, None, DeployStatus::Incomplete)?;
    let DevPgResult::Row(got) = run_dev_pg_op(
        env,
        op_id,
        doc,
        DevPgOp::InsertAndReadback {
            row: Box::new(row.clone()),
            now_ms,
        },
        DeployStatus::Unknown,
        budget,
    )?
    else {
        return Err(DeployError::unknown("dev_pg_unexpected_result"));
    };
    if &got != row {
        return Err(DeployError::unknown("sql_qualification_resp_mismatch"));
    }
    Ok(got)
}

pub(super) fn inspect_sql_state(
    env: &DeployEnv,
    op_id: &str,
    doc: &OwnerCustodyDoc,
    qref: Option<&str>,
    now_ms: i64,
    budget: OperationBudget,
) -> DRes<(Option<CandidateSqlRow>, SqlStateCounts)> {
    let DevPgResult::Inspect { row, counts } = run_dev_pg_op(
        env,
        op_id,
        doc,
        DevPgOp::Inspect {
            qualification_ref: qref.map(ToOwned::to_owned),
            now_ms,
        },
        DeployStatus::Unknown,
        budget,
    )?
    else {
        return Err(DeployError::unknown("sql_inspect_unexpected_result"));
    };
    Ok((row, counts))
}
