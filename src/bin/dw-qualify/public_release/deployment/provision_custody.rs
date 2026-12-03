//! Canonical PG group/login spec, owner custody doc, core 0o400 DSN files, and custody checks.

use super::super::custody::{
    CustodyCtx, open_dir_nofollow, read_protected_file_bytes, validate_dir_stat,
};
use super::super::descriptor::{ErrorStatus, sha256_hex};
use super::files::{read_strict_json_in, write_exclusive_owned_bytes_in};
use super::host::CoreAccount;
use super::input::{DRes, DeployEnv, DeployError, DeployStatus, os_random_hex, valid_pg_ident};
use super::probe_worker::{ExpectedCustodyScope, validate_custody_identity};
use rustix::fd::{AsFd, OwnedFd};
use rustix::fs::{fstat, fsync};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(super) struct CanonicalRoleSpec {
    pub key: &'static str,
    pub group: &'static str,
    pub env_var: &'static str,
    pub dsn_leaf: &'static str,
}

pub(super) const CANONICAL_ROLE_SPECS: [CanonicalRoleSpec; 6] = [
    CanonicalRoleSpec {
        key: "core",
        group: "dw_runtime",
        env_var: "DW_DATABASE_URL_FILE",
        dsn_leaf: "core.dsn",
    },
    CanonicalRoleSpec {
        key: "broker",
        group: "dw_m1_broker",
        env_var: "DW_INFERENCE_BROKER_DATABASE_URL_FILE",
        dsn_leaf: "broker.dsn",
    },
    CanonicalRoleSpec {
        key: "cognition",
        group: "dw_m1_cognition",
        env_var: "DW_COGNITION_DATABASE_URL_FILE",
        dsn_leaf: "cognition.dsn",
    },
    CanonicalRoleSpec {
        key: "history",
        group: "dw_m1_trajectory",
        env_var: "DW_TRAJECTORY_DATABASE_URL_FILE",
        dsn_leaf: "history.dsn",
    },
    CanonicalRoleSpec {
        key: "terrain",
        group: "dw_m1_terrain",
        env_var: "DW_TERRAIN_DATABASE_URL_FILE",
        dsn_leaf: "terrain.dsn",
    },
    CanonicalRoleSpec {
        key: "stop",
        group: "dw_m1_stop_writer",
        env_var: "DW_STOP_WRITER_DATABASE_URL_FILE",
        dsn_leaf: "stop.dsn",
    },
];

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct CustodyLogin {
    pub role: String,
    pub group: String,
    pub dsn_leaf: String,
    pub dsn: String,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct OwnerCustodyDoc {
    pub qualification_ref: String,
    pub database: String,
    pub role_prefix: String,
    pub suffix: String,
    pub pg_host: String,
    pub pg_port: u16,
    pub admin_role: String,
    pub admin_dsn: String,
    pub logins: BTreeMap<String, CustodyLogin>,
}

pub(super) fn build_custody_doc(
    qref: &str,
    env: &DeployEnv,
    suffix: &str,
) -> DRes<OwnerCustodyDoc> {
    let admin_role = format!("{}_{}_admin", env.role_prefix, suffix);
    if !valid_pg_ident(&admin_role) {
        return Err(DeployError::refused("admin_role_ident_invalid"));
    }
    let admin_pw = os_random_hex(16)?;
    let admin_dsn = format!(
        "postgres://{}:{}@{}:{}/{}",
        admin_role, admin_pw, env.pg_host, env.pg_port, env.database
    );
    let mut logins = BTreeMap::new();
    for spec in &CANONICAL_ROLE_SPECS {
        let role = format!("{}_{}_{}", env.role_prefix, suffix, spec.key);
        if !valid_pg_ident(&role) {
            return Err(DeployError::refused(format!(
                "login_ident_invalid:{}",
                spec.key
            )));
        }
        let pw = os_random_hex(16)?;
        let dsn = format!(
            "postgres://{}:{}@{}:{}/{}",
            role, pw, env.pg_host, env.pg_port, env.database
        );
        logins.insert(
            spec.key.to_owned(),
            CustodyLogin {
                role,
                group: spec.group.to_owned(),
                dsn_leaf: spec.dsn_leaf.to_owned(),
                dsn,
            },
        );
    }
    Ok(OwnerCustodyDoc {
        qualification_ref: qref.to_owned(),
        database: env.database.clone(),
        role_prefix: env.role_prefix.clone(),
        suffix: suffix.to_owned(),
        pg_host: env.pg_host.clone(),
        pg_port: env.pg_port,
        admin_role,
        admin_dsn,
        logins,
    })
}

fn write_dsn_files_and_env_map(
    env: &DeployEnv,
    cfg_dir: &OwnedFd,
    core: &CoreAccount,
    doc: &OwnerCustodyDoc,
) -> DRes<BTreeMap<String, String>> {
    let mut env_map = BTreeMap::new();
    env_map.insert("DW_DATABASE_CONFIG_MODE".to_owned(), "file".to_owned());
    env_map.insert(
        "DW_M1_RUN_CONTROL_ROOT".to_owned(),
        env.control_root.to_string_lossy().into_owned(),
    );
    for spec in &CANONICAL_ROLE_SPECS {
        let login = doc
            .logins
            .get(spec.key)
            .ok_or_else(|| DeployError::incomplete(format!("missing_login:{}", spec.key)))?;
        write_exclusive_owned_bytes_in(
            cfg_dir,
            spec.dsn_leaf,
            login.dsn.as_bytes(),
            0o400,
            (core.uid, core.gid),
            &[core.uid],
        )?;
        let full_path = env.config_root.join(spec.dsn_leaf);
        env_map.insert(
            spec.env_var.to_owned(),
            full_path.to_string_lossy().into_owned(),
        );
    }
    Ok(env_map)
}

pub(super) fn write_core_runtime_files(
    env: &DeployEnv,
    cfg_dir: &OwnedFd,
    core: &CoreAccount,
    doc: &OwnerCustodyDoc,
) -> DRes<String> {
    let env_map = write_dsn_files_and_env_map(env, cfg_dir, core, doc)?;
    let mut env_bytes = serde_json::to_vec_pretty(&env_map)
        .map_err(|_| DeployError::incomplete("environment_json_serialize_failed"))?;
    env_bytes.push(b'\n');
    let env_sha = write_exclusive_owned_bytes_in(
        cfg_dir,
        "environment.json",
        &env_bytes,
        0o400,
        (core.uid, core.gid),
        &[core.uid],
    )?;
    fsync(cfg_dir.as_fd()).map_err(|_| DeployError::incomplete("config_dir_fsync_failed"))?;
    Ok(env_sha)
}

fn custody_err_status(err_status: DeployStatus) -> ErrorStatus {
    match err_status {
        DeployStatus::Incomplete => ErrorStatus::Incomplete,
        _ => ErrorStatus::Refused,
    }
}

fn open_and_check_custody_dir(
    env: &DeployEnv,
    core: &CoreAccount,
    e_stat: ErrorStatus,
    err_status: DeployStatus,
) -> DRes<OwnedFd> {
    let cfg_dir = open_dir_nofollow(&env.config_root, &env.expected_uids, &env.stop_at)
        .map_err(|e| DeployError::at(err_status, e.reason))?;
    let st = fstat(&cfg_dir).map_err(|_| DeployError::at(err_status, "config_root_stat_failed"))?;
    let ctx = CustodyCtx::new(&env.expected_uids, e_stat);
    validate_dir_stat(&st, ctx).map_err(|e| DeployError::at(err_status, e.reason))?;
    if (st.st_mode & 0o7777, st.st_gid) != (0o750, core.gid) {
        return Err(DeployError::at(
            err_status,
            "config_root_mode_or_gid_mismatch",
        ));
    }
    Ok(cfg_dir)
}

pub(super) fn validate_custody_binding(
    env: &DeployEnv,
    doc: &OwnerCustodyDoc,
    expected_qref: Option<&str>,
    err_status: DeployStatus,
) -> DRes<()> {
    let exp = ExpectedCustodyScope {
        qualification_ref: expected_qref,
        pg_host: &env.pg_host,
        pg_port: env.pg_port,
        database: &env.database,
        role_prefix: &env.role_prefix,
    };
    validate_custody_identity(doc, &exp, err_status, "custody")
}

fn check_expected_custody_doc(
    doc: &OwnerCustodyDoc,
    expected_doc: Option<&OwnerCustodyDoc>,
    err_status: DeployStatus,
) -> DRes<()> {
    let Some(exp) = expected_doc else {
        return Ok(());
    };
    if doc != exp {
        return Err(DeployError::at(err_status, "owner_custody_mismatch"));
    }
    Ok(())
}

fn verify_custody_dsns(
    cfg_dir: &OwnedFd,
    doc: &OwnerCustodyDoc,
    core_uids: &[u32],
    e_stat: ErrorStatus,
    err_status: DeployStatus,
) -> DRes<()> {
    let core_ctx = CustodyCtx::new(core_uids, e_stat);
    for spec in &CANONICAL_ROLE_SPECS {
        let login = doc.logins.get(spec.key).ok_or_else(|| {
            DeployError::at(err_status, format!("custody_missing_login:{}", spec.key))
        })?;
        let dsn_bytes =
            read_protected_file_bytes(cfg_dir, spec.dsn_leaf, core_ctx, Some(&[0o400]), 4096)
                .map_err(|e| DeployError::at(err_status, e.reason))?;
        if sha256_hex(&dsn_bytes) != sha256_hex(login.dsn.as_bytes()) {
            return Err(DeployError::at(
                err_status,
                format!("dsn_content_mismatch:{}", spec.dsn_leaf),
            ));
        }
    }
    Ok(())
}

pub(super) fn verify_config_custody_readonly(
    env: &DeployEnv,
    core: &CoreAccount,
    expected_doc: Option<&OwnerCustodyDoc>,
    err_status: DeployStatus,
) -> DRes<(OwnerCustodyDoc, String)> {
    let e_stat = custody_err_status(err_status);
    let cfg_dir = open_and_check_custody_dir(env, core, e_stat, err_status)?;
    let (doc, _, _): (OwnerCustodyDoc, _, _) = read_strict_json_in(
        &cfg_dir,
        "owner-custody.json",
        &env.expected_uids,
        &[0o400],
        32_768,
        err_status,
    )?;
    check_expected_custody_doc(&doc, expected_doc, err_status)?;
    let expected_qref = expected_doc.map(|exp| exp.qualification_ref.as_str());
    validate_custody_binding(env, &doc, expected_qref, err_status)?;
    let core_uids = [core.uid];
    verify_custody_dsns(&cfg_dir, &doc, &core_uids, e_stat, err_status)?;
    let env_sha = verify_environment_json(&cfg_dir, env, &core_uids, &doc, err_status)?;
    Ok((doc, env_sha))
}

fn verify_environment_json(
    cfg_dir: &OwnedFd,
    env: &DeployEnv,
    core_uids: &[u32],
    doc: &OwnerCustodyDoc,
    err_status: DeployStatus,
) -> DRes<String> {
    let (env_map, _, env_sha): (BTreeMap<String, String>, _, _) = read_strict_json_in(
        cfg_dir,
        "environment.json",
        core_uids,
        &[0o400],
        16_384,
        err_status,
    )?;
    let ctrl_s = env.control_root.to_string_lossy();
    let dsn_paths_ok = CANONICAL_ROLE_SPECS.iter().all(|spec| {
        let exp = env.config_root.join(spec.dsn_leaf);
        env_map.get(spec.env_var).map(String::as_str) == Some(exp.to_string_lossy().as_ref())
    });
    let leaked = env_map
        .values()
        .any(|v| v.contains(&doc.admin_role) || v.contains("owner-custody"));
    let actual = (
        env_map.get("DW_DATABASE_CONFIG_MODE").map(String::as_str),
        env_map.get("DW_M1_RUN_CONTROL_ROOT").map(String::as_str),
        dsn_paths_ok,
        env_map.len(),
        leaked,
    );
    if actual != (Some("file"), Some(ctrl_s.as_ref()), true, 8, false) {
        return Err(DeployError::at(err_status, "environment_json_invalid"));
    }
    Ok(env_sha)
}
