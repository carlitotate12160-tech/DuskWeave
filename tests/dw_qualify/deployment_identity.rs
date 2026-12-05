//! Identity chain, custody/endpoint/hostaddr/qref, ProbeRequest sizing, and stalled-listener tests.

use super::super::catalog::verify_catalog_and_logins;
use super::super::host::CoreAccount;
use super::super::input::DeployStatus;
use super::super::probe_worker::{
    MAX_PROBE_REQUEST_BYTES, PROBE_FRAME_PREFIX, ProbeRequest, build_probe_request,
    parse_and_validate_probe_frame, run_bounded_pg_probe, validate_probe_request,
};
use super::super::process::OperationBudget;
use super::super::provision_custody::{
    OwnerCustodyDoc, build_custody_doc, verify_config_custody_readonly, write_core_runtime_files,
};
use super::deployment_catalog::run_test_probe_child_command;
use super::deployment_fixture::TestWorkspace;
use super::deployment_harness::{derive_child_profile_path, verify_child_profile};
use super::deployment_resources::OwnedTempDir;
use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat2};
use rustix::process::{getegid, geteuid};
use std::collections::BTreeMap;
use std::fs;
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

struct GuardedTcpListener {
    port: u16,
    stop: Arc<AtomicBool>,
    accepted: Arc<AtomicUsize>,
    handle: Option<JoinHandle<()>>,
}

impl GuardedTcpListener {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind guarded listener");
        listener
            .set_nonblocking(true)
            .expect("nonblocking guarded listener");
        let port = listener.local_addr().expect("listener addr").port();
        let stop = Arc::new(AtomicBool::new(false));
        let accepted = Arc::new(AtomicUsize::new(0));
        let stop_t = stop.clone();
        let acc_t = accepted.clone();
        let (ready_tx, ready_rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let mut held: Vec<TcpStream> = Vec::new();
            let _ = ready_tx.send(());
            while !stop_t.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        acc_t.fetch_add(1, Ordering::AcqRel);
                        held.push(stream);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
            drop(held);
        });
        ready_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("listener thread ready");
        Self {
            port,
            stop,
            accepted,
            handle: Some(handle),
        }
    }

    fn port(&self) -> u16 {
        self.port
    }

    fn shutdown(mut self) -> usize {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            h.join().expect("join guarded listener thread");
        }
        self.accepted.load(Ordering::Acquire)
    }
}

impl Drop for GuardedTcpListener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn write_persisted_custody(
    env: &super::super::input::DeployEnv,
    doc: &OwnerCustodyDoc,
) -> CoreAccount {
    fs::create_dir_all(&env.config_root).expect("mkdir config_root");
    let custody_path = env.config_root.join("owner-custody.json");
    fs::write(&custody_path, serde_json::to_vec_pretty(doc).unwrap()).expect("write custody");
    fs::set_permissions(&custody_path, fs::Permissions::from_mode(0o400)).unwrap();
    let cfg_fd = openat2(
        CWD,
        &env.config_root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )
    .expect("open config_root");
    let core = CoreAccount {
        uid: geteuid().as_raw(),
        gid: getegid().as_raw(),
    };
    write_core_runtime_files(env, &cfg_fd, &core, doc).expect("write core runtime files");
    fs::set_permissions(&env.config_root, fs::Permissions::from_mode(0o750)).unwrap();
    core
}

fn run_child_with_raw_request(req_bytes: &[u8], doc: &OwnerCustodyDoc) -> String {
    let tmp = OwnedTempDir::new("probe_raw");
    let p = tmp.path().join("req.json");
    fs::write(&p, req_bytes).expect("write req");
    fs::set_permissions(&p, fs::Permissions::from_mode(0o400)).expect("chmod req");
    let file = fs::File::open(&p).expect("open req");
    let prof = derive_child_profile_path("probe_id");
    let prof_ref = prof.as_ref().map(|(pp, _, _)| pp.as_path());
    let out = run_test_probe_child_command(
        &std::env::current_exe().unwrap(),
        file,
        prof_ref,
        OperationBudget::new().command_window().unwrap(),
    )
    .unwrap();
    verify_child_profile(prof.as_ref()).expect("probe child profile");
    parse_and_validate_probe_frame(&out.stdout, doc, DeployStatus::Refused)
        .unwrap_err()
        .reason
}

