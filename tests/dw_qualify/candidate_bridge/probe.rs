//! Genuine producer->RunRequest roundtrip, shared subprocess stderr/timeout/signal, and classifiers.

use super::super::super::binding::QualificationManifest;
use super::super::super::input::DeployStatus;
use super::super::super::process::{CommandWindow, run_command_window};
use super::super::super::process_io::SubprocessOut;
use super::super::probe::{
    BRIDGE_SEED_HOST, MAX_PROBE_REQUEST_BYTES, POSITIVE_SENTINEL_DISPOSITION, SYNTHETIC_STOP_DSN,
    binding_from_manifest, build_negative_manifest_copy, build_probe_request,
    classify_negative_exit, classify_positive_exit, gen_synthetic_ids,
    serialize_and_verify_probe_request, verify_negative_manifest_copy, verify_probe_request_bytes,
    wrong_release_sha256,
};
use duskweave::m1_https::VERSION_HTTPS_LOOP;
use duskweave::m1_inference_profile::{
    HTTPS_PUBLIC_RUN_PROFILE, PRO_V2_PROFILE, PRO_V2_TIMING_PROFILE,
};
use duskweave::m1_run::RunRequest;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::str::FromStr;
use std::time::Duration;
use uuid::Uuid;

fn sample_manifest() -> QualificationManifest {
    QualificationManifest {
        qualification_ref: "06696693-5b7b-4af4-8d22-5e38e8098bee".into(),
        run_profile: HTTPS_PUBLIC_RUN_PROFILE.into(),
        purpose: "public_https_qualification".into(),
        release_sha256: "a".repeat(64),
        launcher_sha256: "b".repeat(64),
        capture_sha256: "c".repeat(64),
        exporter_sha256: "d".repeat(64),
        image_digest: format!("sha256:{}", "e".repeat(64)),
        boot_id: "11111111-2222-4333-8444-555555555555".into(),
        core_uid: 996,
        resolver_ipv4: "1.1.1.1".into(),
        valid_from_ms: 1_796_562_336_487,
        valid_until_ms: 1_796_648_736_487,
    }
}

fn fixed_ids() -> [Uuid; 7] {
    [
        Uuid::parse_str("10000000-0000-4000-8000-000000000001").unwrap(),
        Uuid::parse_str("10000000-0000-4000-8000-000000000002").unwrap(),
        Uuid::parse_str("10000000-0000-4000-8000-000000000003").unwrap(),
        Uuid::parse_str("10000000-0000-4000-8000-000000000004").unwrap(),
        Uuid::parse_str("10000000-0000-4000-8000-000000000005").unwrap(),
        Uuid::parse_str("10000000-0000-4000-8000-000000000006").unwrap(),
        Uuid::parse_str("10000000-0000-4000-8000-000000000007").unwrap(),
    ]
}

fn sh_cmd(script: &str) -> Command {
    let mut c = Command::new("/bin/sh");
    c.args(["-c", script]);
    c
}

#[test]
fn producer_roundtrips_production_parser_measures_exact_bytes_and_parses_stop_dsn() {
    let m = sample_manifest();
    let b = binding_from_manifest(&m).expect("valid candidate binding");
    for deadline in [1_796_648_736_487_i64, i64::MAX] {
        let req = build_probe_request(b.clone(), deadline, &fixed_ids());
        let raw = serialize_and_verify_probe_request(&req, &b).expect("roundtrip ok");
        assert!(raw.len() <= MAX_PROBE_REQUEST_BYTES);
        assert!(raw.len() < 2_048, "unexpected compact size: {}", raw.len());
        let parsed = RunRequest::parse(&raw).expect("RunRequest::parse accepts producer output");
        assert!(parsed.live());
        assert_eq!(parsed.version, VERSION_HTTPS_LOOP);
        assert_eq!(parsed.run_profile, HTTPS_PUBLIC_RUN_PROFILE);
        assert_eq!(parsed.execution_mode, "live");
        assert_eq!(parsed.inference_profile.as_deref(), Some(PRO_V2_PROFILE));
        assert_eq!(
            parsed.timing_profile().unwrap().unwrap().name,
            PRO_V2_TIMING_PROFILE
        );
        assert_eq!(parsed.live_binding.as_ref(), Some(&b));
        assert_eq!(parsed.seed_names[0].name, BRIDGE_SEED_HOST);
    }
    let ids = gen_synthetic_ids().expect("v4 ids");
    assert!(ids.iter().all(|u| !u.is_nil()));

    let cfg = postgres::Config::from_str(SYNTHETIC_STOP_DSN.trim()).expect("parseable STOP DSN");
    assert!(!cfg.get_hosts().is_empty());
    assert!(cfg.get_user().is_some());
    assert!(cfg.get_password().is_some());
}

