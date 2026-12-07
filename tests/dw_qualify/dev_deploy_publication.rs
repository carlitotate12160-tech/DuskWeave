//! Publication faults, native witness/quarantine unit tests, SQL lost-ACK, durability, and `--inspect`.

use super::super::super::descriptor::{BINARY_MEMBERS, sha256_hex};
use super::super::dev_deploy::{
    DevDeployRequest, classify_sentinel_output_for_test, clear_test_hooks,
    create_manifest_for_test, exercise_probe_dir_for_test, extract_dev_pg_frame,
    find_exact_selector, observe_existing_manifest_for_test, quarantine_failure_for_test,
    read_dev_pg_req_from_fd, run_dev_deploy, run_dev_inspect_with_now,
    run_native_verifier_subprocess, validate_witness_for_test, verify_artifact_dir_custody,
    verify_libtest_summary, verify_native_test_exe_custody, verify_self_exe_custody,
};
use super::super::host::{CoreAccount, HostSinks, observe_boot_id, resolve_core_account};
use super::super::input::{DeployError, DeployStatus, new_random_uuid_v4, system_now_ms};
use super::super::process::OperationBudget;
use super::super::process_io::SubprocessOut;
use super::super::test_hooks;
use super::deployment_fixture::TestWorkspace;
use super::dev_deploy::helpers;
use std::fs;
use std::os::unix::fs::PermissionsExt;

#[test]
fn dev_deploy_unit_native_witness_and_manifest_profile_validation() {
    let ws = TestWorkspace::create("dd_u_wit", false, false);
    let env = ws.deploy_env(false);
    let now = 1_796_000_000_000i64;
    let nreq = helpers::sample_native_req(&ws.root);
    let good = helpers::build_witness_bytes(&nreq, true, true, true, None);
    assert!(validate_witness_for_test(&good, &nreq).is_ok());
    let mut bad_req = nreq.clone();
    bad_req.nonce = "ffffffffffffffffffffffffffffffff".into();
    let bad_nonce = helpers::build_witness_bytes(&bad_req, true, true, true, None);
    assert_eq!(
        validate_witness_for_test(&bad_nonce, &nreq)
            .unwrap_err()
            .reason,
        "native_witness_identity_or_state_mismatch"
    );
    let bad_disp = helpers::build_witness_bytes(&nreq, false, true, true, None);
    assert!(validate_witness_for_test(&bad_disp, &nreq).is_err());
    let bad_scen = helpers::build_witness_bytes(
        &nreq,
        true,
        true,
        true,
        Some("negative_revoke_including_established"),
    );
    assert_eq!(
        validate_witness_for_test(&bad_scen, &nreq)
            .unwrap_err()
            .reason,
        "native_witness_scenario_failed"
    );

    assert!(
        !observe_existing_manifest_for_test(&env, now)
            .unwrap()
            .record
            .present
    );
    helpers::write_manifest_file(
        &ws.active_manifest,
        "autonomous-https-genai-live-v1",
        "LIVE",
        now - 5000,
    );
    assert!(
        observe_existing_manifest_for_test(&env, now)
            .unwrap()
            .record
            .present
    );
    helpers::write_manifest_file(
        &ws.active_manifest,
        "autonomous-https-genai-live-v1",
        "LIVE",
        now + 5000,
    );
    assert_eq!(
        observe_existing_manifest_for_test(&env, now)
            .unwrap_err()
            .reason,
        "active_manifest_still_unexpired"
    );

    let ok_out = SubprocessOut {
        code: Some(1),
        stdout: b"config_owner=core\nerror=missing_database_url_file\n".to_vec(),
        stderr_bytes: 0,
    };
    assert!(classify_sentinel_output_for_test(&ok_out).is_ok());
    let bad_err = SubprocessOut {
        stderr_bytes: 1,
        ..ok_out
    };
    assert!(classify_sentinel_output_for_test(&bad_err).is_err());
}

