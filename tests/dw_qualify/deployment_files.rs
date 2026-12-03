//! Unit tests for deployment lock contention, custody writes, active-manifest checks, and 0041 migrations.

use super::super::super::custody::open_dir_nofollow;
use super::super::files::{
    PhaseJournal, acquire_prepare_lock, open_existing_reconcile_lock, publish_phase_journal,
    read_protected_path_bytes, read_strict_json_in, write_exclusive_owned_bytes_in,
};
use super::super::input::{DeployEnv, DeployStatus};
use super::super::install_observe::observe_active_manifest;
use super::super::migrations::{BROKER_FUNCS, PRIVATE_FUNCS, TERRAIN_FUNCS, extract_final_procs};
use super::deployment_resources::OwnedTempDir;
use rustix::process::{getegid, geteuid};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};

fn nonroot_env(base: &OwnedTempDir) -> DeployEnv {
    let uid = geteuid().as_raw();
    let mut env = DeployEnv::production();
    env.stop_at = base.path().to_path_buf();
    env.expected_uids = vec![uid];
    env.operator_exe_uids = vec![uid];
    env.lock_path = base.path().join("op.lock");
    env.active_manifest_path = base.path().join("deployment.json");
    env.require_root_euid = false;
    env
}

#[test]
fn operation_lock_requires_existing_for_reconcile_and_prevents_concurrent_prepare() {
    let dir = OwnedTempDir::new("files_lock");
    let env = nonroot_env(&dir);
    let err = open_existing_reconcile_lock(&env)
        .err()
        .expect("missing lock fails");
    assert_eq!(err.status, DeployStatus::Refused);
    assert_eq!(err.reason, "operation_lock_missing");

    let guard = acquire_prepare_lock(&env).expect("acquire lock");
    let busy = acquire_prepare_lock(&env).err().expect("busy lock fails");
    assert_eq!(busy.status, DeployStatus::Refused);
    assert_eq!(busy.reason, "operation_lock_busy");
    drop(guard);

    let rec_guard = open_existing_reconcile_lock(&env).expect("reconcile acquires existing lock");
    drop(rec_guard);
}

#[test]
fn exclusive_custody_write_phase_journal_and_symlink_refusal() {
    let dir = OwnedTempDir::new("files_cust");
    let uid = geteuid().as_raw();
    let gid = getegid().as_raw();
    let uids = [uid];
    let dir_fd = open_dir_nofollow(dir.path(), &uids, dir.path()).expect("open base dir");

    let sha =
        write_exclusive_owned_bytes_in(&dir_fd, "secret.txt", b"hello", 0o400, (uid, gid), &uids)
            .expect("write exclusive");
    assert_eq!(sha.len(), 64);

    let collision =
        write_exclusive_owned_bytes_in(&dir_fd, "secret.txt", b"dup", 0o400, (uid, gid), &uids)
            .expect_err("collision rejected");
    assert_eq!(collision.status, DeployStatus::Incomplete);

    let journal = PhaseJournal {
        qualification_ref: "11111111-1111-4111-8111-111111111111".to_owned(),
        phase: "prepare_started".to_owned(),
        status: "INCOMPLETE".to_owned(),
        replaced_leaves: vec!["duskweave".to_owned()],
        database_custody_written: false,
        reason: None,
    };
    publish_phase_journal(&dir_fd, &journal, &uids).expect("publish journal");
    let (read_back, _, _): (PhaseJournal, _, _) = read_strict_json_in(
        &dir_fd,
        "phase-journal.json",
        &uids,
        &[0o400],
        8192,
        DeployStatus::Refused,
    )
    .expect("readback journal");
    assert_eq!(read_back, journal);

    let sym = dir.path().join("link.txt");
    symlink(dir.path().join("secret.txt"), &sym).expect("symlink");
    let sym_err = read_protected_path_bytes(
        &sym,
        &uids,
        dir.path(),
        Some(&[0o400]),
        64,
        super::super::super::descriptor::ErrorStatus::Refused,
    )
    .expect_err("symlink refused");
    assert_eq!(sym_err.status, DeployStatus::Refused);
}

#[test]
fn active_manifest_observer_handles_absent_expired_legacy_and_rejects_unexpired() {
    let dir = OwnedTempDir::new("files_mfst");
    let env = nonroot_env(&dir);
    let now = 2_000_000i64;
    let absent = observe_active_manifest(&env, now).expect("absent ok");
    assert!(!absent.record.present);

    let legacy_expired = serde_json::json!({
        "run_profile": "autonomous-dns-genai-live-v1",
        "valid_until_ms": 1_500_000i64
    })
    .to_string();
    fs::write(&env.active_manifest_path, &legacy_expired).expect("write manifest");
    fs::set_permissions(&env.active_manifest_path, fs::Permissions::from_mode(0o400))
        .expect("chmod 400");
    let obs = observe_active_manifest(&env, now).expect("expired legacy ok");
    assert!(obs.record.present);
    assert!(obs.record.sha256.is_some());

    fs::set_permissions(&env.active_manifest_path, fs::Permissions::from_mode(0o600))
        .expect("chmod 600");
    let unexpired = serde_json::json!({
        "run_profile": "autonomous-dns-genai-live-v1",
        "valid_until_ms": 2_500_000i64
    })
    .to_string();
    fs::write(&env.active_manifest_path, &unexpired).expect("write unexpired");
    fs::set_permissions(&env.active_manifest_path, fs::Permissions::from_mode(0o400))
        .expect("chmod 400");
    let err = observe_active_manifest(&env, now).expect_err("unexpired refused");
    assert_eq!(err.reason, "active_manifest_still_unexpired");

    fs::set_permissions(&env.active_manifest_path, fs::Permissions::from_mode(0o600))
        .expect("chmod 600");
    let wrong_profile = serde_json::json!({
        "run_profile": "autonomous-https-genai-live-v1",
        "valid_until_ms": 1_000i64
    })
    .to_string();
    fs::write(&env.active_manifest_path, &wrong_profile).expect("write wrong profile");
    fs::set_permissions(&env.active_manifest_path, fs::Permissions::from_mode(0o400))
        .expect("chmod 400");
    let err2 = observe_active_manifest(&env, now).expect_err("wrong profile refused");
    assert_eq!(err2.reason, "active_manifest_not_legacy_dns");
}

