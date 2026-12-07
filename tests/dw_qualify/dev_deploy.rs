//! Unit, compatible-reuse, native-witness, and refusal regressions for `dev-deploy`.

use super::super::dev_deploy::{clear_test_hooks, run_dev_deploy, run_dev_inspect_with_now};
use super::super::host::resolve_core_account;
use super::super::input::{DeployEnv, DeployStatus, new_random_uuid_v4, system_now_ms};
use super::super::process::OperationBudget;
use super::super::provision::provision_database_0041;
use super::deployment_fixture::TestWorkspace;
use super::deployment_resources::run_psql_admin_strict;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};

pub(super) mod helpers {
    use super::super::super::super::descriptor::{BINARY_MEMBERS, sha256_hex};
    use super::super::super::dev_deploy::{
        NativeCompletionWitness, NativeScenarioOutcome, NativeVerifierRequest, set_test_hooks,
    };
    use super::super::super::host::CoreAccount;
    use super::super::super::input::{DeployEnv, DeployError};
    use super::super::super::process::OperationBudget;
    use super::super::super::provision::provision_database_0041;
    use super::super::super::provision_custody::OwnerCustodyDoc;
    use super::super::deployment_fixture::TestWorkspace;
    use super::super::deployment_image_fixture::make_elf64_aarch64_bytes;
    use rustix::process::geteuid;
    use std::collections::BTreeMap;
    use std::fs;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::path::{Path, PathBuf};

    const SCENARIOS: [&str; 10] = [
        "positive_connect_under_lease",
        "negative_before_grant",
        "negative_wrong_ip",
        "negative_wrong_port",
        "negative_revoke_including_established",
        "negative_expiry_including_established",
        "negative_stop_under_1000ms",
        "negative_control_loss",
        "worker_confinement_verified",
        "cleanup_disposal_confirmed",
    ];

