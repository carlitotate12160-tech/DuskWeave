//! Bridge operator source/diff-map verification and original pinned-operator fresh reconcile.

use super::super::super::custody::{
    CustodyCtx, open_dir_nofollow, open_protected_file_in, stream_hash_file,
};
use super::super::super::descriptor::{ErrorStatus, MAX_MEMBER_BYTES};
use super::super::super::source::{OperatorPins, verify_operator_source};
use super::super::binding::PreparationReceipt;
use super::super::input::{DRes, DeployEnv, DeployError as E, PreparationIntent};
use super::super::process::{OperationBudget, run_command_window};
use super::super::reconcile::ReconcileSummary;
use super::evidence::BridgePins;
use std::path::Path;
use std::process::{Command, Stdio};

const GIT_BIN: &str = "/usr/bin/git";
const CHILD_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

pub(super) const ALLOWED_BRIDGE_DIFF: [&str; 27] = [
    "src/bin/dw-qualify/main.rs",
    "src/bin/dw-qualify/public_release.rs",
    "src/bin/dw-qualify/public_release/deployment.rs",
    "src/bin/dw-qualify/public_release/deployment/candidate_bridge.rs",
    "src/bin/dw-qualify/public_release/deployment/candidate_bridge/child.rs",
    "src/bin/dw-qualify/public_release/deployment/candidate_bridge/context.rs",
    "src/bin/dw-qualify/public_release/deployment/candidate_bridge/probe.rs",
    "src/bin/dw-qualify/public_release/deployment/candidate_bridge/evidence.rs",
    "src/bin/dw-qualify/public_release/deployment/candidate_bridge/verify.rs",
    "src/bin/dw-qualify/public_release/deployment/candidate_bridge/protocol.rs",
    "src/bin/dw-qualify/public_release/deployment/candidate_bridge/namespace.rs",
    "src/bin/dw-qualify/public_release/deployment/candidate_bridge/custody.rs",
    "src/bin/dw-qualify/public_release/deployment/process_io.rs",
    "tests/dw_qualify/candidate_bridge.rs",
    "tests/dw_qualify/candidate_bridge/context.rs",
    "tests/dw_qualify/candidate_bridge/context_child.rs",
    "tests/dw_qualify/candidate_bridge/fixture.rs",
    "tests/dw_qualify/candidate_bridge/namespace.rs",
    "tests/dw_qualify/candidate_bridge/probe.rs",
    "tests/dw_qualify/candidate_bridge/protocol.rs",
    "tests/dw_qualify/candidate_bridge/verify.rs",
    "tests/dw_qualify/candidate_bridge_cli.rs",
    "tests/dw_qualify/deployment.rs",
    "tests/dw_qualify/deployment_deadline.rs",
    "tests/dw_qualify/deployment_harness.rs",
    "tests/dw_qualify_cli.rs",
    "docs/ENGINEERING_STATE.md",
];

pub(super) fn expected_reconcile(
    i: &PreparationIntent,
    r: &PreparationReceipt,
    sha: &str,
) -> ReconcileSummary {
    ReconcileSummary {
        status: "CONSISTENT_UNAPPLIED".into(),
        qualification_ref: i.qualification_ref.clone(),
        preparation_sha256: sha.into(),
        candidate_manifest_sha256: r.candidate_manifest_sha256.clone(),
        candidate_sql_row_sha256: r.candidate_sql_row_sha256.clone(),
        backup_manifest_sha256: r.backup_manifest_sha256.clone(),
        image_digest: i.image_digest.clone(),
        database: i.database.clone(),
        role_prefix: i.role_prefix.clone(),
        admin_role: r.admin_role.clone(),
        current_qualified: false,
        native_qualification: "UNVERIFIED".into(),
        pilot_ready: false,
        applied_manifest: false,
        applied_sql_row: false,
    }
}

pub(super) fn validate_reconcile_json(
    raw: &[u8],
    i: &PreparationIntent,
    rec: &PreparationReceipt,
    sha: &str,
) -> DRes<ReconcileSummary> {
    let txt = std::str::from_utf8(raw).map_err(|_| E::refused("original_reconcile_non_utf8"))?;
    let got: serde_json::Value =
        serde_json::from_str(txt.trim()).map_err(|_| E::refused("original_reconcile_malformed"))?;
    let exp = expected_reconcile(i, rec, sha);
    let exp_v =
        serde_json::to_value(&exp).map_err(|_| E::refused("original_reconcile_malformed"))?;
    (got == exp_v)
        .then_some(exp)
        .ok_or_else(|| E::refused("original_reconcile_state_mismatch"))
}

