//! Fault-boundary, terminal-journal, receipt-hash, config-byte-drift, and zero-write reconcile tests.

use super::super::super::descriptor::{BINARY_MEMBERS, sha256_hex};
use super::super::binding::PreparationReceipt;
use super::super::files::PhaseJournal;
use super::super::image::verify_image_via_inspection_container;
use super::super::input::{
    DeployEnv, DeployStatus, PreparationIntent, system_now_ms, validate_window_bounds,
};
use super::super::prepare::run_prepare_with_budget;
use super::super::process::OperationBudget;
use super::super::provision_custody::OwnerCustodyDoc;
use super::super::reconcile::run_reconcile;
use super::super::{run_prepare, test_hooks};
use super::deployment_fixture::TestWorkspace;
use super::deployment_harness::{canonical_test_name, run_as_root_with_witness};
use super::deployment_reconcile_fixture::{
    ExpectedReconcileOutcome, ReconcileCtx, maybe_run_reconcile_child, run_fresh_reconcile,
};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

struct TerminalFaultGuard;

impl Drop for TerminalFaultGuard {
    fn drop(&mut self) {
        test_hooks::set_terminal_hook(None);
        test_hooks::set_unknown_fail_stage(None);
    }
}

fn snapshot_tree_digests(root: &Path, out: &mut BTreeMap<String, (u64, u32, String)>) {
    let rd = fs::read_dir(root).unwrap_or_else(|e| panic!("read_dir {}: {e}", root.display()));
    for ent in rd {
        let ent = ent.unwrap_or_else(|e| panic!("dir_entry {}: {e}", root.display()));
        let p = ent.path();
        let rel = p.to_string_lossy().into_owned();
        let meta = fs::symlink_metadata(&p)
            .unwrap_or_else(|e| panic!("symlink_metadata {}: {e}", p.display()));
        let mode = meta.permissions().mode();
        if meta.is_dir() {
            out.insert(rel, (0, mode, "dir".to_owned()));
            snapshot_tree_digests(&p, out);
        } else if meta.is_file() {
            let bytes = fs::read(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
            out.insert(rel, (bytes.len() as u64, mode, sha256_hex(&bytes)));
        } else if meta.file_type().is_symlink() {
            let target =
                fs::read_link(&p).unwrap_or_else(|e| panic!("read_link {}: {e}", p.display()));
            out.insert(rel, (0, mode, format!("symlink:{}", target.display())));
        } else {
            out.insert(rel, (meta.len(), mode, "other".to_owned()));
        }
    }
}

fn docker_container_names() -> Vec<String> {
    let out = Command::new("/usr/bin/docker")
        .args(["ps", "-a", "--format", "{{.Names}}"])
        .output()
        .expect("docker ps");
    assert!(out.status.success());
    let mut names: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    names.sort();
    names
}

#[test]
fn install_post_rename_journal_and_stage_sync_faults_preserve_exact_custody() {
    run_as_root_with_witness(
        module_path!(),
        "install_post_rename_journal_and_stage_sync_faults_preserve_exact_custody",
        || {
            // 1. Fault at stage sync -> all 4 unpublished stage files cleaned up, zero binaries replaced
            {
                let ws = TestWorkspace::create("stgsync", true, true);
                let env = ws.deploy_env(false);
                let now_ms = system_now_ms().unwrap();
                let arg_s = ws.prepare_arg_strings(now_ms);
                let args: Vec<&str> = arg_s.iter().map(String::as_str).collect();
                test_hooks::set_fail_stage(Some("after_stage_sync".to_owned()));
                let err = run_prepare(&args, &env).unwrap_err();
                test_hooks::set_fail_stage(None);
                assert_eq!(err.status, DeployStatus::Incomplete);
                assert_eq!(err.reason, "injected_fault:after_stage_sync");
                assert!(
                    !fs::read_dir(&ws.install_bin_dir)
                        .unwrap()
                        .flatten()
                        .any(|e| e.file_name().to_string_lossy().starts_with(".dw_stage_"))
                );
            }

            // 2. Fault AFTER rename BEFORE post-rename verify -> duskweave IS recorded in phase-journal.json
            {
                let ws = TestWorkspace::create("postren", true, true);
                let env = ws.deploy_env(false);
                let cand_sha = sha256_hex(&fs::read(ws.pkg_dir.join("duskweave")).unwrap());
                let now_ms = system_now_ms().unwrap();
                let arg_s = ws.prepare_arg_strings(now_ms);
                let args: Vec<&str> = arg_s.iter().map(String::as_str).collect();
                test_hooks::set_fail_stage(Some("after_rename_before_verify".to_owned()));
                let err = run_prepare(&args, &env).unwrap_err();
                test_hooks::set_fail_stage(None);
                assert_eq!(err.status, DeployStatus::Incomplete);
                assert_eq!(err.reason, "injected_fault:after_rename_before_verify");
                assert_eq!(
                    sha256_hex(&fs::read(ws.install_bin_dir.join("duskweave")).unwrap()),
                    cand_sha
                );
                let j: PhaseJournal = serde_json::from_str(
                    &fs::read_to_string(ws.report_root.join("phase-journal.json")).unwrap(),
                )
                .unwrap();
                assert_eq!(j.replaced_leaves, vec!["duskweave".to_owned()]);
                assert!(
                    !fs::read_dir(&ws.install_bin_dir)
                        .unwrap()
                        .flatten()
                        .any(|e| e.file_name().to_string_lossy().starts_with(".dw_stage_"))
                );
            }

            // 3. Journal publication failure after rename -> explicit UNKNOWN unresolved custody
            {
                let ws = TestWorkspace::create("jfail", true, true);
                let env = ws.deploy_env(false);
                let now_ms = system_now_ms().unwrap();
                let arg_s = ws.prepare_arg_strings(now_ms);
                let args: Vec<&str> = arg_s.iter().map(String::as_str).collect();
                test_hooks::set_fail_stage(Some("publish_install_journal".to_owned()));
                let err = run_prepare(&args, &env).unwrap_err();
                test_hooks::set_fail_stage(None);
                assert_eq!(err.status, DeployStatus::Unknown);
                assert!(err.reason.starts_with("phase_journal_custody_unresolved:"));
            }

            // 4. Image cleanup with reserved budget still disposes container even when verify fails
            {
                let ws = TestWorkspace::create("imgclean", true, true);
                let env = ws.deploy_env(false);
                let desc: super::super::super::descriptor::PublicReleaseDescriptor =
                    serde_json::from_str(
                        &fs::read_to_string(ws.pkg_dir.join("release-descriptor.json")).unwrap(),
                    )
                    .unwrap();
                let before_ctrs = docker_container_names();
                test_hooks::set_fail_stage(Some("image_verify_after_create".to_owned()));
                let budget = OperationBudget::with_caps(
                    Duration::from_secs(12),
                    Duration::from_secs(6),
                    Duration::from_secs(1),
                );
                let err = verify_image_via_inspection_container(
                    &env,
                    &desc,
                    "33333333-3333-4333-8333-333333333333",
                    budget,
                )
                .unwrap_err();
                test_hooks::set_fail_stage(None);
                assert_eq!(err.reason, "injected_fault:image_verify_after_create");
                assert_eq!(
                    docker_container_names(),
                    before_ctrs,
                    "inspection container must be disposed under reserved cleanup budget"
                );
                test_hooks::set_fail_stage(Some("image_cleanup".to_owned()));
                let clean_err = verify_image_via_inspection_container(
                    &env,
                    &desc,
                    "44444444-4444-4444-8444-444444444444",
                    OperationBudget::new(),
                )
                .unwrap_err();
                test_hooks::set_fail_stage(None);
                assert_eq!(clean_err.status, DeployStatus::Unknown);
                assert_eq!(clean_err.reason, "image_container_disposal_unresolved");
            }
        },
    );
}

#[test]
fn reconcile_zero_write_and_drift_on_terminal_journal_receipt_hashes_and_env_bytes() {
    run_as_root_with_witness(
        module_path!(),
        "reconcile_zero_write_and_drift_on_terminal_journal_receipt_hashes_and_env_bytes",
        || {
            // 1. Receipt written but terminal journal publication fails -> UNKNOWN, reconcile refuses!
            {
                let ws = TestWorkspace::create("termfail", true, true);
                let env = ws.deploy_env(false);
                let now_ms = system_now_ms().unwrap();
                let arg_s = ws.prepare_arg_strings(now_ms);
                let args: Vec<&str> = arg_s.iter().map(String::as_str).collect();
                test_hooks::set_fail_stage(Some("publish_terminal_journal".to_owned()));
                let err = run_prepare(&args, &env).unwrap_err();
                test_hooks::set_fail_stage(None);
                assert_eq!(err.status, DeployStatus::Unknown);
                assert!(err.reason.starts_with("terminal_phase_journal_unresolved:"));
                assert!(ws.report_root.join("preparation-receipt.json").exists());
                let intent_sha =
                    sha256_hex(&fs::read(ws.report_root.join("preparation-intent.json")).unwrap());
                let rec_args = [
                    "--operator-commit",
                    &ws.op_commit,
                    "--operator-tree",
                    &ws.op_tree,
                    "--operator-sha256",
                    &ws.op_sha256,
                    "--expected-preparation-sha256",
                    &intent_sha,
                ];
                let r_err = run_reconcile(&rec_args, &env).unwrap_err();
                assert_eq!(r_err.status, DeployStatus::Refused);
                assert_eq!(r_err.reason, "reconcile_terminal_journal_invalid");
            }

            // 2. Clean prepare -> zero-write reconcile -> drift tests on receipt installed_hashes & environment.json bytes
            let ws = TestWorkspace::create("recdrift", true, true);
            let env = ws.deploy_env(false);
            let now_ms = system_now_ms().unwrap();
            let arg_s = ws.prepare_arg_strings(now_ms);
            let args: Vec<&str> = arg_s.iter().map(String::as_str).collect();
            let prep = run_prepare(&args, &env).expect("prepare succeeds");
            let rec_args = [
                "--operator-commit",
                &ws.op_commit,
                "--operator-tree",
                &ws.op_tree,
                "--operator-sha256",
                &ws.op_sha256,
                "--expected-preparation-sha256",
                &prep.intent_sha256,
            ];

            // Zero-write proof across entire workspace (including .git/index, run/duskweave scratch, config, report) & Docker
            let mut before_tree = BTreeMap::new();
            snapshot_tree_digests(&ws.root, &mut before_tree);
            let before_ctrs = docker_container_names();
            let rec = run_reconcile(&rec_args, &env).expect("reconcile succeeds");
            assert_eq!(rec.status, "CONSISTENT_UNAPPLIED");
            let mut after_tree = BTreeMap::new();
            snapshot_tree_digests(&ws.root, &mut after_tree);
            assert_eq!(
                before_tree, after_tree,
                "reconcile must perform zero writes"
            );
            assert_eq!(
                before_ctrs,
                docker_container_names(),
                "reconcile creates zero containers"
            );

            // 2a. Whitespace-only byte drift in environment.json (same parsed JSON!) -> REFUSED
            let env_path = ws.config_root.join("environment.json");
            let orig_env_bytes = fs::read(&env_path).unwrap();
            let mut drifted_env = orig_env_bytes.clone();
            drifted_env.push(b'\n');
            fs::set_permissions(&env_path, fs::Permissions::from_mode(0o600)).unwrap();
            fs::write(&env_path, &drifted_env).unwrap();
            fs::set_permissions(&env_path, fs::Permissions::from_mode(0o400)).unwrap();
            let env_err = run_reconcile(&rec_args, &env).unwrap_err();
            assert_eq!(env_err.status, DeployStatus::Refused);
            assert_eq!(env_err.reason, "reconcile_environment_sha256_mismatch");
            // Restore and verify clean reconcile again
            fs::set_permissions(&env_path, fs::Permissions::from_mode(0o600)).unwrap();
            fs::write(&env_path, &orig_env_bytes).unwrap();
            fs::set_permissions(&env_path, fs::Permissions::from_mode(0o400)).unwrap();
            run_reconcile(&rec_args, &env).expect("reconcile passes after env restore");

            // 2b. Modified receipt.installed_hashes -> REFUSED
            let rcpt_path = ws.report_root.join("preparation-receipt.json");
            let orig_rcpt = fs::read(&rcpt_path).unwrap();
            let mut parsed: PreparationReceipt = serde_json::from_slice(&orig_rcpt).unwrap();
            parsed
                .installed_hashes
                .insert(BINARY_MEMBERS[0].to_owned(), "f".repeat(64));
            let mut bad_rcpt = serde_json::to_vec_pretty(&parsed).unwrap();
            bad_rcpt.push(b'\n');
            fs::set_permissions(&rcpt_path, fs::Permissions::from_mode(0o600)).unwrap();
            fs::write(&rcpt_path, &bad_rcpt).unwrap();
            fs::set_permissions(&rcpt_path, fs::Permissions::from_mode(0o400)).unwrap();
            let h_err = run_reconcile(&rec_args, &env).unwrap_err();
            assert_eq!(h_err.status, DeployStatus::Refused);
            assert_eq!(h_err.reason, "reconcile_installed_hashes_mismatch");
        },
    );
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> T {
    let raw = fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    serde_json::from_slice(&raw).unwrap_or_else(|e| panic!("json {}: {e}", path.display()))
}

fn assert_retained_artifacts_and_custody(
    ws: &TestWorkspace,
    budget: OperationBudget,
    orig_custody: Option<&[u8]>,
    orig_active: Option<&[u8]>,
) -> PreparationReceipt {
    budget
        .check_remaining()
        .expect("original OperationBudget live");
    let intent: PreparationIntent = read_json(&ws.report_root.join("preparation-intent.json"));
    let now = system_now_ms().unwrap();
    validate_window_bounds(intent.valid_from_ms, intent.valid_until_ms, now)
        .expect("validity window live");
    let receipt: PreparationReceipt = read_json(&ws.report_root.join("preparation-receipt.json"));
    assert!(!receipt.current_qualified && !receipt.pilot_ready);
    assert!(!receipt.applied_manifest && !receipt.applied_sql_row);
    assert_eq!(receipt.native_qualification, "UNVERIFIED");
    assert!(ws.report_root.join("candidate-manifest.json").is_file());
    assert!(ws.report_root.join("candidate-sql-row.json").is_file());
    let custody_raw = fs::read(ws.config_root.join("owner-custody.json")).unwrap();
    if let Some(expected) = orig_custody {
        assert_eq!(custody_raw.as_slice(), expected);
    }
    let custody: OwnerCustodyDoc = serde_json::from_slice(&custody_raw).unwrap();
    assert_eq!(custody.qualification_ref, receipt.qualification_ref);
    assert_eq!(custody.database, receipt.database);
    assert_eq!(custody.role_prefix, receipt.role_prefix);
    assert_eq!(custody.admin_role, receipt.admin_role);
    let env_bytes = fs::read(ws.config_root.join("environment.json")).unwrap();
    assert_eq!(sha256_hex(&env_bytes), receipt.environment_sha256);
    assert_eq!(fs::read(&ws.active_manifest).ok().as_deref(), orig_active);
    receipt
}

fn run_fresh_reconcile_zero_writes(
    fn_name: &str,
    label: &str,
    ws: &TestWorkspace,
    env: &DeployEnv,
    intent_sha: String,
    expected: ExpectedReconcileOutcome<'_>,
) {
    let ctx = ReconcileCtx::from_workspace(ws, env, intent_sha);
    let mut before = BTreeMap::new();
    snapshot_tree_digests(&ws.root, &mut before);
    let before_ctrs = docker_container_names();
    let json = run_fresh_reconcile(module_path!(), fn_name, label, &ctx, expected);
    if ctx.expected_exit_code != 0 {
        assert_ne!(json["status"], "CONSISTENT_UNAPPLIED");
    }
    let mut after = BTreeMap::new();
    snapshot_tree_digests(&ws.root, &mut after);
    assert_eq!(after, before, "reconcile must perform zero writes");
    assert_eq!(docker_container_names(), before_ctrs);
}

fn run_terminal_fault_prepare(
    tag: &str,
    pre_stage: Option<&str>,
    arm_in_hook: &[&'static str],
    use_hook: bool,
    expected_reason: &str,
) -> (TestWorkspace, DeployEnv, PreparationReceipt) {
    let ws = TestWorkspace::create(tag, true, true);
    let env = ws.deploy_env(false);
    let arg_s = ws.prepare_arg_strings(system_now_ms().unwrap());
    let args: Vec<&str> = arg_s.iter().map(String::as_str).collect();
    let active = fs::read(&ws.active_manifest).ok();
    let custody_snap = std::rc::Rc::new(std::cell::RefCell::new(None));
    let budget = OperationBudget::with_caps(
        Duration::from_secs(120),
        Duration::from_secs(60),
        Duration::from_secs(1),
    );
    let err = {
        let _guard = TerminalFaultGuard;
        if let Some(stage) = pre_stage {
            test_hooks::set_unknown_fail_stage(Some(stage.to_owned()));
        }
        if use_hook {
            let captured = custody_snap.clone();
            let custody_path = ws.config_root.join("owner-custody.json");
            let journal_path = ws.report_root.join("phase-journal.json");
            let hook_stages: Vec<&'static str> = arm_in_hook.to_vec();
            test_hooks::set_terminal_hook(Some(Box::new(move |original| {
                original.check_remaining().expect("live budget at hook");
                let j: PhaseJournal = read_json(&journal_path);
                assert_eq!(j.status, "PREPARED_UNAPPLIED");
                *captured.borrow_mut() = Some(fs::read(&custody_path).unwrap());
                for stage in hook_stages {
                    test_hooks::set_unknown_fail_stage(Some(stage.to_owned()));
                }
            })));
        }
        run_prepare_with_budget(&args, &env, budget).unwrap_err()
    };
    assert_eq!(err.status, DeployStatus::Unknown);
    assert_eq!(err.reason, expected_reason);
    let orig_custody = custody_snap.borrow();
    let receipt = assert_retained_artifacts_and_custody(
        &ws,
        budget,
        orig_custody.as_deref(),
        active.as_deref(),
    );
    (ws, env, receipt)
}

#[test]
fn terminal_sync_and_post_rename_faults_record_unknown_and_fresh_reconcile_refuses() {
    let name = "terminal_sync_and_post_rename_faults_record_unknown_and_fresh_reconcile_refuses";
    let exact = canonical_test_name(module_path!(), name);
    if maybe_run_reconcile_child(&exact) {
        return;
    }
    run_as_root_with_witness(module_path!(), name, || {
        // 1. Retained normal control: clean prepare -> fresh-process CONSISTENT_UNAPPLIED.
        let control = TestWorkspace::create("sync_ctrl", true, true);
        let ctrl_env = control.deploy_env(false);
        let ctrl_args_s = control.prepare_arg_strings(system_now_ms().unwrap());
        let ctrl_args: Vec<&str> = ctrl_args_s.iter().map(String::as_str).collect();
        let prep = run_prepare(&ctrl_args, &ctrl_env).expect("clean prepare control");
        run_fresh_reconcile_zero_writes(
            name,
            "sync_control",
            &control,
            &ctrl_env,
            prep.intent_sha256,
            ExpectedReconcileOutcome::ConsistentUnapplied,
        );
        drop(control);

        // 2-3. Both post-publication boundaries record UNKNOWN and fresh reconcile refuses with zero writes.
        for (label, tag, stage, use_hook, expected) in [
            (
                "reportsync_refuse",
                "reportsync",
                "terminal_report_sync_fault",
                true,
                "injected_fault:terminal_report_sync_fault",
            ),
            (
                "postren_sync_refuse",
                "postren_sync",
                "terminal_journal_post_rename_sync_fault",
                false,
                "terminal_phase_journal_unresolved:injected_fault:terminal_journal_post_rename_sync_fault",
            ),
        ] {
            let (ws, env, receipt) =
                run_terminal_fault_prepare(tag, Some(stage), &[], use_hook, expected);
            let j: PhaseJournal = read_json(&ws.report_root.join("phase-journal.json"));
            assert_eq!(j.status, "UNKNOWN");
            assert_eq!(j.phase, "receipt_written_unsealed");
            assert_eq!(j.reason.as_deref(), Some(expected));
            assert_eq!(j.qualification_ref, receipt.qualification_ref);
            assert_eq!(j.replaced_leaves, receipt.replaced_leaves);
            assert!(j.database_custody_written);
            let intent_sha =
                sha256_hex(&fs::read(ws.report_root.join("preparation-intent.json")).unwrap());
            run_fresh_reconcile_zero_writes(
                name,
                label,
                &ws,
                &env,
                intent_sha,
                ExpectedReconcileOutcome::Error {
                    status: DeployStatus::Refused,
                    reason: "reconcile_terminal_journal_invalid",
                },
            );
        }

        // 4. Failure publication also fails -> explicit unresolved UNKNOWN, preserved artifacts/custody.
        let exp = "terminal_journal_incomplete_disposition_unresolved:injected_fault:terminal_report_sync_fault";
        let (ws, _, receipt) = run_terminal_fault_prepare(
            "failfail",
            None,
            &["terminal_report_sync_fault", "phase_journal_rename_fault"],
            true,
            exp,
        );
        assert!(!fs::read_dir(&ws.report_root).unwrap().flatten().any(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(".phase-journal.stage.")
        }));
        let retained: PhaseJournal = read_json(&ws.report_root.join("phase-journal.json"));
        assert_eq!(retained.status, "PREPARED_UNAPPLIED");
        assert_eq!(retained.qualification_ref, receipt.qualification_ref);
    });
}
