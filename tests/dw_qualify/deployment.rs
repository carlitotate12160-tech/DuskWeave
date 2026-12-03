//! Unit and root negative-orchestration tests for public-release deployment closure.

#[path = "deployment_files.rs"]
mod deployment_files;
#[path = "deployment_fixture.rs"]
mod deployment_fixture;
#[path = "deployment_image_fixture.rs"]
mod deployment_image_fixture;
#[path = "deployment_postgres.rs"]
mod deployment_postgres;
#[path = "deployment_process.rs"]
mod deployment_process;

use super::super::descriptor::{PUBLIC_ROOT_MEMBER, sha256_hex};
use super::files::PhaseJournal;
use super::host::observe_host_sinks;
use super::input::{DeployEnv, DeployStatus, system_now_ms};
use super::process::OperationBudget;
use super::{run_prepare, test_hooks};
use deployment_fixture::TestWorkspace;
use deployment_image_fixture::{
    build_and_load_oci_arm64_image, make_elf64_aarch64_bytes, reexec_root_or_run,
};
use std::fs;
use std::os::unix::fs::PermissionsExt;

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
fn host_sinks_refuses_tampered_sudoers_without_visudo() {
    let (mut ws, baseline, _, _) = TestWorkspace::create("sudo", false);
    let mut env = ws.deploy_env(&baseline, false);
    fs::set_permissions(&env.sudoers_path, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&env.sudoers_path, "nobody ALL=(root) NOPASSWD: ALL\n").unwrap();
    fs::set_permissions(&env.sudoers_path, fs::Permissions::from_mode(0o400)).unwrap();
    let err = observe_host_sinks(&env, OperationBudget::new()).unwrap_err();
    assert_eq!(err.status, DeployStatus::Refused);
    assert_eq!(err.reason, "sudoers_policy_mismatch");
    env.verify_visudo = false;
}

#[test]
fn prepare_refuses_image_member_mismatch_before_mutating_host() {
    if !reexec_root_or_run(concat!(
        module_path!(),
        "::prepare_refuses_image_member_mismatch_before_mutating_host"
    )) {
        return;
    }
    let (mut ws, baseline, _, _) = TestWorkspace::create("imgbad", false);
    let mut wrong_cap = make_elf64_aarch64_bytes("wrong-capture-binary");
    wrong_cap[64] ^= 0xff;
    let exp_bytes = fs::read(ws.pkg_dir.join("dw-dns-exporter")).unwrap();
    let ca_bytes = fs::read(ws.pkg_dir.join(PUBLIC_ROOT_MEMBER)).unwrap();
    let (img_ref, img_digest) =
        build_and_load_oci_arm64_image("bad_cap", &wrong_cap, &exp_bytes, &ca_bytes);
    ws.loaded_image_ref = Some(img_ref.clone());

    // Update descriptor image_digest to the bad image so verify_release passes and inspection catches member mismatch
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

    let env = ws.deploy_env(&baseline, false);
    let now_ms = system_now_ms().unwrap();
    let old_bin_sha = sha256_hex(&fs::read(ws.install_bin_dir.join("dw-control")).unwrap());
    let arg_s = ws.prepare_arg_strings(now_ms);
    let args: Vec<&str> = arg_s.iter().map(String::as_str).collect();
    let err = run_prepare(&args, &env).unwrap_err();
    assert_eq!(err.status, DeployStatus::Refused);
    assert_eq!(err.reason, "image_member_digest_mismatch:dw-dns-capture");
    assert!(!ws.report_root.exists());
    assert!(!ws.config_root.exists());
    assert_eq!(
        sha256_hex(&fs::read(ws.install_bin_dir.join("dw-control")).unwrap()),
        old_bin_sha
    );
}

#[test]
fn prepare_fault_before_and_after_first_replace_records_phase_journal() {
    if !reexec_root_or_run(concat!(
        module_path!(),
        "::prepare_fault_before_and_after_first_replace_records_phase_journal"
    )) {
        return;
    }
    // 1. Fault BEFORE first replace -> INCOMPLETE, zero replaced leaves, no stale stage debris
    {
        let (mut ws, baseline, _, _) = TestWorkspace::create("flt1", true);
        let env = ws.deploy_env(&baseline, false);
        let old_sha =
            sha256_hex(&fs::read(ws.install_bin_dir.join("dw-boundary-launcher")).unwrap());
        let now_ms = system_now_ms().unwrap();
        let arg_s = ws.prepare_arg_strings(now_ms);
        let args: Vec<&str> = arg_s.iter().map(String::as_str).collect();
        test_hooks::set_env(Some(env.clone()));
        test_hooks::set_fail_stage(Some("before_first_replace".to_owned()));
        let err = run_prepare(&args, &env).unwrap_err();
        test_hooks::set_fail_stage(None);
        test_hooks::set_env(None);
        assert_eq!(err.status, DeployStatus::Incomplete);
        assert_eq!(
            sha256_hex(&fs::read(ws.install_bin_dir.join("dw-boundary-launcher")).unwrap()),
            old_sha
        );
        assert!(
            !fs::read_dir(&ws.install_bin_dir)
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with(".dw_stage_"))
        );
    }

    // 2. Fault AFTER first replace -> INCOMPLETE, PhaseJournal lists first leaf only, backup intact
    {
        let (mut ws, baseline, _, _) = TestWorkspace::create("flt2", true);
        let env = ws.deploy_env(&baseline, false);
        let now_ms = system_now_ms().unwrap();
        let arg_s = ws.prepare_arg_strings(now_ms);
        let args: Vec<&str> = arg_s.iter().map(String::as_str).collect();
        test_hooks::set_env(Some(env.clone()));
        test_hooks::set_fail_stage(Some("after_first_replace".to_owned()));
        let err = run_prepare(&args, &env).unwrap_err();
        test_hooks::set_fail_stage(None);
        test_hooks::set_env(None);
        assert_eq!(err.status, DeployStatus::Incomplete);
        let j: PhaseJournal = serde_json::from_str(
            &fs::read_to_string(ws.report_root.join("phase-journal.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(j.status, "INCOMPLETE");
        assert_eq!(j.replaced_leaves, vec!["dw-boundary-launcher".to_owned()]);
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
}