#[test]
fn embedded_0041_migrations_cover_all_29_canonical_functions() {
    let procs = extract_final_procs().expect("extract 0041 procs");
    assert_eq!(
        BROKER_FUNCS.len() + TERRAIN_FUNCS.len() + PRIVATE_FUNCS.len(),
        29
    );
    for q in BROKER_FUNCS
        .iter()
        .chain(TERRAIN_FUNCS.iter())
        .chain(PRIVATE_FUNCS.iter())
    {
        let info = procs.get(*q).unwrap_or_else(|| panic!("missing proc {q}"));
        assert_eq!(info.body_sha256.len(), 64);
        assert!(info.lang == "sql" || info.lang == "plpgsql");
        assert!(info.search_path.starts_with("pg_catalog"));
    }
}

#[test]
fn install_verify_rejects_len_digest_mismatch_and_stale_stage_files() {
    use super::super::super::descriptor::{ErrorStatus, sha256_hex};
    use super::super::install_verify::{
        CopySpec, ensure_no_stale_stage, stream_copy_verified, verify_installed_binaries,
    };
    use super::super::prepare::load_verified_package_fd;
    use super::deployment_fixture::TestWorkspace;

    let ws = TestWorkspace::create("instver", false, false);
    let env = ws.deploy_env(false);
    let uid = geteuid().as_raw();
    let uids = [uid];
    let src_dir = open_dir_nofollow(&ws.pkg_dir, &uids, &ws.root).unwrap();
    let dst_dir = open_dir_nofollow(&ws.install_bin_dir, &uids, &ws.root).unwrap();
    let bin_bytes = fs::read(ws.pkg_dir.join("duskweave")).unwrap();
    let bin_sha = sha256_hex(&bin_bytes);

    let len_err = stream_copy_verified(
        &src_dir,
        &dst_dir,
        CopySpec {
            src_leaf: "duskweave",
            dst_leaf: ".dw_stage_len_test",
            expected_sha: &bin_sha,
            expected_len: bin_bytes.len() as u64 + 1,
            mode: 0o555,
            verify_elf: true,
            err_status: ErrorStatus::Incomplete,
        },
        &uids,
    )
    .unwrap_err();
    assert_eq!(len_err.reason, "copy_source_len_mismatch:duskweave");

    let dig_err = stream_copy_verified(
        &src_dir,
        &dst_dir,
        CopySpec {
            src_leaf: "duskweave",
            dst_leaf: ".dw_stage_dig_test",
            expected_sha: &"0".repeat(64),
            expected_len: bin_bytes.len() as u64,
            mode: 0o555,
            verify_elf: true,
            err_status: ErrorStatus::Incomplete,
        },
        &uids,
    )
    .unwrap_err();
    assert_eq!(dig_err.reason, "copy_digest_mismatch:duskweave");
    let stale_err = ensure_no_stale_stage(&dst_dir, DeployStatus::Refused).unwrap_err();
    assert_eq!(stale_err.reason, "stale_stage_file_present");
    fs::remove_file(ws.install_bin_dir.join(".dw_stage_dig_test")).unwrap();

    let pins = super::super::super::descriptor::ExpectedVerifyPins {
        expected_descriptor_sha256: &ws.descriptor_sha256,
        expected_commit: &ws.build_commit,
        expected_tree: &ws.build_tree,
        expected_driver_commit: &ws.op_commit,
        expected_driver_tree: &ws.op_tree,
        expected_image_digest: &ws.image_digest,
    };
    let (_pkg_fd, desc) = load_verified_package_fd(&ws.pkg_dir, &pins, &env).unwrap();
    let mismatch = verify_installed_binaries(&env, &desc, DeployStatus::Refused).unwrap_err();
    assert_eq!(mismatch.reason, "installed_digest_mismatch:duskweave");

    let target_bin = ws.install_bin_dir.join("duskweave");
    fs::set_permissions(&target_bin, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(&target_bin, &bin_bytes[..128]).unwrap();
    fs::set_permissions(&target_bin, fs::Permissions::from_mode(0o555)).unwrap();
    let size_err = verify_installed_binaries(&env, &desc, DeployStatus::Incomplete).unwrap_err();
    assert_eq!(size_err.reason, "installed_size_mismatch:duskweave");
}
