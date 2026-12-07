//! Unit and root negative-orchestration tests for public-release deployment closure.

#[path = "deployment_catalog.rs"]
pub(super) mod deployment_catalog;
#[path = "deployment_cleanup.rs"]
mod deployment_cleanup;
#[path = "deployment_deadline.rs"]
mod deployment_deadline;
#[path = "deployment_effect_cleanup.rs"]
mod deployment_effect_cleanup;
#[path = "deployment_effect_postgres.rs"]
mod deployment_effect_postgres;
#[path = "deployment_files.rs"]
mod deployment_files;
#[path = "deployment_fixture.rs"]
mod deployment_fixture;
#[path = "deployment_git_fixture.rs"]
mod deployment_git_fixture;
#[path = "deployment_harness.rs"]
mod deployment_harness;
#[path = "deployment_host.rs"]
mod deployment_host;
#[path = "deployment_identity.rs"]
mod deployment_identity;
#[path = "deployment_image_fixture.rs"]
mod deployment_image_fixture;
#[path = "deployment_postgres.rs"]
mod deployment_postgres;
#[path = "deployment_privileges.rs"]
mod deployment_privileges;
#[path = "deployment_process.rs"]
mod deployment_process;
#[path = "deployment_reconcile.rs"]
mod deployment_reconcile;
#[path = "deployment_reconcile_fixture.rs"]
mod deployment_reconcile_fixture;
#[path = "deployment_resources.rs"]
mod deployment_resources;
#[path = "deployment_source.rs"]
mod deployment_source;
mod dev_deploy;
#[path = "dev_deploy_completion.rs"]
mod dev_deploy_completion;
#[path = "dev_deploy_database.rs"]
mod dev_deploy_database;
#[path = "dev_deploy_inspection.rs"]
mod dev_deploy_inspection;
#[path = "dev_deploy_publication.rs"]
mod dev_deploy_publication;

use super::super::descriptor::{BINARY_MEMBERS, PUBLIC_ROOT_MEMBER, sha256_hex};
use super::files::PhaseJournal;
use super::host::observe_host_sinks;
use super::input::{DeployEnv, DeployStatus, system_now_ms};
use super::process::OperationBudget;
use super::{run_prepare, test_hooks};
use deployment_fixture::TestWorkspace;
pub(super) use deployment_harness::run_as_root_with_witness;
use deployment_image_fixture::{build_and_load_oci_arm64_image, make_elf64_aarch64_bytes};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

fn snapshot_binary_hashes(bin_dir: &Path) -> BTreeMap<&'static str, String> {
    BINARY_MEMBERS
        .iter()
        .map(|&name| (name, sha256_hex(&fs::read(bin_dir.join(name)).unwrap())))
        .collect()
}

#[test]
fn prepare_refuses_wrong_euid_when_required() {
    if rustix::process::geteuid().as_raw() == 0 {
        return;
    }
    let env = DeployEnv::production();
    let err = super::input::check_root_euid(&env).unwrap_err();
    assert_eq!(err.status, DeployStatus::Refused);
    assert_eq!(err.reason, "root_euid_required");
}

#[test]
fn deployment_cli_dispatch_maps_all_status_exit_codes() {
    use super::input::DeployError;
    use std::process::ExitCode;
    assert_eq!(
        super::emit_deploy_error(&DeployError::refused("r")),
        ExitCode::from(2)
    );
    assert_eq!(
        super::emit_deploy_error(&DeployError::incomplete("i")),
        ExitCode::from(3)
    );
    assert_eq!(
        super::emit_deploy_error(&DeployError::unknown("u")),
        ExitCode::from(4)
    );
    assert_eq!(
        super::emit_deploy_error(&DeployError::blocked("b")),
        ExitCode::from(5)
    );
    let ws = TestWorkspace::create("cli_disp", false, false);
    test_hooks::set_env(Some(ws.deploy_env(false)));
    assert_eq!(super::run_prepare_cli(&[]), ExitCode::from(2));
    assert_eq!(super::run_reconcile_cli(&[]), ExitCode::from(2));
    assert_eq!(
        super::run_internal_probe_cli(&["--unexpected"]),
        ExitCode::from(2)
    );
    test_hooks::set_env(None);
}