#[test]
fn stalled_tcp_server_is_bounded_and_probe_child_exits() {
    let listener = GuardedTcpListener::start();
    let ws = TestWorkspace::create("stall_pg", false, false);
    let mut env = ws.deploy_env(false);
    env.pg_port = listener.port();
    let doc = build_custody_doc("22222222-2222-4222-8222-222222222222", &env, "cafe").unwrap();
    let budget = OperationBudget::with_caps(
        Duration::from_millis(600),
        Duration::from_millis(300),
        Duration::from_millis(500),
    );
    let err = run_bounded_pg_probe(&env, &doc, DeployStatus::Refused, budget).unwrap_err();
    assert_eq!(err.status, DeployStatus::Unknown);
    assert_eq!(err.reason, "pg_probe_timeout");
    let accepted = listener.shutdown();
    assert!(
        accepted >= 1,
        "stalled TCP listener must accept at least one connection before timeout; got {accepted}"
    );
}

#[test]
fn hostaddr_and_wrong_port_are_refused_before_any_connection() {
    let listener = GuardedTcpListener::start();
    let ws = TestWorkspace::create("id_zero", false, false);
    let mut env = ws.deploy_env(false);
    env.pg_port = 5432;

    // 1. Different loopback port in custody pointing at our instrumented listener -> 0 connections
    let mut wrong_port_env = env.clone();
    wrong_port_env.pg_port = listener.port();
    let wrong_port_doc = build_custody_doc(
        "11111111-1111-4111-8111-111111111111",
        &wrong_port_env,
        "ab12",
    )
    .unwrap();
    let core = write_persisted_custody(&env, &wrong_port_doc);
    let ro_err = verify_config_custody_readonly(&env, &core, None, DeployStatus::Refused)
        .err()
        .expect("wrong port custody must be refused");
    assert_eq!(ro_err.status, DeployStatus::Refused);
    assert_eq!(ro_err.reason, "custody_endpoint_mismatch");

    let cat_err = verify_catalog_and_logins(
        &env,
        &wrong_port_doc,
        DeployStatus::Refused,
        OperationBudget::new(),
    )
    .unwrap_err();
    assert_eq!(cat_err.status, DeployStatus::Refused);
    assert_eq!(cat_err.reason, "custody_endpoint_mismatch");

    let child_req = build_probe_request(&env, &wrong_port_doc, DeployStatus::Refused);
    let child_bytes = serde_json::to_vec(&child_req).unwrap();
    assert_eq!(
        run_child_with_raw_request(&child_bytes, &wrong_port_doc),
        "probe_request_endpoint_mismatch"
    );

    // 2. Non-loopback hostaddr and loopback hostaddr in DSN -> refused in parent AND child, 0 dials
    for (label, hostaddr) in [("non_loopback", "198.51.100.1"), ("loopback", "127.0.0.1")] {
        let mut ha_doc = build_custody_doc(
            "11111111-1111-4111-8111-111111111111",
            &wrong_port_env,
            "ab12",
        )
        .unwrap();
        ha_doc.admin_dsn = format!("{}?hostaddr={hostaddr}", ha_doc.admin_dsn);
        let err = run_bounded_pg_probe(
            &wrong_port_env,
            &ha_doc,
            DeployStatus::Refused,
            OperationBudget::new(),
        )
        .unwrap_err();
        assert_eq!(err.status, DeployStatus::Refused, "{label}");
        assert_eq!(err.reason, "custody_dsn_hostaddr_forbidden", "{label}");

        let req = build_probe_request(&wrong_port_env, &ha_doc, DeployStatus::Refused);
        assert_eq!(
            validate_probe_request(&req).unwrap_err().reason,
            "probe_request_dsn_hostaddr_forbidden",
            "{label}"
        );
        let raw = serde_json::to_vec(&req).unwrap();
        assert_eq!(
            run_child_with_raw_request(&raw, &ha_doc),
            "probe_request_dsn_hostaddr_forbidden",
            "{label}"
        );
    }

    assert_eq!(
        listener.shutdown(),
        0,
        "refused endpoint/hostaddr probes must make zero TCP connections"
    );
}