pub(super) fn verify_bridge_diff_paths(diff_out: &[u8]) -> DRes<()> {
    if diff_out.is_empty() {
        return Ok(());
    }
    let body = diff_out
        .strip_suffix(b"\0")
        .ok_or_else(|| E::refused("bridge_git_diff_malformed"))?;
    for rec in body.split(|&b| b == 0) {
        let p = std::str::from_utf8(rec).map_err(|_| E::refused("bridge_git_diff_non_utf8"))?;
        if p.is_empty() || !ALLOWED_BRIDGE_DIFF.contains(&p) {
            return Err(E::refused(format!("bridge_source_drift:{p}")));
        }
    }
    Ok(())
}

fn run_git(root: &Path, args: &[&str], b: OperationBudget) -> DRes<Vec<u8>> {
    const ENVS: [(&str, &str); 6] = [
        ("PATH", "/usr/bin:/bin"),
        ("LC_ALL", "C"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_OPTIONAL_LOCKS", "0"),
    ];
    const CFGS: [&str; 6] = [
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.ignorestat=false",
    ];
    let mut cmd = Command::new(GIT_BIN);
    cmd.env_clear()
        .envs(ENVS)
        .args(CFGS)
        .arg("-C")
        .arg(root)
        .args(args);
    let out = run_command_window(cmd, Stdio::null(), b.command_window()?, "bridge_git")?;
    (out.code == Some(0))
        .then_some(out.stdout)
        .ok_or_else(|| E::refused("bridge_git_command_failed"))
}

pub(super) fn verify_bridge_identity(
    source_root: &Path,
    env: &DeployEnv,
    p: &BridgePins,
    i: &PreparationIntent,
    b: OperationBudget,
) -> DRes<()> {
    let pins = OperatorPins {
        operator_commit: &p.commit,
        operator_tree: &p.tree,
        operator_sha256: &p.sha256,
    };
    let (u, eu, s) = (&env.expected_uids, &env.operator_exe_uids, &env.stop_at);
    verify_operator_source(
        source_root,
        &pins,
        u,
        eu,
        s,
        Some(&i.build_source_commit),
        None,
    )?;
    let rev = format!("{}^{{tree}}", i.build_source_commit);
    let raw = run_git(source_root, &["rev-parse", &rev], b)?;
    let tree = std::str::from_utf8(&raw).map_err(|_| E::refused("bridge_base_tree_non_utf8"))?;
    if tree.trim() != i.build_source_tree {
        return Err(E::refused("bridge_base_tree_mismatch"));
    }
    let da = [
        "diff",
        "--no-renames",
        "--name-only",
        "-z",
        &i.build_source_commit,
        &p.commit,
    ];
    verify_bridge_diff_paths(&run_git(source_root, &da, b)?)
}

fn verify_orig_operator_bin(orig_bin: &Path, env: &DeployEnv, expected_sha256: &str) -> DRes<()> {
    let (Some(p), Some(l)) = (
        orig_bin.parent(),
        orig_bin.file_name().and_then(|n| n.to_str()),
    ) else {
        return Err(E::refused("orig_operator_path_invalid"));
    };
    let dir = open_dir_nofollow(p, &env.expected_uids, &env.stop_at)?;
    let ctx = CustodyCtx::new(&env.expected_uids, ErrorStatus::Refused);
    let m: &[u32] = &[0o555, 0o500, 0o755, 0o700];
    let mut pf = open_protected_file_in(&dir, l, ctx, Some(m), MAX_MEMBER_BYTES)?;
    if stream_hash_file(&mut pf, l, ctx, false)? != expected_sha256 {
        return Err(E::refused("orig_operator_sha256_mismatch"));
    }
    Ok(())
}

pub(super) fn run_orig_reconcile(
    orig_bin: &Path,
    env: &DeployEnv,
    i: &PreparationIntent,
    rec: &PreparationReceipt,
    sha: &str,
    b: OperationBudget,
) -> DRes<ReconcileSummary> {
    verify_orig_operator_bin(orig_bin, env, &i.operator_sha256)?;
    let args = [
        "public-release",
        "reconcile-deployment",
        "--operator-commit",
        &i.operator_commit,
        "--operator-tree",
        &i.operator_tree,
        "--operator-sha256",
        &i.operator_sha256,
        "--expected-preparation-sha256",
        sha,
    ];
    let mut cmd = Command::new(orig_bin);
    cmd.env_clear()
        .envs([("PATH", CHILD_PATH), ("LC_ALL", "C")])
        .args(args);
    let out = run_command_window(cmd, Stdio::null(), b.command_window()?, "orig_reconcile")?;
    if out.code != Some(0) {
        return Err(E::refused("original_reconcile_failed"));
    }
    validate_reconcile_json(&out.stdout, i, rec, sha)
}

#[cfg(test)]
#[path = "../../../../../../tests/dw_qualify/candidate_bridge/verify.rs"]
mod tests;
