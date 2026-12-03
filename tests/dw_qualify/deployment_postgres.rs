//! Root + Docker + PG0041 end-to-end positive closure, secret-sentinel, nobody isolation, and drift tests.

use super::super::super::descriptor::sha256_hex;
use super::super::binding::{CandidateSqlRow, PreparationReceipt, QualificationManifest};
use super::super::files::PhaseJournal;
use super::super::host_pg::qualify_pg_service;
use super::super::input::{DeployEnv, PreparationIntent, system_now_ms};
use super::super::process::OperationBudget;
use super::super::reconcile::run_reconcile;
use super::super::test_hooks;
use super::deployment_fixture::TestWorkspace;
use super::deployment_image_fixture::{forward_llvm_profile, reexec_root_or_run};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

#[derive(Serialize, Deserialize)]
struct ReconcileCtx {
    ws_root: PathBuf,
    report_root: PathBuf,
    config_root: PathBuf,
    install_bin_dir: PathBuf,
    active_manifest: PathBuf,
    lock_path: PathBuf,
    op_dir: PathBuf,
    op_exe: PathBuf,
    op_commit: String,
    op_tree: String,
    op_sha256: String,
    baseline_commit: String,
    database: String,
    role_prefix: String,
    pg_container: String,
    require_log_driver_none: bool,
    expected_preparation_sha256: String,
}

impl ReconcileCtx {
    fn to_env(&self) -> DeployEnv {
        let mut env = DeployEnv::production();
        env.stop_at = self.ws_root.clone();
        env.expected_uids = vec![0];
        env.operator_exe_uids = vec![0];
        env.operator_source_root = self.op_dir.clone();
        env.operator_baseline_commit = Some(self.baseline_commit.clone());
        env.operator_exe_override = Some(self.op_exe.clone());
        env.report_root = self.report_root.clone();
        env.config_root = self.config_root.clone();
        env.install_bin_dir = self.install_bin_dir.clone();
        env.active_manifest_path = self.active_manifest.clone();
        env.lock_path = self.lock_path.clone();
        env.core_uid_path = self.ws_root.join("srv/duskweave/.core-account-uid");
        env.sudoers_path = self.ws_root.join("sudoers");
        env.expected_sudoers =
            "nobody ALL=(root) NOPASSWD: /usr/local/libexec/duskweave/dw-boundary-launcher \"\"\n"
                .to_owned();
        env.verify_visudo = false;
        env.live_dns_owner_path = self.ws_root.join("etc/duskweave/m1/.live-dns-owner");
        env.control_root = self.ws_root.join("run/duskweave/m1");
        env.launcher_root = self.ws_root.join("run/duskweave/launcher");
        env.netns_dir = self.ws_root.join("run/netns");
        env.proc_root = self.ws_root.join("proc");
        env.passwd_path = self.ws_root.join("passwd");
        env.group_path = self.ws_root.join("group");
        env.core_account_name = "nobody".to_owned();
        env.pg_container = self.pg_container.clone();
        env.require_log_driver_none = self.require_log_driver_none;
        env.expected_pg_image = None;
        env.retained_dbs = Vec::new();
        env.allow_synthetic_bundle = true;
        env.require_root_euid = true;
        env.database = self.database.clone();
        env.role_prefix = self.role_prefix.clone();
        env
    }
}

fn run_fresh_reconcile_child(ctx_path: &Path, test_full_name: &str) {
    let exe = std::env::current_exe().expect("current test exe");
    let mut cmd = Command::new("/usr/bin/env");
    cmd.arg("-i");
    let path_val = std::env::var("PATH").unwrap_or_else(|_| {
        "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_owned()
    });
    cmd.arg(format!("PATH={path_val}"));
    cmd.arg("RUST_TEST_THREADS=1");
    cmd.arg(format!("TEST_PDC_RECONCILE_CTX={}", ctx_path.display()));
    forward_llvm_profile(&mut cmd, "reconcile");
    cmd.arg(&exe)
        .args(["--exact", test_full_name, "--nocapture"]);
    let out = cmd.output().expect("spawn fresh reconcile child");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "fresh reconcile child failed ({:?}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.status.code()
    );
    assert!(
        stdout.contains("\"CONSISTENT_UNAPPLIED\""),
        "child reconcile output missing CONSISTENT_UNAPPLIED:\n{stdout}"
    );
}

fn runuser_test(op: &str, path: &Path) -> bool {
    Command::new("/usr/sbin/runuser")
        .args(["-u", "nobody", "--", "/usr/bin/test", op])
        .arg(path)
        .status()
        .is_ok_and(|s| s.success())
}

