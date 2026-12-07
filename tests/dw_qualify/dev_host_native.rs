//! Native Linux ARM64 execution boundary verifier embedded under `cfg(test)` in `dw-boundary-launcher`.

#[path = "dev_host_native/evidence.rs"]
mod evidence;
#[path = "dev_host_native/probe.rs"]
mod probe;
#[cfg(test)]
#[path = "dev_host_native/regressions.rs"]
mod regressions;
#[path = "dev_host_native/scenarios.rs"]
mod scenarios;
#[path = "dev_host_native/topology.rs"]
mod topology;

fn fail_native_verifier(status: &str, code: i32) -> ! {
    println!("{status}");
    let _ = std::io::Write::flush(&mut std::io::stdout());
    std::process::exit(code);
}

fn run_native_verifier_checked() -> duskweave::Res<()> {
    let req = evidence::read_stdin_request()?;
    evidence::verify_runtime_host_identity(&req)?;
    let (scenarios, disposal_ok, conf_ok, stop_ok) = scenarios::execute_all_native_scenarios(&req)?;
    evidence::write_exclusive_witness(&req, scenarios, disposal_ok, conf_ok, stop_ok)
}

#[test]
#[ignore = "requires root, Linux netns/nftables, and pinned OCI worker image"]
fn dev_host_native_boundary_verifier() {
    match run_native_verifier_checked() {
        Ok(()) => {}
        Err(duskweave::Fail::Unresolved(r)) => {
            fail_native_verifier(&format!("DW_DEV_NATIVE_UNRESOLVED:{r}"), 4)
        }
        Err(other) => {
            fail_native_verifier(&format!("DW_DEV_NATIVE_CLEANUP:CONFIRMED:{other:?}"), 1)
        }
    }
}

#[test]
#[ignore = "internal child-IO contract helper"]
fn dev_probe_io_test_child() {
    regressions::run_child_io_contract_from_env();
}

#[test]
#[ignore = "internal child helper executed inside dwdevrsp namespace"]
fn dev_responder_child() {
    if std::env::var_os("DW_DEV_NATIVE_ROLE").as_deref() == Some(std::ffi::OsStr::new("responder"))
    {
        topology::run_responder_server_from_stdin();
    }
}

#[test]
#[ignore = "internal child helper executed inside dw<attempt> namespace"]
fn dev_tcp_probe_child() {
    if std::env::var_os("DW_DEV_NATIVE_ROLE").as_deref() == Some(std::ffi::OsStr::new("tcp_probe"))
    {
        let code = probe::run_tcp_probe_from_stdin();
        if code != 0 {
            std::process::exit(code);
        }
    }
}

#[test]
fn dev_host_native_request_and_confinement_unit_checks() {
    let good_cfg = r#"{
        "NetworkMode":"none","ReadonlyRootfs":true,
        "LogConfig":{"Type":"none"},"CapDrop":["ALL"],
        "SecurityOpt":["no-new-privileges:true"],
        "PidsLimit":32,"Memory":134217728,"MemorySwap":134217728,"NanoCpus":500000000,
        "Ulimits":[{"Name":"nofile","Soft":64,"Hard":64},{"Name":"core","Soft":0,"Hard":0}]
    }"#;
    evidence::verify_worker_host_config(good_cfg).expect("confinement accepts valid HostConfig");
    let mut net_v: serde_json::Value = serde_json::from_str(good_cfg).unwrap();
    net_v["NetworkMode"] = serde_json::json!("bridge");
    assert!(evidence::verify_worker_host_config(&net_v.to_string()).is_err());

    let mut cap_v: serde_json::Value = serde_json::from_str(good_cfg).unwrap();
    cap_v["CapAdd"] = serde_json::json!(["NET_RAW"]);
    assert!(evidence::verify_worker_host_config(&cap_v.to_string()).is_err());

    let mut nnp_v: serde_json::Value = serde_json::from_str(good_cfg).unwrap();
    nnp_v["SecurityOpt"] = serde_json::json!(["no-new-privileges:false"]);
    assert!(evidence::verify_worker_host_config(&nnp_v.to_string()).is_err());

    let rules = topology::outer_guard_rules("dwdevgrd12345678", "dvh1234", "dvrh1234");
    assert!(rules.contains("oifname != \"dvrh1234\" drop"));
    assert!(rules.contains("203.0.114.10"));

    assert!(evidence::parse_verifier_request_bytes(b"{}").is_err());
    let valid_req = serde_json::json!({
        "version": "m1_dev_native_verifier_v1",
        "operation_id": "11111111-1111-4111-8111-111111111111",
        "nonce": "0123456789abcdef0123456789abcdef",
        "source_commit": "0123456789abcdef0123456789abcdef01234567",
        "source_tree": "fedcba9876543210fedcba9876543210fedcba98",
        "native_test_exe": "/usr/local/libexec/duskweave/dw-native-test",
        "native_test_sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "image_digest": "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "boot_id": "22222222-2222-4222-8222-222222222222",
        "launcher_sha256": "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
        "capture_sha256": "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd",
        "exporter_sha256": "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
        "witness_path": "/srv/duskweave/reports/dev-host-deploy/11111111-1111-4111-8111-111111111111/native-completion-witness.json",
        "resolver_ipv4": "1.1.1.1"
    });
    let parsed = evidence::parse_verifier_request_bytes(valid_req.to_string().as_bytes())
        .expect("valid request parses");
    assert_eq!(parsed.resolver_ipv4, "1.1.1.1");

    let now = 1_796_000_000_000;
    let ipc = scenarios::build_ipc_request(
        uuid::Uuid::new_v4(),
        uuid::Uuid::new_v4(),
        &"a".repeat(64),
        "1.1.1.1",
        now,
    );
    ipc.validate(now).expect("public HttpsIpcRequest validates");
}