    pub fn write_dev_artifacts(ws: &TestWorkspace, sub: &str, seed: u8) -> PathBuf {
        let dir = ws.root.join(sub);
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        for name in BINARY_MEMBERS {
            let p = dir.join(name);
            let bytes = if matches!(name, "dw-dns-capture" | "dw-dns-exporter") {
                fs::read(ws.pkg_dir.join(name)).unwrap()
            } else {
                let mut b = make_elf64_aarch64_bytes(name);
                b.extend_from_slice(&[seed; 64]);
                b
            };
            fs::write(&p, &bytes).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o555)).unwrap();
        }
        dir
    }

    pub fn write_native_exe(root: &Path, name: &str) -> PathBuf {
        let dir = root.join("bin");
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let p = dir.join(name);
        fs::write(&p, make_elf64_aarch64_bytes(name)).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o555)).unwrap();
        p
    }

    pub fn provision_test_pg(env: &DeployEnv, op_id: &str, core: &CoreAccount) -> OwnerCustodyDoc {
        let bootstrap = env
            .report_root
            .parent()
            .unwrap()
            .join(format!("boot-{op_id}"));
        fs::create_dir_all(&bootstrap).unwrap();
        fs::set_permissions(&bootstrap, fs::Permissions::from_mode(0o700)).unwrap();
        let rep = super::super::super::super::custody::open_dir_nofollow(
            &bootstrap,
            &env.expected_uids,
            &env.stop_at,
        )
        .unwrap();
        provision_database_0041(env, &rep, op_id, core, &[], OperationBudget::new())
            .unwrap()
            .0
    }

    pub fn build_req_json(
        ws: &TestWorkspace,
        op_id: &str,
        art_dir: &Path,
        native_exe: &Path,
        from_ms: i64,
        until_ms: i64,
        resolver: &str,
    ) -> serde_json::Value {
        let meta = |n: &str| {
            let b = fs::read(art_dir.join(n)).unwrap();
            serde_json::json!({ "size": b.len() as u64, "sha256": sha256_hex(&b) })
        };
        serde_json::json!({
            "version": "m1_dev_host_deploy_v1", "operation_id": op_id,
            "source_root": ws.op_dir.to_string_lossy(), "source_commit": ws.op_commit,
            "source_tree": ws.op_tree, "operator_sha256": ws.op_sha256,
            "artifact_dir": art_dir.to_string_lossy(),
            "binaries": {
                "duskweave": meta("duskweave"), "dw-boundary-launcher": meta("dw-boundary-launcher"),
                "dw-dns-capture": meta("dw-dns-capture"), "dw-dns-exporter": meta("dw-dns-exporter"),
            },
            "image_digest": ws.image_digest, "native_test_exe": native_exe.to_string_lossy(),
            "native_test_sha256": sha256_hex(&fs::read(native_exe).unwrap()),
            "resolver_ipv4": resolver, "valid_from_ms": from_ms, "valid_until_ms": until_ms,
        })
    }

    pub fn write_protected_req(
        ws: &TestWorkspace,
        leaf: &str,
        op_id: &str,
        art_dir: &Path,
        native_exe: &Path,
        from_ms: i64,
        until_ms: i64,
    ) -> PathBuf {
        let p = ws.root.join(leaf);
        let val = build_req_json(ws, op_id, art_dir, native_exe, from_ms, until_ms, "1.1.1.1");
        fs::write(&p, serde_json::to_vec_pretty(&val).unwrap()).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o400)).unwrap();
        p
    }

    pub fn write_manifest_file(path: &Path, profile: &str, purpose: &str, valid_until: i64) {
        let h = "1".repeat(64);
        let val = serde_json::json!({
            "qualification_ref": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
            "run_profile": profile, "purpose": purpose,
            "release_sha256": h, "launcher_sha256": h, "capture_sha256": h, "exporter_sha256": h,
            "image_digest": format!("sha256:{h}"), "boot_id": "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
            "core_uid": geteuid().as_raw(), "resolver_ipv4": "1.1.1.1", "valid_from_ms": 1, "valid_until_ms": valid_until,
        });
        let _ = fs::remove_file(path);
        fs::write(path, serde_json::to_vec_pretty(&val).unwrap()).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o444)).unwrap();
    }

    pub fn sample_native_req(root: &Path) -> NativeVerifierRequest {
        let h = "a".repeat(64);
        NativeVerifierRequest {
            version: "m1_dev_native_verifier_v1".into(),
            operation_id: "11111111-1111-4111-8111-111111111111".into(),
            nonce: "0123456789abcdef0123456789abcdef".into(),
            source_commit: "b".repeat(40),
            source_tree: "c".repeat(40),
            native_test_exe: "/usr/local/libexec/duskweave/nat".into(),
            native_test_sha256: h.clone(),
            image_digest: format!("sha256:{h}"),
            boot_id: "22222222-2222-4222-8222-222222222222".into(),
            launcher_sha256: h.clone(),
            capture_sha256: h.clone(),
            exporter_sha256: h,
            witness_path: root.join("witness.json").to_string_lossy().into_owned(),
            resolver_ipv4: "1.1.1.1".into(),
        }
    }

    pub fn build_witness_bytes(
        nreq: &NativeVerifierRequest,
        disp: bool,
        conf: bool,
        stop: bool,
        fail_scen: Option<&str>,
    ) -> Vec<u8> {
        let scenarios: BTreeMap<String, NativeScenarioOutcome> = SCENARIOS
            .into_iter()
            .map(|s| {
                (
                    s.to_owned(),
                    NativeScenarioOutcome {
                        passed: fail_scen != Some(s),
                        duration_ms: 5,
                        detail: "ok".into(),
                    },
                )
            })
            .collect();
        let w = NativeCompletionWitness {
            version: "m1_dev_native_witness_v1".into(),
            operation_id: nreq.operation_id.clone(),
            nonce: nreq.nonce.clone(),
            source_commit: nreq.source_commit.clone(),
            source_tree: nreq.source_tree.clone(),
            native_test_exe: nreq.native_test_exe.clone(),
            native_test_sha256: nreq.native_test_sha256.clone(),
            image_digest: nreq.image_digest.clone(),
            boot_id: nreq.boot_id.clone(),
            launcher_sha256: nreq.launcher_sha256.clone(),
            capture_sha256: nreq.capture_sha256.clone(),
            exporter_sha256: nreq.exporter_sha256.clone(),
            disposal_confirmed: disp,
            confinement_verified: conf,
            stop_within_1000ms: stop,
            scenarios,
        };
        serde_json::to_vec_pretty(&w).unwrap()
    }

    pub fn install_pass_hooks() {
        let nat = Box::new(|nreq: &NativeVerifierRequest| {
            let bytes = build_witness_bytes(nreq, true, true, true, None);
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o400)
                .open(&nreq.witness_path)
                .unwrap();
            std::io::Write::write_all(&mut f, &bytes).unwrap();
            Ok(())
        });
        let sent =
            Box::new(|_: &_, _: &_| Ok("core_host_qualify_missing_database_url_file".to_owned()));
        set_test_hooks(Some(nat), Some(sent), None);
    }

    pub fn install_sentinel_fail_hooks() {
        let nat = Box::new(|nreq: &NativeVerifierRequest| {
            let bytes = build_witness_bytes(nreq, true, true, true, None);
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o400)
                .open(&nreq.witness_path)
                .unwrap();
            std::io::Write::write_all(&mut f, &bytes).unwrap();
            Ok(())
        });
        let sent = Box::new(|_: &_, _: &_| {
            Err(DeployError::incomplete(
                "sentinel_unexpected_exit_or_stderr",
            ))
        });
        set_test_hooks(Some(nat), Some(sent), None);
    }
}