fn run_psql_admin(container: &str, db: &str, sql: &str) -> String {
    let mut child = Command::new("docker")
        .args([
            "exec", "-i", container, "psql", "-X", "-A", "-t", "-U", "postgres", "-d", db,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn psql");
    child
        .stdin
        .as_mut()
        .expect("stdin")
        .write_all(sql.as_bytes())
        .expect("write sql");
    let out = child.wait_with_output().expect("wait psql");
    assert!(
        out.status.success(),
        "psql failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn check_core_isolation_and_sentinels(
    ws: &TestWorkspace,
    secrets: &[String],
    public_blobs: &[&str],
) {
    assert!(runuser_test("-r", &ws.config_root.join("environment.json")));
    for leaf in [
        "core.dsn",
        "broker.dsn",
        "cognition.dsn",
        "history.dsn",
        "terrain.dsn",
        "stop.dsn",
    ] {
        assert!(
            runuser_test("-r", &ws.config_root.join(leaf)),
            "nobody cannot read {leaf}"
        );
    }
    assert!(
        !runuser_test("-r", &ws.config_root.join("owner-custody.json")),
        "nobody read owner-custody"
    );
    assert!(
        !runuser_test("-w", &ws.config_root),
        "nobody can write config_root"
    );

    let env_txt =
        fs::read_to_string(ws.config_root.join("environment.json")).expect("read env json");
    let env_map: BTreeMap<String, String> = serde_json::from_str(&env_txt).expect("parse env json");
    assert_eq!(env_map.len(), 8);
    for v in env_map.values() {
        assert!(!v.contains("_admin"));
        assert!(!v.contains("owner-custody"));
    }
    for sec in secrets {
        assert!(!sec.is_empty());
        for blob in public_blobs {
            assert!(
                !blob.contains(sec),
                "secret leaked into non-custody artifact"
            );
        }
    }
}

fn collect_custody_secrets(custody_path: &Path) -> (Vec<String>, String) {
    let raw = fs::read_to_string(custody_path).expect("read custody");
    let doc: serde_json::Value = serde_json::from_str(&raw).expect("parse custody");
    let mut secrets = Vec::new();
    let admin_dsn = doc["admin_dsn"].as_str().expect("admin_dsn").to_owned();
    let admin_role = doc["admin_role"].as_str().expect("admin_role").to_owned();
    if let Some(pw) = admin_dsn
        .split(':')
        .nth(2)
        .and_then(|s| s.split('@').next())
    {
        secrets.push(pw.to_owned());
    }
    secrets.push(admin_dsn);
    if let Some(obj) = doc["logins"].as_object() {
        for entry in obj.values() {
            let dsn = entry["dsn"].as_str().expect("login dsn");
            if let Some(pw) = dsn.split(':').nth(2).and_then(|s| s.split('@').next()) {
                secrets.push(pw.to_owned());
            }
            secrets.push(dsn.to_owned());
        }
    }
    (secrets, admin_role)
}

#[test]
fn prepare_then_reconcile_end_to_end_root_docker_pg0041() {
    let test_name = concat!(
        module_path!(),
        "::prepare_then_reconcile_end_to_end_root_docker_pg0041"
    );
    if let Ok(ctx_path) = std::env::var("TEST_PDC_RECONCILE_CTX") {
        let raw = fs::read_to_string(&ctx_path).expect("read reconcile ctx");
        let ctx: ReconcileCtx = serde_json::from_str(&raw).expect("parse reconcile ctx");
        test_hooks::set_env(Some(ctx.to_env()));
        test_hooks::set_clocks(None, None);
        test_hooks::set_fail_stage(None);
        let args = [
            "reconcile-deployment",
            "--operator-commit",
            &ctx.op_commit,
            "--operator-tree",
            &ctx.op_tree,
            "--operator-sha256",
            &ctx.op_sha256,
            "--expected-preparation-sha256",
            &ctx.expected_preparation_sha256,
        ];
        let code = super::super::super::run(&args);
        test_hooks::set_env(None);
        assert_eq!(code, ExitCode::SUCCESS);
        return;
    }
    if !reexec_root_or_run(test_name) {
        return;
    }
    let (mut ws, baseline, _, _) = TestWorkspace::create("e2e", true);
    let now_ms = system_now_ms().expect("clock");
    let legacy_manifest = serde_json::json!({
        "qualification_ref": "99999999-9999-4999-8999-999999999999",
        "run_profile": "autonomous-dns-genai-live-v1",
        "purpose": "LIVE",
        "valid_from_ms": now_ms - 500_000,
        "valid_until_ms": now_ms - 10_000
    })
    .to_string();
    fs::write(&ws.active_manifest, &legacy_manifest).expect("write expired legacy");
    fs::set_permissions(&ws.active_manifest, fs::Permissions::from_mode(0o400))
        .expect("chmod legacy");
    let legacy_sha = sha256_hex(legacy_manifest.as_bytes());

    let env = ws.deploy_env(&baseline, false);
    if !env.require_log_driver_none {
        let mut strict_env = env.clone();
        strict_env.require_log_driver_none = true;
        assert_eq!(
            qualify_pg_service(&strict_env, OperationBudget::new())
                .unwrap_err()
                .reason,
            "pg_service_log_driver_unqualified"
        );
    }
    test_hooks::set_env(Some(env.clone()));
    test_hooks::set_clocks(None, None);
    test_hooks::set_fail_stage(None);

    let arg_strings = ws.prepare_arg_strings(now_ms);
    let mut dispatch_args = Vec::with_capacity(arg_strings.len() + 1);
    dispatch_args.push("prepare-deployment");
    dispatch_args.extend(arg_strings.iter().map(String::as_str));
    let prep_code = super::super::super::run(&dispatch_args);
    test_hooks::set_env(None);
    assert_eq!(
        prep_code,
        ExitCode::SUCCESS,
        "public_release::run prepare-deployment failed"
    );

    // Verify active manifest was never modified and backup preserves old assets
    let after_legacy = fs::read(&ws.active_manifest).expect("read preserved legacy");
    assert_eq!(sha256_hex(&after_legacy), legacy_sha);
    let bak_mfst =
        fs::read(ws.report_root.join("install-backup/deployment.json.bak")).expect("read bak mfst");
    assert_eq!(sha256_hex(&bak_mfst), legacy_sha);

    // Read generated artifacts & verify unapplied / zero-row PG state + secret sentinels
    let intent_raw = fs::read(ws.report_root.join("preparation-intent.json")).unwrap();
    let intent_sha = sha256_hex(&intent_raw);
    let intent_txt = String::from_utf8(intent_raw).unwrap();
    let receipt_txt = fs::read_to_string(ws.report_root.join("preparation-receipt.json")).unwrap();
    let journal_txt = fs::read_to_string(ws.report_root.join("phase-journal.json")).unwrap();
    let cand_m_txt = fs::read_to_string(ws.report_root.join("candidate-manifest.json")).unwrap();
    let cand_row_txt = fs::read_to_string(ws.report_root.join("candidate-sql-row.json")).unwrap();
    let env_txt = fs::read_to_string(ws.config_root.join("environment.json")).unwrap();

    let _intent: PreparationIntent = serde_json::from_str(&intent_txt).unwrap();
    let receipt: PreparationReceipt = serde_json::from_str(&receipt_txt).unwrap();
    let journal: PhaseJournal = serde_json::from_str(&journal_txt).unwrap();
    let cand_m: QualificationManifest = serde_json::from_str(&cand_m_txt).unwrap();
    let cand_row: CandidateSqlRow = serde_json::from_str(&cand_row_txt).unwrap();
    assert_eq!(receipt.status, "PREPARED_UNAPPLIED");
    assert!(!receipt.current_qualified);
    assert_eq!(receipt.native_qualification, "UNVERIFIED");
    assert!(!receipt.pilot_ready);
    assert!(!receipt.applied_manifest);
    assert!(!receipt.applied_sql_row);
    assert_eq!(receipt.intent_sha256, intent_sha);
    assert_eq!(journal.status, "PREPARED_UNAPPLIED");
    assert_eq!(cand_row.manifest_sha256, receipt.candidate_manifest_sha256);
    assert_eq!(cand_m.purpose, "LIVE");
    assert!(cand_m_txt.len() <= 16_384);
    assert_eq!(receipt.probed_roles.len(), 7);

    let (secrets, _admin_role) =
        collect_custody_secrets(&ws.config_root.join("owner-custody.json"));
    check_core_isolation_and_sentinels(
        &ws,
        &secrets,
        &[
            &intent_txt,
            &receipt_txt,
            &journal_txt,
            &cand_m_txt,
            &cand_row_txt,
            &env_txt,
        ],
    );

    let live_q_cnt = run_psql_admin(
        &ws.pg_container,
        &env.database,
        "SELECT count(*) FROM execution.live_qualifications;",
    );
    assert_eq!(live_q_cnt, "0");

    // Reconcile from a fresh child invocation of this root test binary via public_release::run
    let ctx_path = ws.root.join("reconcile-ctx.json");
    let ctx = ReconcileCtx {
        ws_root: ws.root.clone(),
        report_root: ws.report_root.clone(),
        config_root: ws.config_root.clone(),
        install_bin_dir: ws.install_bin_dir.clone(),
        active_manifest: ws.active_manifest.clone(),
        lock_path: ws.lock_path.clone(),
        op_dir: ws.op_dir.clone(),
        op_exe: ws.op_exe.clone(),
        op_commit: ws.op_commit.clone(),
        op_tree: ws.op_tree.clone(),
        op_sha256: ws.op_sha256.clone(),
        baseline_commit: baseline,
        database: env.database.clone(),
        role_prefix: env.role_prefix.clone(),
        pg_container: env.pg_container.clone(),
        require_log_driver_none: env.require_log_driver_none,
        expected_preparation_sha256: intent_sha.clone(),
    };
    fs::write(&ctx_path, serde_json::to_vec(&ctx).unwrap()).unwrap();
    fs::set_permissions(&ctx_path, fs::Permissions::from_mode(0o400)).unwrap();
    run_fresh_reconcile_child(&ctx_path, test_name);

    // Also run direct negative drift checks cleanly via run_reconcile
    let rec_args_str = vec![
        "--operator-commit".to_owned(),
        ws.op_commit.clone(),
        "--operator-tree".to_owned(),
        ws.op_tree.clone(),
        "--operator-sha256".to_owned(),
        ws.op_sha256.clone(),
        "--expected-preparation-sha256".to_owned(),
        intent_sha,
    ];
    let rec_args: Vec<&str> = rec_args_str.iter().map(String::as_str).collect();
    let rec = run_reconcile(&rec_args, &env).expect("reconcile succeeds");
    assert_eq!(rec.status, "CONSISTENT_UNAPPLIED");
    assert!(!rec.current_qualified);
    assert_eq!(rec.native_qualification, "UNVERIFIED");
    assert!(!rec.pilot_ready);
    assert_eq!(receipt.probed_roles.len(), 7);

    // Drift negative checks against the prepared unapplied state:
    // 1. Mismatched preparation sha256 -> REFUSED
    let mut bad_rec = rec_args_str.clone();
    bad_rec[7] = "0".repeat(64);
    let bad_refs: Vec<&str> = bad_rec.iter().map(String::as_str).collect();
    assert_eq!(
        run_reconcile(&bad_refs, &env).unwrap_err().reason,
        "preparation_sha256_mismatch"
    );

    // 2. Expired window clock -> BLOCKED
    test_hooks::set_clocks(Some(cand_m.valid_until_ms + 1), None);
    let exp_err = run_reconcile(&rec_args, &env).unwrap_err();
    assert_eq!(exp_err.status.as_str(), "BLOCKED");
    test_hooks::set_clocks(None, None);

    // 3. Granting PUBLIC execute on a private function -> REFUSED
    run_psql_admin(
        &ws.pg_container,
        &env.database,
        "GRANT EXECUTE ON FUNCTION execution.private_live_https_result_shape(jsonb, jsonb, text, bigint) TO PUBLIC;",
    );
    let acl_err = run_reconcile(&rec_args, &env).unwrap_err();
    assert_eq!(acl_err.status.as_str(), "REFUSED");
    assert!(acl_err.reason.starts_with("proc_public_execute_exposed:"));

    // 4. Revoke PUBLIC execute and verify active manifest tampering fails closed
    run_psql_admin(
        &ws.pg_container,
        &env.database,
        "REVOKE EXECUTE ON FUNCTION execution.private_live_https_result_shape(jsonb, jsonb, text, bigint) FROM PUBLIC;",
    );
    fs::set_permissions(&ws.active_manifest, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&ws.active_manifest, b"{}\n").unwrap();
    fs::set_permissions(&ws.active_manifest, fs::Permissions::from_mode(0o400)).unwrap();
    assert_eq!(
        run_reconcile(&rec_args, &env).unwrap_err().reason,
        "active_manifest_modified"
    );

    // 5. Removing operation lock fails reconcile
    let _ = fs::remove_file(&env.lock_path);
    assert_eq!(
        run_reconcile(&rec_args, &env).unwrap_err().reason,
        "operation_lock_missing"
    );
}
