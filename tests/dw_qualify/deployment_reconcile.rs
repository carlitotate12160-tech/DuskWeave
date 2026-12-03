//! Fault-boundary, terminal-journal, receipt-hash, config-byte-drift, and zero-write reconcile tests.

use super::super::super::descriptor::{BINARY_MEMBERS, sha256_hex};
use super::super::binding::PreparationReceipt;
use super::super::files::PhaseJournal;
use super::super::image::verify_image_via_inspection_container;
use super::super::input::{DeployStatus, system_now_ms};
use super::super::process::OperationBudget;
use super::super::reconcile::run_reconcile;
use super::super::{run_prepare, test_hooks};
use super::deployment_fixture::TestWorkspace;
use super::deployment_harness::run_as_root_with_witness;
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

fn snapshot_tree_digests(root: &Path, out: &mut BTreeMap<String, (u64, String)>) {
    let Ok(rd) = fs::read_dir(root) else {
        return;
    };
    for ent in rd.flatten() {
        let p = ent.path();
        let rel = p.to_string_lossy().into_owned();
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.is_dir() {
            out.insert(rel, (0, "dir".to_owned()));
            snapshot_tree_digests(&p, out);
        } else if meta.is_file() {
            let bytes = fs::read(&p).unwrap_or_default();
            out.insert(rel, (bytes.len() as u64, sha256_hex(&bytes)));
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