#[test]
fn producer_rejects_non_live_wrong_tuple_oversize_and_invalid_binding() {
    let m = sample_manifest();
    let b = binding_from_manifest(&m).unwrap();
    let mut bad_m = m.clone();
    bad_m.qualification_ref = Uuid::nil().to_string();
    assert_eq!(
        binding_from_manifest(&bad_m).unwrap_err().reason,
        "candidate_qualification_ref_invalid"
    );
    let mut bad_ip = m.clone();
    bad_ip.resolver_ipv4 = "127.0.0.53".into();
    assert_eq!(
        binding_from_manifest(&bad_ip).unwrap_err().reason,
        "candidate_live_binding_invalid"
    );

    assert_eq!(
        verify_probe_request_bytes(b"", &b).err().unwrap().reason,
        "probe_request_size_or_utf8_invalid"
    );
    let over = vec![b' '; MAX_PROBE_REQUEST_BYTES + 1];
    assert_eq!(
        verify_probe_request_bytes(&over, &b).err().unwrap().reason,
        "probe_request_size_or_utf8_invalid"
    );

    let mut fixture = build_probe_request(b.clone(), m.valid_until_ms, &fixed_ids());
    fixture.execution_mode = "fixture".into();
    let raw_fix = serde_json::to_vec(&fixture).unwrap();
    assert!(verify_probe_request_bytes(&raw_fix, &b).is_err());

    let mut wrong_b = b.clone();
    wrong_b.release_sha256 = "f".repeat(64);
    let good_raw = serialize_and_verify_probe_request(
        &build_probe_request(b, m.valid_until_ms, &fixed_ids()),
        &binding_from_manifest(&m).unwrap(),
    )
    .unwrap();
    assert_eq!(
        verify_probe_request_bytes(&good_raw, &wrong_b)
            .err()
            .unwrap()
            .reason,
        "probe_request_tuple_mismatch"
    );
}

#[test]
fn negative_manifest_copy_mutates_only_release_sha256_and_rejects_tampering() {
    let m = sample_manifest();
    assert_eq!(
        wrong_release_sha256(&"0".repeat(64)).unwrap(),
        format!("1{}", "0".repeat(63))
    );
    assert_eq!(
        wrong_release_sha256(&"a".repeat(64)).unwrap(),
        format!("0{}", "a".repeat(63))
    );
    assert!(wrong_release_sha256("not-hex").is_err());

    let (nm, raw, _sha) = build_negative_manifest_copy(&m).unwrap();
    assert_ne!(nm.release_sha256, m.release_sha256);
    assert_eq!(verify_negative_manifest_copy(&m, &raw).unwrap(), nm);

    let orig_raw = serde_json::to_vec_pretty(&m).unwrap();
    assert_eq!(
        verify_negative_manifest_copy(&m, &orig_raw)
            .unwrap_err()
            .reason,
        "negative_manifest_release_sha_invalid"
    );
    let mut extra = nm.clone();
    extra.core_uid = 999;
    let extra_raw = serde_json::to_vec_pretty(&extra).unwrap();
    assert_eq!(
        verify_negative_manifest_copy(&m, &extra_raw)
            .unwrap_err()
            .reason,
        "negative_manifest_extra_mutation"
    );
}