#[test]
fn dev_deploy_unit_quarantine_unresolved_invalidation_and_inspect() {
    let ws = TestWorkspace::create("dd_u_q", false, false);
    let env = ws.deploy_env(false);
    let now = 1_796_000_000_000i64;
    let op_id = new_random_uuid_v4().unwrap().to_string();
    let op_dir_path = ws.report_root.join(&op_id);
    fs::create_dir_all(&op_dir_path).unwrap();
    fs::set_permissions(&op_dir_path, fs::Permissions::from_mode(0o700)).unwrap();
    let op_fd = super::super::super::custody::open_dir_nofollow(
        &op_dir_path,
        &env.expected_uids,
        &env.stop_at,
    )
    .unwrap();
    let art = helpers::write_dev_artifacts(&ws, "art_q", 5);
    let nat = helpers::write_native_exe(&ws.root, "nat_q");
    let req: DevDeployRequest = serde_json::from_value(helpers::build_req_json(
        &ws,
        &op_id,
        &art,
        &nat,
        now - 1000,
        now + 60_000,
        "1.1.1.1",
    ))
    .unwrap();
    let installed = BINARY_MEMBERS
        .iter()
        .map(|&n| (n.to_owned(), sha256_hex(&fs::read(art.join(n)).unwrap())))
        .collect();
    let host = HostSinks {
        core: CoreAccount {
            uid: 65534,
            gid: 65534,
        },
        boot_id: observe_boot_id(&env).unwrap(),
    };
    let _ = create_manifest_for_test(&env, &op_fd, &req, &installed, &host).unwrap();

    test_hooks::set_env(Some(env.clone()));
    test_hooks::set_fail_stage(Some("manifest_disable".to_owned()));
    let err = quarantine_failure_for_test(
        &env,
        &op_fd,
        &op_id,
        DeployError::unknown("sql_lost_ack"),
        true,
        "sql_qualification",
    );
    test_hooks::set_fail_stage(None);
    test_hooks::set_env(None);
    assert_eq!(err.status, DeployStatus::Unknown);
    assert!(
        err.reason.contains("manifest_invalidation_unresolved"),
        "{err:?}"
    );
    assert!(ws.active_manifest.exists(), "manifest remained present");
    let insp = run_dev_inspect_with_now(&op_id, &env, now).unwrap();
    assert_eq!(
        insp.effective_disposition,
        "UNKNOWN_UNRESOLVED_ACTIVE_MANIFEST_PRESENT"
    );
    assert!(!insp.failure_record.unwrap().runtime_refusal_guaranteed);
}

#[test]
fn dev_deploy_fault_staging_disables_old_manifest_never_restores() {
    let ws = TestWorkspace::create("dd_stg", true, true);
    let env = ws.deploy_env(false);
    let now = system_now_ms().unwrap();
    let op_id = new_random_uuid_v4().unwrap().to_string();
    let core = resolve_core_account(&env).unwrap();
    let _ = helpers::provision_test_pg(&env, &op_id, &core);
    helpers::write_manifest_file(
        &ws.active_manifest,
        "autonomous-https-genai-live-v1",
        "LIVE",
        now - 10_000,
    );
    let art = helpers::write_dev_artifacts(&ws, "art_s", 10);
    let nat = helpers::write_native_exe(&ws.root, "nat_s");
    let req = helpers::write_protected_req(
        &ws,
        "reqs.json",
        &op_id,
        &art,
        &nat,
        now - 10_000,
        now + 120_000,
    );

    test_hooks::set_env(Some(env.clone()));
    test_hooks::set_fail_stage(Some("after_stage_sync".to_owned()));
    let err = run_dev_deploy(&["--input", req.to_str().unwrap()], &env, now).unwrap_err();
    test_hooks::set_fail_stage(None);
    test_hooks::set_env(None);
    assert_eq!(err.status, DeployStatus::Incomplete);
    assert!(
        !ws.active_manifest.exists(),
        "old manifest must remain disabled after install fault"
    );
    assert!(
        ws.report_root
            .join(&op_id)
            .join("install-backup/backup-manifest.json")
            .exists()
    );
}