#[test]
fn host_sinks_refuses_tampered_sudoers_without_visudo() {
    let ws = TestWorkspace::create("sudo", false, false);
    let env = ws.deploy_env(false);
    fs::set_permissions(&env.sudoers_path, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&env.sudoers_path, "nobody ALL=(root) NOPASSWD: ALL\n").unwrap();
    fs::set_permissions(&env.sudoers_path, fs::Permissions::from_mode(0o400)).unwrap();
    let err = observe_host_sinks(&env, OperationBudget::new()).unwrap_err();
    assert_eq!(err.status, DeployStatus::Refused);
    assert_eq!(err.reason, "sudoers_policy_mismatch");
}

#[test]
fn prepare_refuses_image_member_mismatch_before_mutating_host() {
    run_as_root_with_witness(
        module_path!(),
        "prepare_refuses_image_member_mismatch_before_mutating_host",
        || {
            let mut ws = TestWorkspace::create("imgbad", false, true);
            let mut wrong_cap = make_elf64_aarch64_bytes("wrong-capture-binary");
            wrong_cap[64] ^= 0xff;
            let exp_bytes = fs::read(ws.pkg_dir.join("dw-dns-exporter")).unwrap();
            let ca_bytes = fs::read(ws.pkg_dir.join(PUBLIC_ROOT_MEMBER)).unwrap();
            let mut bad_img =
                build_and_load_oci_arm64_image("badcap", &wrong_cap, &exp_bytes, &ca_bytes);
            let img_ref = bad_img.repo_tag.clone();
            let img_digest = bad_img.digest.clone();

            let mut desc: serde_json::Value = serde_json::from_str(
                &fs::read_to_string(ws.pkg_dir.join("release-descriptor.json")).unwrap(),
            )
            .unwrap();
            desc["image_ref"] = serde_json::json!(img_ref);
            desc["image_digest"] = serde_json::json!(img_digest);
            let mut dbytes = serde_json::to_vec_pretty(&desc).unwrap();
            dbytes.push(b'\n');
            ws.descriptor_sha256 = sha256_hex(&dbytes);
            ws.image_digest = img_digest;
            fs::set_permissions(
                ws.pkg_dir.join("release-descriptor.json"),
                fs::Permissions::from_mode(0o644),
            )
            .unwrap();
            fs::write(ws.pkg_dir.join("release-descriptor.json"), &dbytes).unwrap();
            fs::set_permissions(
                ws.pkg_dir.join("release-descriptor.json"),
                fs::Permissions::from_mode(0o444),
            )
            .unwrap();

            let env = ws.deploy_env(false);
            let now_ms = system_now_ms().unwrap();
            let old_hashes = snapshot_binary_hashes(&ws.install_bin_dir);
            let arg_s = ws.prepare_arg_strings(now_ms);
            let args: Vec<&str> = arg_s.iter().map(String::as_str).collect();
            let err = run_prepare(&args, &env).unwrap_err();
            assert_eq!(err.status, DeployStatus::Refused);
            assert_eq!(err.reason, "image_member_digest_mismatch:dw-dns-capture");
            assert!(
                ws.report_root.join("preparation-intent.json").exists(),
                "immutable intent must be persisted before inspection container effects"
            );
            let j: PhaseJournal = serde_json::from_str(
                &fs::read_to_string(ws.report_root.join("phase-journal.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(j.status, "INCOMPLETE");
            assert_eq!(
                j.reason.as_deref(),
                Some("image_member_digest_mismatch:dw-dns-capture")
            );
            assert!(!ws.config_root.exists());
            assert_eq!(snapshot_binary_hashes(&ws.install_bin_dir), old_hashes);
            bad_img
                .dispose_confirmed()
                .expect("bad image owned disposal confirmed");
        },
    );
}

#[test]
fn prepare_fault_before_and_after_first_replace_records_phase_journal() {
    run_as_root_with_witness(
        module_path!(),
        "prepare_fault_before_and_after_first_replace_records_phase_journal",
        || {
            // 1. Fault BEFORE first replace -> INCOMPLETE, all four binaries unchanged, no stale stage debris
            {
                let ws = TestWorkspace::create("flt1", true, true);
                let env = ws.deploy_env(false);
                let old_hashes = snapshot_binary_hashes(&ws.install_bin_dir);
                let now_ms = system_now_ms().unwrap();
                let arg_s = ws.prepare_arg_strings(now_ms);
                let args: Vec<&str> = arg_s.iter().map(String::as_str).collect();
                test_hooks::set_env(Some(env.clone()));
                test_hooks::set_fail_stage(Some("before_first_replace".to_owned()));
                let err = run_prepare(&args, &env).unwrap_err();
                test_hooks::set_fail_stage(None);
                test_hooks::set_env(None);
                assert_eq!(err.status, DeployStatus::Incomplete);
                assert_eq!(err.reason, "injected_fault:before_first_replace");
                assert_eq!(snapshot_binary_hashes(&ws.install_bin_dir), old_hashes);
                assert!(
                    !fs::read_dir(&ws.install_bin_dir)
                        .unwrap()
                        .flatten()
                        .any(|e| e.file_name().to_string_lossy().starts_with(".dw_stage_"))
                );
            }

            // 2. Fault AFTER first replace -> INCOMPLETE, PhaseJournal lists duskweave only, other 3 unchanged
            {
                let ws = TestWorkspace::create("flt2", true, true);
                let env = ws.deploy_env(false);
                let old_hashes = snapshot_binary_hashes(&ws.install_bin_dir);
                let cand_first_sha = sha256_hex(&fs::read(ws.pkg_dir.join("duskweave")).unwrap());
                let now_ms = system_now_ms().unwrap();
                let arg_s = ws.prepare_arg_strings(now_ms);
                let args: Vec<&str> = arg_s.iter().map(String::as_str).collect();
                test_hooks::set_env(Some(env.clone()));
                test_hooks::set_fail_stage(Some("after_first_replace".to_owned()));
                let err = run_prepare(&args, &env).unwrap_err();
                test_hooks::set_fail_stage(None);
                test_hooks::set_env(None);
                assert_eq!(err.status, DeployStatus::Incomplete);
                assert_eq!(err.reason, "injected_fault:after_first_replace");
                let after_hashes = snapshot_binary_hashes(&ws.install_bin_dir);
                assert_eq!(after_hashes["duskweave"], cand_first_sha);
                for name in &BINARY_MEMBERS[1..] {
                    assert_eq!(after_hashes[name], old_hashes[name]);
                }
                let j: PhaseJournal = serde_json::from_str(
                    &fs::read_to_string(ws.report_root.join("phase-journal.json")).unwrap(),
                )
                .unwrap();
                assert_eq!(j.status, "INCOMPLETE");
                assert_eq!(j.replaced_leaves, vec!["duskweave".to_owned()]);
                assert_eq!(
                    j.reason.as_deref(),
                    Some("injected_fault:after_first_replace")
                );
                assert!(
                    ws.report_root
                        .join("install-backup/backup-manifest.json")
                        .exists()
                );
                assert!(
                    !fs::read_dir(&ws.install_bin_dir)
                        .unwrap()
                        .flatten()
                        .any(|e| e.file_name().to_string_lossy().starts_with(".dw_stage_"))
                );
            }
        },
    );
}

#[test]
fn dev_deploy_unit_native_runners_and_sentinel_outputs() {
    use super::dev_deploy::{
        classify_sentinel_output_for_test, discover_verifier_selector,
        run_native_verifier_subprocess,
    };
    use super::process_io::SubprocessOut;
    use dev_deploy::helpers;

    let ws = TestWorkspace::create("dd_nat_run", false, false);
    let mock_ok = ws.root.join("mock_ok.sh");
    fs::write(&mock_ok, "#!/bin/sh\nif [ \"$1\" = \"--list\" ]; then\n  printf 'dev_host_native::dev_host_native_boundary_verifier: test\\n'\n  exit 0\nfi\nprintf 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured\\n'\n").unwrap();
    fs::set_permissions(&mock_ok, fs::Permissions::from_mode(0o500)).unwrap();
    assert_eq!(
        discover_verifier_selector(mock_ok.to_str().unwrap(), OperationBudget::new()).unwrap(),
        "dev_host_native::dev_host_native_boundary_verifier"
    );
    let mut nreq = helpers::sample_native_req(&ws.root);
    nreq.native_test_exe = mock_ok.to_string_lossy().into_owned();
    assert!(run_native_verifier_subprocess(&nreq, OperationBudget::new(), &|_| {}).is_ok());

    let fail_exec = ws.root.join("fail_exec.sh");
    fs::write(&fail_exec, "#!/bin/sh\nif [ \"$1\" = \"--list\" ]; then\n  printf 'dev_host_native::dev_host_native_boundary_verifier: test\\n'\n  exit 0\nfi\nexit 1\n").unwrap();
    fs::set_permissions(&fail_exec, fs::Permissions::from_mode(0o500)).unwrap();
    nreq.native_test_exe = fail_exec.to_string_lossy().into_owned();
    let e_ex = run_native_verifier_subprocess(&nreq, OperationBudget::new(), &|_| {}).unwrap_err();
    assert_eq!(e_ex.reason, "native_verifier_execution_failed");

    let fail_list = ws.root.join("fail_list.sh");
    fs::write(&fail_list, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(&fail_list, fs::Permissions::from_mode(0o500)).unwrap();
    let e_ls = discover_verifier_selector(fail_list.to_str().unwrap(), OperationBudget::new())
        .unwrap_err();
    assert_eq!(e_ls.reason, "native_test_list_failed");

    for out in [
        SubprocessOut {
            code: None,
            stdout: vec![],
            stderr_bytes: 0,
        },
        SubprocessOut {
            code: Some(1),
            stdout: b"bad".to_vec(),
            stderr_bytes: 0,
        },
    ] {
        assert!(classify_sentinel_output_for_test(&out).is_err());
    }
}

#[test]
fn dev_deploy_unit_native_timeout_stays_unknown() {
    use super::dev_deploy::run_native_verifier_subprocess;
    use dev_deploy::helpers;
    use std::time::Duration;

    let ws = TestWorkspace::create("dd_nat_to", false, false);
    let stall = ws.root.join("stall.sh");
    fs::write(&stall, "#!/bin/sh\nif [ \"$1\" = \"--list\" ]; then\n  printf 'dev_host_native::dev_host_native_boundary_verifier: test\n'\n  exit 0\nfi\nexec sleep 30\n").unwrap();
    fs::set_permissions(&stall, fs::Permissions::from_mode(0o500)).unwrap();
    let mut nreq = helpers::sample_native_req(&ws.root);
    nreq.native_test_exe = stall.to_string_lossy().into_owned();
    let budget = OperationBudget::with_caps(
        Duration::from_secs(10),
        Duration::from_secs(2),
        Duration::from_millis(500),
    );
    // A verifier killed at its deadline never confirmed disposal: unresolved, not a refusal.
    let err = run_native_verifier_subprocess(&nreq, budget, &|_| {}).unwrap_err();
    assert_eq!(
        (err.status, err.reason.as_str()),
        (DeployStatus::Unknown, "native_verifier_timeout")
    );
}