#[test]
fn shared_subprocess_helper_measures_stderr_overflow_timeout_signal_and_classifiers() {
    let win = || {
        CommandWindow::from_durations(Duration::from_secs(2), Duration::from_millis(400)).unwrap()
    };
    let pos_ok = run_command_window(
        sh_cmd("printf 'config_owner=core\\nerror=missing_database_url_file\\n'; exit 1"),
        Stdio::null(),
        win(),
        "t_pos",
    )
    .unwrap();
    assert_eq!((pos_ok.code, pos_ok.stderr_bytes), (Some(1), 0));
    assert_eq!(
        classify_positive_exit(&pos_ok).unwrap(),
        POSITIVE_SENTINEL_DISPOSITION
    );

    let pos_stderr = run_command_window(
        sh_cmd("printf 'config_owner=core\\nerror=missing_database_url_file\\n'; printf 'warn\\n' >&2; exit 1"),
        Stdio::null(),
        win(),
        "t_stderr",
    )
    .unwrap();
    assert_eq!(pos_stderr.stderr_bytes, 5);
    assert_eq!(
        classify_positive_exit(&pos_stderr).unwrap_err().reason,
        "positive_probe_unexpected_exit_or_stderr"
    );

    let over_err = run_command_window(
        sh_cmd("head -c 70000 /dev/zero | tr '\\0' 'x'"),
        Stdio::null(),
        win(),
        "t_over",
    )
    .err()
    .expect("oversize stdout must fail");
    assert_eq!(
        (over_err.status, over_err.reason.as_str()),
        (DeployStatus::Unknown, "t_over_output_exceeded")
    );

    let short =
        CommandWindow::from_durations(Duration::from_millis(50), Duration::from_millis(400))
            .unwrap();
    let to_err = run_command_window(sh_cmd("sleep 0.3"), Stdio::null(), short, "t_to")
        .err()
        .expect("timeout must fail");
    assert_eq!(
        (to_err.status, to_err.reason.as_str()),
        (DeployStatus::Unknown, "t_to_timeout")
    );

    let sig_out = run_command_window(sh_cmd("kill -9 $$"), Stdio::null(), win(), "t_sig").unwrap();
    assert_eq!(sig_out.code, None);
    let pos_sig = classify_positive_exit(&sig_out).unwrap_err();
    assert_eq!(
        (pos_sig.status, pos_sig.reason.as_str()),
        (DeployStatus::Unknown, "positive_probe_abnormal_termination")
    );
    let neg_sig = classify_negative_exit(&sig_out).unwrap_err();
    assert_eq!(
        (neg_sig.status, neg_sig.reason.as_str()),
        (DeployStatus::Unknown, "negative_probe_abnormal_termination")
    );
}

#[test]
fn classifiers_enforce_exact_positive_and_closed_negative_refusals() {
    for code in [
        "live_host_unavailable",
        "live_host_unqualified",
        "live_host_protocol_refused",
    ] {
        let out = SubprocessOut {
            code: Some(1),
            stdout: format!("error={code}\n").into_bytes(),
            stderr_bytes: 0,
        };
        assert_eq!(
            classify_negative_exit(&out).unwrap(),
            format!("negative_refused:{code}")
        );
    }

    let pos_as_neg = SubprocessOut {
        code: Some(1),
        stdout: b"config_owner=core\nerror=missing_database_url_file\n".to_vec(),
        stderr_bytes: 0,
    };
    assert_eq!(
        classify_negative_exit(&pos_as_neg).unwrap_err().reason,
        "negative_probe_reached_config_owner"
    );

    for bad in [
        b"error=invalid_run_request\n".as_slice(),
        b"error=database_file_open_failed\n".as_slice(),
        b"".as_slice(),
    ] {
        let out = SubprocessOut {
            code: Some(1),
            stdout: bad.to_vec(),
            stderr_bytes: 0,
        };
        assert_eq!(
            classify_negative_exit(&out).unwrap_err().reason,
            "negative_probe_unrecognized_refusal"
        );
    }

    let extra_line = SubprocessOut {
        code: Some(1),
        stdout: b"config_owner=core\nerror=missing_database_url_file\nextra=1\n".to_vec(),
        stderr_bytes: 0,
    };
    assert_eq!(
        classify_positive_exit(&extra_line).unwrap_err().reason,
        "positive_probe_sentinel_mismatch"
    );
    let zero_exit = SubprocessOut {
        code: Some(0),
        stdout: b"config_owner=core\nerror=missing_database_url_file\n".to_vec(),
        stderr_bytes: 0,
    };
    assert_eq!(
        classify_positive_exit(&zero_exit).unwrap_err().reason,
        "positive_probe_unexpected_exit_or_stderr"
    );
}