#[test]
fn probe_frame_rejects_forged_role_values_and_request_size_bounds_hold() {
    let ws = TestWorkspace::create("id_size", false, false);
    let env = ws.deploy_env(false);
    let normal_doc =
        build_custody_doc("11111111-1111-4111-8111-111111111111", &env, "ab12").unwrap();

    // Forged role values with all 7 keys present -> pg_probe_roles_mismatch
    let mut forged = BTreeMap::new();
    for k in [
        "admin",
        "core",
        "broker",
        "cognition",
        "history",
        "terrain",
        "stop",
    ] {
        forged.insert(k.to_owned(), format!("forged_{k}"));
    }
    let frame = format!(
        "{PROBE_FRAME_PREFIX}{}\n",
        serde_json::json!({
            "ok": true,
            "qualification_ref": normal_doc.qualification_ref,
            "database": normal_doc.database,
            "probed_roles": forged,
            "error_status": null,
            "error_reason": null,
        })
    );
    let ferr = parse_and_validate_probe_frame(frame.as_bytes(), &normal_doc, DeployStatus::Refused)
        .unwrap_err();
    assert_eq!(ferr.reason, "pg_probe_roles_mismatch");

    // Measure complete UTF-8 ProbeRequest bytes for normal generated custody
    let normal_req = build_probe_request(&env, &normal_doc, DeployStatus::Refused);
    let normal_bytes = serde_json::to_vec(&normal_req).unwrap();
    assert!(std::str::from_utf8(&normal_bytes).is_ok());
    eprintln!("probe_request_bytes_normal={}", normal_bytes.len());
    assert!(
        normal_bytes.len() < MAX_PROBE_REQUEST_BYTES,
        "normal ProbeRequest bytes {} must fit within {}",
        normal_bytes.len(),
        MAX_PROBE_REQUEST_BYTES
    );

    // Measure complete UTF-8 ProbeRequest bytes for maximum legal 63-byte generated names
    let mut max_env = env.clone();
    max_env.database = "d".repeat(63);
    // Max legal role_prefix so `{role_prefix}_{8-hex-suffix}_cognition` == 63 bytes:
    // 63 - 1 - 8 - 1 - 9 ("cognition") = 44 bytes
    max_env.role_prefix = "r".repeat(44);
    let max_doc =
        build_custody_doc("ffffffff-ffff-4fff-bfff-ffffffffffff", &max_env, "deadbeef").unwrap();
    assert_eq!(max_doc.logins["cognition"].role.len(), 63);
    let max_req = build_probe_request(&max_env, &max_doc, DeployStatus::Refused);
    assert!(validate_probe_request(&max_req).is_ok());
    let max_bytes = serde_json::to_vec(&max_req).unwrap();
    assert!(std::str::from_utf8(&max_bytes).is_ok());
    eprintln!("probe_request_bytes_max_legal={}", max_bytes.len());
    assert!(
        max_bytes.len() < MAX_PROBE_REQUEST_BYTES,
        "max-name ProbeRequest bytes {} must fit within {}",
        max_bytes.len(),
        MAX_PROBE_REQUEST_BYTES
    );

    // Limit + 1 bytes rejected cleanly by child stdin reader
    let over_limit = vec![b' '; MAX_PROBE_REQUEST_BYTES + 1];
    assert_eq!(
        run_child_with_raw_request(&over_limit, &normal_doc),
        "probe_stdin_size_invalid"
    );

    // Tampered qref inside ProbeRequest rejected by child
    let mut bad_qref_req: ProbeRequest = normal_req;
    bad_qref_req.custody.qualification_ref = "99999999-9999-4999-8999-999999999999".to_owned();
    assert_eq!(
        validate_probe_request(&bad_qref_req).unwrap_err().reason,
        "probe_request_qref_mismatch"
    );
}