#[test]
fn dev_deploy_fault_host_qualify_refusal_quarantines_manifest_and_inspect() {
    let ws = TestWorkspace::create("dd_hq", true, true);
    let env = ws.deploy_env(false);
    let now = system_now_ms().unwrap();
    let op_id = new_random_uuid_v4().unwrap().to_string();
    let core = resolve_core_account(&env).unwrap();
    let _ = helpers::provision_test_pg(&env, &op_id, &core);
    let art = helpers::write_dev_artifacts(&ws, "art_h", 11);
    let nat = helpers::write_native_exe(&ws.root, "nat_h");
    let req = helpers::write_protected_req(
        &ws,
        "reqh.json",
        &op_id,
        &art,
        &nat,
        now - 10_000,
        now + 120_000,
    );

    helpers::install_sentinel_fail_hooks();
    let err = run_dev_deploy(&["--input", req.to_str().unwrap()], &env, now).unwrap_err();
    clear_test_hooks();
    assert_eq!(err.status, DeployStatus::Incomplete);
    assert!(!ws.active_manifest.exists());
    let insp = run_dev_inspect_with_now(&op_id, &env, now).unwrap();
    assert_eq!(insp.effective_disposition, "FAILED_MANIFEST_DISABLED");
    assert!(insp.failure_record.unwrap().runtime_refusal_guaranteed);
}

#[test]
fn dev_deploy_fault_sql_lost_ack_confirmed_disablement_and_inspect() {
    let ws = TestWorkspace::create("dd_ack", true, true);
    let env = ws.deploy_env(false);
    let now = system_now_ms().unwrap();
    let op1 = new_random_uuid_v4().unwrap().to_string();
    let core = resolve_core_account(&env).unwrap();
    let _ = helpers::provision_test_pg(&env, &op1, &core);
    let art = helpers::write_dev_artifacts(&ws, "art_a", 12);
    let nat = helpers::write_native_exe(&ws.root, "nat_a");
    let req1 = helpers::write_protected_req(
        &ws,
        "reqa1.json",
        &op1,
        &art,
        &nat,
        now - 10_000,
        now + 120_000,
    );

    helpers::install_pass_hooks();
    test_hooks::set_env(Some(env.clone()));
    test_hooks::set_fail_stage(Some("sql_lost_ack".to_owned()));
    let err_a = run_dev_deploy(&["--input", req1.to_str().unwrap()], &env, now).unwrap_err();
    test_hooks::set_fail_stage(None);
    test_hooks::set_env(None);
    clear_test_hooks();
    assert_eq!(err_a.status, DeployStatus::Unknown);
    assert!(err_a.reason.contains("manifest_disabled"), "{err_a:?}");
    assert!(!ws.active_manifest.exists());
    let insp_a = run_dev_inspect_with_now(&op1, &env, now).unwrap();
    assert_eq!(
        insp_a.effective_disposition,
        "MANIFEST_DISABLED_SQL_COMMITTED_REFUSED"
    );
    assert!(insp_a.sql_row.is_some());
}

#[test]
fn dev_deploy_fault_final_sync_deadline_quarantines_and_never_returns_ready() {
    let ws = TestWorkspace::create("dd_fin", true, true);
    let env = ws.deploy_env(false);
    let now = system_now_ms().unwrap();
    let op_id = new_random_uuid_v4().unwrap().to_string();
    let core = resolve_core_account(&env).unwrap();
    let _ = helpers::provision_test_pg(&env, &op_id, &core);
    let art = helpers::write_dev_artifacts(&ws, "art_f", 13);
    let nat = helpers::write_native_exe(&ws.root, "nat_f");
    let req = helpers::write_protected_req(
        &ws,
        "reqf.json",
        &op_id,
        &art,
        &nat,
        now - 10_000,
        now + 120_000,
    );

    helpers::install_pass_hooks();
    test_hooks::set_env(Some(env.clone()));
    test_hooks::set_fail_stage(Some("final_sync_or_deadline".to_owned()));
    let err = run_dev_deploy(&["--input", req.to_str().unwrap()], &env, now).unwrap_err();
    test_hooks::set_fail_stage(None);
    test_hooks::set_env(None);
    clear_test_hooks();
    assert_eq!(err.status, DeployStatus::Unknown);
    assert!(!ws.active_manifest.exists());
}