#[test]
fn bridge_input_and_exact_27_path_diff_allowlist_reject_drift() {
    use super::super::BridgeInput;
    use super::super::verify::{ALLOWED_BRIDGE_DIFF, verify_bridge_diff_paths};

    let op = Uuid::new_v4().to_string();
    let (p, c, t, s) = (
        "a".repeat(64),
        "1".repeat(40),
        "2".repeat(40),
        "b".repeat(64),
    );
    let args = [
        "--expected-preparation-sha256",
        &p,
        "--bridge-commit",
        &c,
        "--bridge-tree",
        &t,
        "--bridge-sha256",
        &s,
        "--operation-id",
        &op,
    ];
    assert_eq!(BridgeInput::parse(&args).unwrap().operation_id, op);
    let swap = [
        "--expected-preparation-sha256",
        &p,
        "--bridge-commit",
        &c,
        "--bridge-tree",
        &c,
        "--bridge-sha256",
        &s,
        "--operation-id",
        &op,
    ];
    assert_eq!(
        BridgeInput::parse(&swap).unwrap_err().reason,
        "bridge_commit_tree_swap"
    );

    assert_eq!(ALLOWED_BRIDGE_DIFF.len(), 27);
    assert!(verify_bridge_diff_paths(b"").is_ok());
    let mut all = Vec::new();
    for path in ALLOWED_BRIDGE_DIFF {
        all.extend_from_slice(path.as_bytes());
        all.push(0);
    }
    assert!(verify_bridge_diff_paths(&all).is_ok());
    assert!(verify_bridge_diff_paths(b"src/main.rs\0").is_err());
    assert!(verify_bridge_diff_paths(b"src/bin/dw-qualify/main.rs").is_err());
    assert!(verify_bridge_diff_paths(b"\xff\0").is_err());
}

#[test]
fn core_traversable_ancestors_rejects_non_traversable_0700_dir() {
    use super::super::super::host::CoreAccount;
    use super::super::custody::verify_core_traversable_ancestors;
    use rustix::process::{getegid, geteuid};

    let (uid, gid) = (geteuid().as_raw(), getegid().as_raw());
    let root = std::env::temp_dir().join(format!("dw_cb_anc_{}", Uuid::new_v4()));
    let r0700 = root.join("r0700");
    let child = r0700.join("c");
    fs::create_dir_all(&child).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&r0700, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&child, fs::Permissions::from_mode(0o750)).unwrap();
    let other = CoreAccount {
        uid: uid + 1,
        gid: gid + 1,
    };
    let err = verify_core_traversable_ancestors(&child, &root, &[uid], &other).unwrap_err();
    assert_eq!(err.reason, "context_ancestor_not_core_traversable");

    // Matching primary group with 0701 (other +x only, group lacks +x) MUST be rejected per POSIX precedence.
    let g0701 = root.join("g0701");
    let gchild = g0701.join("c");
    fs::create_dir_all(&gchild).unwrap();
    fs::set_permissions(&g0701, fs::Permissions::from_mode(0o701)).unwrap();
    fs::set_permissions(&gchild, fs::Permissions::from_mode(0o750)).unwrap();
    let same_grp = CoreAccount { uid: uid + 1, gid };
    let g_err = verify_core_traversable_ancestors(&gchild, &root, &[uid], &same_grp).unwrap_err();
    assert_eq!(g_err.reason, "context_ancestor_not_core_traversable");

    // Matching primary group with 0750 MUST be accepted.
    fs::set_permissions(&g0701, fs::Permissions::from_mode(0o750)).unwrap();
    verify_core_traversable_ancestors(&gchild, &root, &[uid], &same_grp).unwrap();

    // Matching owner with 0411 (group/other +x, owner lacks +x) MUST be rejected.
    let u0411 = root.join("u0411");
    fs::create_dir_all(&u0411).unwrap();
    fs::set_permissions(&u0411, fs::Permissions::from_mode(0o411)).unwrap();
    let same_uid = CoreAccount { uid, gid: gid + 1 };
    let u_err = verify_core_traversable_ancestors(&u0411, &root, &[uid], &same_uid).unwrap_err();
    assert_eq!(u_err.reason, "context_ancestor_not_core_traversable");
    fs::set_permissions(&u0411, fs::Permissions::from_mode(0o755)).unwrap();

    let _ = fs::remove_dir_all(&root);
}