#[test]
fn dev_deploy_unit_input_custody_and_manifest_window_refusals() {
    let ws = TestWorkspace::create("dd_u_inp", false, false);
    let env = ws.deploy_env(false);
    let now = 1_796_000_000_000i64;
    let op_id = new_random_uuid_v4().unwrap().to_string();
    let art_dir = helpers::write_dev_artifacts(&ws, "art1", 0);
    let native_exe = helpers::write_native_exe(&ws.root, "native_verifier");
    let req_val = helpers::build_req_json(
        &ws,
        &op_id,
        &art_dir,
        &native_exe,
        now - 1000,
        now + 60_000,
        "1.1.1.1",
    );

    let p_perm = ws.root.join("req-perm.json");
    fs::write(&p_perm, serde_json::to_vec_pretty(&req_val).unwrap()).unwrap();
    fs::set_permissions(&p_perm, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        run_dev_deploy(&["--input", p_perm.to_str().unwrap()], &env, now)
            .unwrap_err()
            .status,
        DeployStatus::Refused
    );

    let p_ok = ws.root.join("req-ok.json");
    fs::write(&p_ok, serde_json::to_vec_pretty(&req_val).unwrap()).unwrap();
    fs::set_permissions(&p_ok, fs::Permissions::from_mode(0o400)).unwrap();
    let p_sym = ws.root.join("req-sym.json");
    symlink(&p_ok, &p_sym).unwrap();
    assert_eq!(
        run_dev_deploy(&["--input", p_sym.to_str().unwrap()], &env, now)
            .unwrap_err()
            .status,
        DeployStatus::Refused
    );

    let mut stale = req_val.clone();
    stale["valid_until_ms"] = serde_json::json!(now - 10);
    let p_stale = ws.root.join("req-stale.json");
    fs::write(&p_stale, serde_json::to_vec_pretty(&stale).unwrap()).unwrap();
    fs::set_permissions(&p_stale, fs::Permissions::from_mode(0o400)).unwrap();
    let err = run_dev_deploy(&["--input", p_stale.to_str().unwrap()], &env, now).unwrap_err();
    assert_eq!(
        (err.status, err.reason.as_str()),
        (DeployStatus::Blocked, "validity_window_expired_or_future")
    );

    let mut bad_res = req_val;
    bad_res["resolver_ipv4"] = serde_json::json!("192.0.2.53");
    let p_res = ws.root.join("req-res.json");
    fs::write(&p_res, serde_json::to_vec_pretty(&bad_res).unwrap()).unwrap();
    fs::set_permissions(&p_res, fs::Permissions::from_mode(0o400)).unwrap();
    let err = run_dev_deploy(&["--input", p_res.to_str().unwrap()], &env, now).unwrap_err();
    assert_eq!(
        (err.status, err.reason.as_str()),
        (DeployStatus::Refused, "resolver_ipv4_not_global")
    );
}