#[test]
fn dev_deploy_unit_selector_summary_probe_dir_and_install_dir_native_refusal() {
    let ws = TestWorkspace::create("dd_nat_u", false, false);
    let mut env = ws.deploy_env(false);
    let now = 1_796_000_000_000i64;
    let uid = rustix::process::geteuid().as_raw();
    env.expected_uids = vec![uid];
    let list_ok = b"other: test\ndev_host_native::dev_host_native_boundary_verifier: test\n";
    assert_eq!(
        find_exact_selector(list_ok).unwrap(),
        "dev_host_native::dev_host_native_boundary_verifier"
    );
    assert_eq!(
        find_exact_selector(b"other: test\n").unwrap_err().reason,
        "native_test_selector_missing"
    );
    let amb = b"a::dev_host_native::dev_host_native_boundary_verifier: test\nb::dev_host_native::dev_host_native_boundary_verifier: test\n";
    assert_eq!(
        find_exact_selector(amb).unwrap_err().reason,
        "native_test_selector_ambiguous"
    );
    assert!(
        verify_libtest_summary(b"test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured\n")
            .is_ok()
    );
    assert!(verify_libtest_summary(b"test result: ok. 0 passed; 0 failed\n").is_err());

    let core = CoreAccount {
        uid,
        gid: rustix::process::getegid().as_raw(),
    };
    let mut bins = std::collections::BTreeMap::new();
    for name in BINARY_MEMBERS {
        bins.insert(name.to_owned(), "a".repeat(64));
    }
    let op_id = new_random_uuid_v4().unwrap().to_string();
    let art = helpers::write_dev_artifacts(&ws, "art_n", 5);
    let inside_nat = ws.install_bin_dir.join("dw-boundary-launcher");
    let req_inside: DevDeployRequest = serde_json::from_slice(
        &fs::read(helpers::write_protected_req(
            &ws,
            "req_in.json",
            &op_id,
            &art,
            &inside_nat,
            now - 10_000,
            now + 120_000,
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        verify_native_test_exe_custody(&env, &req_inside)
            .unwrap_err()
            .reason,
        "native_test_exe_inside_install_dir"
    );

    let (op_dir, _) = create_manifest_for_test_inputs(&ws, &env, &bins, &art);
    let host = HostSinks {
        boot_id: observe_boot_id(&env).unwrap(),
        core,
    };
    let manifest_req: DevDeployRequest = serde_json::from_slice(
        &fs::read(helpers::write_protected_req(
            &ws,
            "req_m.json",
            &op_id,
            &art,
            &helpers::write_native_exe(&ws.root, "nat_m"),
            now - 10_000,
            now + 120_000,
        ))
        .unwrap(),
    )
    .unwrap();
    let (m, _, _) = create_manifest_for_test(&env, &op_dir, &manifest_req, &bins, &host).unwrap();
    let probe_path = exercise_probe_dir_for_test(&env, &host.core, &m).unwrap();
    assert!(!probe_path.exists(), "EphemeralProbeDir cleaned on drop");
}

#[test]
fn dev_deploy_unit_candidate_custody_and_frames() {
    let ws = TestWorkspace::create("dd_can_u", false, false);
    let mut env = ws.deploy_env(false);
    let art = helpers::write_dev_artifacts(&ws, "art_c", 4);
    let nat = helpers::write_native_exe(&ws.root, "nat_c");
    let op_id = new_random_uuid_v4().unwrap().to_string();
    let req_p = helpers::write_protected_req(&ws, "reqc.json", &op_id, &art, &nat, 1, 99);
    let req: DevDeployRequest = serde_json::from_slice(&fs::read(req_p).unwrap()).unwrap();
    let mut members = req.binaries.to_member_entries();
    members[0].size += 1;
    let e_sz = verify_artifact_dir_custody(&env, &req, &members).unwrap_err();
    assert_eq!(e_sz.reason, "artifact_size_mismatch:duskweave");
    members[0].size -= 1;
    members[0].sha256 = "0".repeat(64);
    let e_dg = verify_artifact_dir_custody(&env, &req, &members).unwrap_err();
    assert_eq!(e_dg.reason, "artifact_digest_mismatch:duskweave");
    let mut bad_nat = req.clone();
    bad_nat.native_test_sha256 = "0".repeat(64);
    let e_nt = verify_native_test_exe_custody(&env, &bad_nat).unwrap_err();
    assert_eq!(e_nt.reason, "native_test_exe_digest_mismatch");
    env.operator_exe_override = Some(ws.op_exe.clone());
    assert_eq!(verify_self_exe_custody(&env).unwrap(), ws.op_exe);
    env.operator_exe_override = Some(ws.root.join("missing-op"));
    assert!(verify_self_exe_custody(&env).is_err());

    let ok_f = b"P:{\"ok\":true,\"operation_id\":\"a\",\"database\":\"d\"}\n";
    assert_eq!(extract_dev_pg_frame(ok_f, "P:").unwrap().operation_id, "a");
    for (raw, want) in [
        (&b"\xff"[..], "dev_pg_output_non_utf8"),
        (&b"none\n"[..], "dev_pg_frame_missing"),
        (&b"P:{}\nP:{}\n"[..], "dev_pg_frame_duplicate"),
        (&b"P:bad\n"[..], "dev_pg_frame_malformed"),
    ] {
        assert_eq!(extract_dev_pg_frame(raw, "P:").unwrap_err().reason, want);
    }

    let r1 = read_dev_pg_req_from_fd(fs::File::open(&ws.root).unwrap(), 64)
        .err()
        .unwrap();
    assert_eq!(r1.reason, "dev_pg_stdin_custody_refused");
    let bad_f = ws.root.join("bad_pg.json");
    fs::write(&bad_f, b"").unwrap();
    let r2 = read_dev_pg_req_from_fd(fs::File::open(&bad_f).unwrap(), 64)
        .err()
        .unwrap();
    assert_eq!(r2.reason, "dev_pg_stdin_size_invalid");
    fs::write(&bad_f, b"not-json").unwrap();
    let r3 = read_dev_pg_req_from_fd(fs::File::open(&bad_f).unwrap(), 64)
        .err()
        .unwrap();
    assert_eq!(r3.reason, "dev_pg_req_malformed");

    for (tag, body, exp_status, exp_reason) in [
        (
            "p101",
            "exit 101",
            DeployStatus::Unknown,
            "native_verifier_cleanup_unresolved",
        ),
        (
            "unres",
            "printf 'DW_DEV_NATIVE_UNRESOLVED:u\\n'; exit 1",
            DeployStatus::Unknown,
            "native_verifier_cleanup_unresolved",
        ),
        (
            "sig",
            "kill -9 $$",
            DeployStatus::Unknown,
            "native_verifier_abnormal_termination_unresolved",
        ),
        (
            "clean",
            "printf 'DW_DEV_NATIVE_CLEANUP:CONFIRMED\\n'; exit 1",
            DeployStatus::Refused,
            "native_verifier_execution_failed",
        ),
    ] {
        let p = ws.root.join(format!("nat_{tag}.sh"));
        fs::write(&p, format!("#!/bin/sh\nif [ \"$1\" = \"--list\" ]; then printf 'dev_host_native::dev_host_native_boundary_verifier: test\\n'; exit 0; fi\n{body}\n")).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o500)).unwrap();
        let mut nr = helpers::sample_native_req(&ws.root);
        nr.native_test_exe = p.to_string_lossy().into_owned();
        let err = run_native_verifier_subprocess(&nr, OperationBudget::new(), &|_| {}).unwrap_err();
        assert_eq!((err.status, err.reason.as_str()), (exp_status, exp_reason));
    }
}

fn create_manifest_for_test_inputs(
    ws: &TestWorkspace,
    _env: &super::super::input::DeployEnv,
    _bins: &std::collections::BTreeMap<String, String>,
    _art: &std::path::Path,
) -> (rustix::fd::OwnedFd, std::path::PathBuf) {
    let dir = ws.report_root.join("probe_unit");
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let f = fs::File::open(&dir).unwrap();
    (f.into(), dir)
}