#[test]
fn oversized_probe_request_is_rejected_before_tcp_connect() {
    let listener = GuardedTcpListener::start();
    let ws = TestWorkspace::create("probe_oversize", false, false);
    let mut env = ws.deploy_env(false);
    env.pg_port = listener.port();
    let mut doc = build_custody_doc("11111111-1111-4111-8111-111111111111", &env, "abcd").unwrap();
    doc.admin_dsn.push_str(&format!(
        "?application_name={}",
        "x".repeat(MAX_PROBE_REQUEST_BYTES)
    ));
    let req = build_probe_request(&env, &doc, DeployStatus::Refused);
    assert!(validate_probe_request(&req).is_ok());
    let err = run_bounded_pg_probe(&env, &doc, DeployStatus::Refused, OperationBudget::new())
        .unwrap_err();
    assert_eq!(err.status, DeployStatus::Unknown);
    assert_eq!(err.reason, "probe_request_exceeds_limit");
    assert_eq!(
        listener.shutdown(),
        0,
        "oversized request must never connect"
    );
}

#[test]
fn failed_probe_child_preserves_the_original_refusal() {
    let ws = TestWorkspace::create("probe_refusal", false, false);
    let mut env = ws.deploy_env(false);
    let unused = TcpListener::bind("127.0.0.1:0").unwrap();
    env.pg_port = unused.local_addr().unwrap().port();
    drop(unused);
    let doc = build_custody_doc("11111111-1111-4111-8111-111111111111", &env, "abcd").unwrap();
    let err = run_bounded_pg_probe(&env, &doc, DeployStatus::Refused, OperationBudget::new())
        .unwrap_err();
    assert_eq!(err.status, DeployStatus::Refused);
    assert_eq!(err.reason, "pg_login_connect_failed:admin");
}

#[test]
fn probe_frame_rejects_wrong_scope_and_mixed_error_frames_as_unknown() {
    let ws = TestWorkspace::create("probe_scope_err", false, false);
    let env = ws.deploy_env(false);
    let doc = build_custody_doc("11111111-1111-4111-8111-111111111111", &env, "abcd").unwrap();

    let wrong_qref = format!(
        "{PROBE_FRAME_PREFIX}{{\"ok\":false,\"qualification_ref\":\"99999999-9999-4999-8999-999999999999\",\"database\":\"{}\",\"probed_roles\":{{}},\"error_status\":\"REFUSED\",\"error_reason\":\"forged_refusal\"}}\n",
        doc.database
    );
    let q_err = parse_and_validate_probe_frame(wrong_qref.as_bytes(), &doc, DeployStatus::Refused)
        .unwrap_err();
    assert_eq!(q_err.status, DeployStatus::Unknown);

    let wrong_db = format!(
        "{PROBE_FRAME_PREFIX}{{\"ok\":false,\"qualification_ref\":\"{}\",\"database\":\"other_db\",\"probed_roles\":{{}},\"error_status\":\"REFUSED\",\"error_reason\":\"forged_refusal\"}}\n",
        doc.qualification_ref
    );
    let db_err = parse_and_validate_probe_frame(wrong_db.as_bytes(), &doc, DeployStatus::Refused)
        .unwrap_err();
    assert_eq!(db_err.status, DeployStatus::Unknown);

    let unbound_bad_reason = format!(
        "{PROBE_FRAME_PREFIX}{{\"ok\":false,\"qualification_ref\":\"\",\"database\":\"\",\"probed_roles\":{{}},\"error_status\":\"REFUSED\",\"error_reason\":\"forged_unbound\"}}\n"
    );
    let u_err =
        parse_and_validate_probe_frame(unbound_bad_reason.as_bytes(), &doc, DeployStatus::Refused)
            .unwrap_err();
    assert_eq!(u_err.status, DeployStatus::Unknown);

    let mixed_ok = format!(
        "{PROBE_FRAME_PREFIX}{{\"ok\":true,\"qualification_ref\":\"{}\",\"database\":\"{}\",\"probed_roles\":{{}},\"error_status\":\"REFUSED\",\"error_reason\":\"mixed\"}}\n",
        doc.qualification_ref, doc.database
    );
    let m_err = parse_and_validate_probe_frame(mixed_ok.as_bytes(), &doc, DeployStatus::Refused)
        .unwrap_err();
    assert_eq!(m_err.status, DeployStatus::Unknown);
}