/// Exact content of the seeded terminal rows, one JSON document per row.
fn terminal_history(container: &str, database: &str) -> String {
    run_psql_admin_strict(
        container,
        database,
        "SELECT 'run|' || to_jsonb(t)::text FROM execution.autonomous_runs t ORDER BY 1;
\n         SELECT 'session|' || to_jsonb(t)::text FROM execution.live_effect_sessions t ORDER BY 1;
\n         SELECT 'control|' || to_jsonb(t)::text FROM execution.live_effect_control t ORDER BY 1;",
    )
    .unwrap()
}

#[test]
fn dev_deploy_pg_first_deploy_and_second_reuse_preserves_history() {
    let ws = TestWorkspace::create("dd_e2e", true, true);
    let env = ws.deploy_env(false);
    let now = system_now_ms().unwrap();
    let op1 = new_random_uuid_v4().unwrap().to_string();
    let core = resolve_core_account(&env).unwrap();
    let custody = helpers::provision_test_pg(&env, &op1, &core);
    helpers::write_manifest_file(
        &ws.active_manifest,
        "autonomous-dns-genai-live-v1",
        "LIVE",
        now - 1_000,
    );
    let art1 = helpers::write_dev_artifacts(&ws, "art_v1", 1);
    let native1 = helpers::write_native_exe(&ws.root, "nat_v1");
    let req1 = helpers::write_protected_req(
        &ws,
        "req1.json",
        &op1,
        &art1,
        &native1,
        now - 10_000,
        now + 120_000,
    );

    helpers::install_pass_hooks();
    let rec1 = run_dev_deploy(&["--input", req1.to_str().unwrap()], &env, now).unwrap();
    clear_test_hooks();
    assert_eq!(rec1.status, "READY_DEV_HOST");
    assert!(rec1.ready_for_authorized_run && !rec1.public_effect_verified && !rec1.pilot_ready);

    let ctr = ws.pg_container.as_deref().unwrap();
    let exp = now - 5_000;
    run_psql_admin_strict(
        ctr,
        &ws.database,
        &format!(
            "UPDATE execution.live_qualifications SET valid_until_ms = {exp} WHERE qualification_ref = '{}';\n\
             INSERT INTO execution.autonomous_runs(run_id, e, c, writer_oid, request, decision_one, decision_two, attempt, result, terrain_operation, release_sha256, qualification_ref, deadline_at_ms) \
             VALUES ('55555555-5555-4555-8555-555555555555','11111111-1111-4111-8111-111111111111','22222222-2222-4222-8222-222222222222',10,'{{}}','66666666-6666-4666-8666-666666666661','66666666-6666-4666-8666-666666666662','44444444-4444-4444-8444-444444444444','66666666-6666-4666-8666-666666666663','66666666-6666-4666-8666-666666666664','{h}','{}',1);\n\
             INSERT INTO execution.live_effect_sessions(run_id, e, c, generation, writer_oid, mission_revision, decision, attempt, result_ref, request, qualification_ref, deadline_at_ms) \
             VALUES ('55555555-5555-4555-8555-555555555555','11111111-1111-4111-8111-111111111111','22222222-2222-4222-8222-222222222222',1,10,1,'66666666-6666-4666-8666-666666666661','44444444-4444-4444-8444-444444444444','66666666-6666-4666-8666-666666666665','{{}}','{}',1);\n\
             INSERT INTO execution.live_effect_control(attempt, run_id, phase, granted_phase, disposal_confirmed, attempt_deadline_at_ms) \
             VALUES ('44444444-4444-4444-8444-444444444444','55555555-5555-4555-8555-555555555555','closed','head',true,1);",
            rec1.qualification_ref,
            rec1.qualification_ref,
            rec1.qualification_ref,
            h = "a".repeat(64),
        ),
    )
    .unwrap();
    helpers::write_manifest_file(
        &ws.active_manifest,
        "autonomous-https-genai-live-v1",
        "LIVE",
        exp,
    );

    let op2 = new_random_uuid_v4().unwrap().to_string();
    let art2 = helpers::write_dev_artifacts(&ws, "art_v2", 2);
    let req2 = helpers::write_protected_req(
        &ws,
        "req2.json",
        &op2,
        &art2,
        &native1,
        now - 5_000,
        now + 300_000,
    );
    let before = terminal_history(ctr, &ws.database);
    for tag in ["run|", "session|", "control|"] {
        assert!(before.contains(tag), "seeded history missing: {tag}");
    }
    helpers::install_pass_hooks();
    let rec2 = run_dev_deploy(&["--input", req2.to_str().unwrap()], &env, now).unwrap();
    clear_test_hooks();
    assert_ne!(rec2.qualification_ref, rec1.qualification_ref);
    assert_eq!(rec2.database, custody.database);
    assert_eq!(terminal_history(ctr, &ws.database), before);
    let insp = run_dev_inspect_with_now(&op2, &env, now).unwrap();
    assert_eq!(insp.effective_disposition, "READY_CANDIDATE");
}