fn setpriv_core_cmd(uid: &str, gid: &str) -> Command {
    let mut cmd = Command::new("/usr/bin/setpriv");
    cmd.args(["--reuid", uid, "--regid", gid, "--clear-groups", "--"]);
    cmd
}

#[test]
fn root_request_custody_allows_core_read_and_forbids_core_write_chmod_or_replace() {
    use super::super::super::input::system_now_ms;
    use super::super::custody::{REQ_POSITIVE_LEAF, create_operation_layout, write_context_files};
    use super::super::probe::prepare_payloads;
    use super::fixture::BridgeFixture;

    super::super::super::tests::run_as_root_with_witness(
        module_path!(),
        "root_request_custody_allows_core_read_and_forbids_core_write_chmod_or_replace",
        || {
            let now = system_now_ms().unwrap();
            let fx = BridgeFixture::create("root_cust", now - 10_000, now + 60_000);
            let pl = prepare_payloads(&fx.cand, fx.intent.valid_until_ms).unwrap();
            let l = create_operation_layout(
                &fx.be.report_root,
                &fx.inp.operation_id,
                &fx.core,
                &fx.env,
            )
            .unwrap();
            write_context_files(
                &l,
                &fx.core,
                &fx.env,
                (&pl.pos_req, &pl.neg_req, &pl.neg_manifest),
            )
            .unwrap();

            let (uid_s, gid_s) = (fx.core.uid.to_string(), fx.core.gid.to_string());
            let req = l.context_dir_path.join(REQ_POSITIVE_LEAF);
            let rd = setpriv_core_cmd(&uid_s, &gid_s)
                .arg("/bin/cat")
                .arg(&req)
                .output()
                .expect("core read request");
            assert!(rd.status.success());
            assert_eq!(rd.stdout, pl.pos_req);
            RunRequest::parse(&rd.stdout).expect("core-read request parses");

            let mut_cmd = format!(
                "if echo x >> '{p}' 2>/dev/null; then exit 10; fi; \
                 if chmod 666 '{p}' 2>/dev/null; then exit 11; fi; \
                 if rm -f '{p}' 2>/dev/null; then exit 12; fi; \
                 exit 0",
                p = req.display()
            );
            let mut wr_cmd = setpriv_core_cmd(&uid_s, &gid_s);
            wr_cmd.args(["/bin/sh", "-c", &mut_cmd]);
            let denied = wr_cmd.status().expect("core mutation check");
            assert_eq!(
                denied.code(),
                Some(0),
                "core must not write, chmod, or unlink request"
            );
            assert_eq!(fs::read(&req).unwrap(), pl.pos_req);
            assert_eq!(
                fs::metadata(&req).unwrap().permissions().mode() & 0o7777,
                0o440
            );

            // Positive control: explicitly granting group write (0660) to this disposable fixture
            // file and re-running the exact same command MUST surface exit 10 (not mask it).
            fs::set_permissions(&req, fs::Permissions::from_mode(0o660)).unwrap();
            let permitted = wr_cmd.status().expect("permitted core mutation control");
            assert_eq!(
                permitted.code(),
                Some(10),
                "permitted group append must surface exit 10"
            );
        },
    );
}