#[test]
fn dev_deploy_pg_refuses_incompatible_active_and_protected_states() {
    let ws = TestWorkspace::create("dd_blkr", true, true);
    let env = ws.deploy_env(false);
    let now = system_now_ms().unwrap();
    let op1 = new_random_uuid_v4().unwrap().to_string();
    let core = resolve_core_account(&env).unwrap();
    let _ = helpers::provision_test_pg(&env, &op1, &core);
    let ctr = ws.pg_container.as_deref().unwrap();
    let art = helpers::write_dev_artifacts(&ws, "art_b", 3);
    let nat = helpers::write_native_exe(&ws.root, "nat_b");
    let req_p = helpers::write_protected_req(
        &ws,
        "reqb.json",
        &op1,
        &art,
        &nat,
        now - 10_000,
        now + 300_000,
    );

    run_psql_admin_strict(
        ctr,
        &ws.database,
        "INSERT INTO execution.session_fences(engagement_id, campaign_id, phase, operation_id, writer_oid) \
         VALUES ('11111111-1111-4111-8111-111111111111','22222222-2222-4222-8222-222222222222','fixture_effects','66666666-6666-4666-8666-666666666666',10);",
    )
    .unwrap();
    assert_eq!(
        run_dev_deploy(&["--input", req_p.to_str().unwrap()], &env, now)
            .unwrap_err()
            .reason,
        "active_session_fence_present"
    );
    run_psql_admin_strict(
        ctr,
        &ws.database,
        "UPDATE execution.session_fences SET phase = 'idle', operation_id = NULL, writer_oid = NULL;",
    )
    .unwrap();

    let grant_sql = format!(
        "INSERT INTO execution.live_qualifications VALUES ('77777777-7777-4777-8777-777777777777','autonomous-https-genai-live-v1','LIVE','{h}','{h}','{h}','{h}','sha256:{h}','{h}','88888888-8888-4888-8888-888888888888','1.1.1.1'::inet,1,{});",
        now + 100_000,
        h = "a".repeat(64)
    );
    run_psql_admin_strict(ctr, &ws.database, &grant_sql).unwrap();
    let err2 = run_dev_deploy(&["--input", req_p.to_str().unwrap()], &env, now).unwrap_err();
    assert_eq!(
        (err2.status, err2.reason.as_str()),
        (DeployStatus::Refused, "current_qualification_grant_present")
    );
    let _ = (
        DeployEnv::production,
        OperationBudget::new,
        provision_database_0041,
    );
}
