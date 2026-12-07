//! Real Docker/network/attempt/HttpsPair native scenarios, confinement audit, and disposal checks.

use super::evidence::{NativeScenarioOutcome, NativeVerifierRequest, verify_worker_host_config};
use super::topology::{ResponderTopology, TARGET_IPV4, TARGET_PORT, WRONG_IPV4, WRONG_PORT};
use crate::relay::https::{HttpsPair, PairCmd, PairEvt};
use duskweave::m1_effect_control::{HostChannel, HostCommand, HostReply};
use duskweave::m1_https::ipc::{HttpsIpcRequest, HttpsLimits, HttpsPhase};
use duskweave::m1_https::{HTTPS_METHOD_HEAD, VERSION_HTTPS_IPC};
use duskweave::m1_inference_profile::{HTTPS_HEAD_PROFILE, HTTPS_PUBLIC_RUN_PROFILE};
use duskweave::{Fail, Res};
use std::collections::BTreeMap;
use std::io::{BufRead, Read, Write};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(super) fn build_ipc_request(
    attempt: Uuid,
    run_id: Uuid,
    release_sha256: &str,
    resolver_ipv4: &str,
    now_ms: i64,
) -> HttpsIpcRequest {
    HttpsIpcRequest {
        schema: VERSION_HTTPS_IPC.to_owned(),
        kind: "REQUEST".to_owned(),
        attempt,
        session_generation: 1,
        sequence: 0,
        engagement_id: Uuid::new_v4(),
        campaign_id: Uuid::new_v4(),
        decision_id: Uuid::new_v4(),
        run_id,
        step_index: 1,
        attempt_kind: "head".to_owned(),
        result_id: Uuid::new_v4(),
        profile: HTTPS_HEAD_PROFILE.to_owned(),
        execution_mode: "live".to_owned(),
        run_profile: HTTPS_PUBLIC_RUN_PROFILE.to_owned(),
        release_sha256: release_sha256.to_owned(),
        qualification_ref: Uuid::new_v4(),
        asset_ref: Uuid::new_v4(),
        endpoint_ref: "endpoint_01".to_owned(),
        hostname: "example.com".to_owned(),
        ipv4: TARGET_IPV4.to_owned(),
        port: TARGET_PORT,
        approved_path: "/".to_owned(),
        method: HTTPS_METHOD_HEAD.to_owned(),
        parent_claim_id: Uuid::new_v4(),
        parent_claim_revision: 1,
        resolver_ipv4: resolver_ipv4.to_owned(),
        vantage_ref: Uuid::new_v4(),
        permission_id: Uuid::new_v4(),
        expected_mission_revision: 1,
        authority_evaluated_at_ms: now_ms - 1_000,
        claim_valid_until_s: (now_ms / 1_000) + 60,
        episode_deadline_at_ms: now_ms + 4_500,
        deadline_at_ms: now_ms + 4_500,
        max_duration_ms: 5_000,
        limits: HttpsLimits::fixed(),
    }
}

fn spawn_tcp_probe(
    attempt: Uuid,
    dst_ip: &str,
    port: u16,
    timeout_ms: u64,
    hold_ms: u64,
) -> Res<std::process::Child> {
    let exe = std::env::current_exe().map_err(|_| Fail::State("probe_exe_failed"))?;
    let netns = crate::network::netns_path(attempt);
    let ns_name = netns
        .rsplit('/')
        .next()
        .ok_or(Fail::State("probe_ns_invalid"))?;
    let payload = serde_json::to_vec(&super::topology::TcpProbeConfig {
        dst_ipv4: dst_ip.to_owned(),
        dst_port: port,
        timeout_ms,
        hold_ms,
    })
    .map_err(|_| Fail::State("probe_req_ser_failed"))?;
    let mut child = Command::new("/usr/sbin/ip")
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("DW_DEV_NATIVE_ROLE", "tcp_probe")
        .args(["netns", "exec", ns_name])
        .arg(&exe)
        .args([
            "--exact",
            "dev_host_native::dev_tcp_probe_child",
            "--ignored",
            "--nocapture",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| Fail::State("probe_spawn_failed"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&payload);
    }
    Ok(child)
}

fn run_tcp_probe_once(attempt: Uuid, ip: &str, port: u16, timeout_ms: u64) -> Res<bool> {
    let child = spawn_tcp_probe(attempt, ip, port, timeout_ms, 0)?;
    let out = child
        .wait_with_output()
        .map_err(|_| Fail::State("probe_wait_failed"))?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(Fail::State("probe_exec_error")),
    }
}

fn record_outcome(
    map: &mut BTreeMap<String, NativeScenarioOutcome>,
    name: &str,
    start: Instant,
    passed: bool,
    detail: &str,
) -> Res<()> {
    let duration_ms = start.elapsed().as_millis() as u64;
    map.insert(
        name.to_owned(),
        NativeScenarioOutcome {
            passed,
            duration_ms,
            detail: detail.to_owned(),
        },
    );
    if !passed {
        return Err(Fail::State("native_scenario_failed"));
    }
    Ok(())
}

fn await_connected_probe(child: &mut std::process::Child) -> Res<()> {
    let stdout = child
        .stdout
        .take()
        .ok_or(Fail::State("probe_stdout_missing"))?;
    let mut reader = std::io::BufReader::new(stdout);
    let mut line = String::new();
    let ok = reader.read_line(&mut line).unwrap_or(0) > 0 && line.contains("CONNECTED");
    if !ok {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Fail::State("persistent_probe_did_not_connect"));
    }
    Ok(())
}

fn test_persistent_drop(attempt: Uuid, drop_action: impl FnOnce() -> Res<()>) -> Res<()> {
    let mut child = spawn_tcp_probe(attempt, TARGET_IPV4, TARGET_PORT, 500, 4_000)?;
    await_connected_probe(&mut child)?;
    drop_action()?;
    let st = child
        .wait()
        .map_err(|_| Fail::State("persistent_probe_wait_failed"))?;
    if st.success() {
        return Err(Fail::State("established_flow_survived_drop"));
    }
    Ok(())
}

fn handshake_control_channel(parent: &mut UnixStream, attempt: Uuid) -> Res<()> {
    let mut ch = HostChannel::new(parent);
    ch.send_command(&HostCommand::Ack {
        attempt,
        generation: 1,
    })?;
    let reply = ch.reply()?;
    if !matches!(reply, HostReply::Ready { attempt: a, generation: 1 } if a == attempt) {
        return Err(Fail::State("control_handshake_unexpected"));
    }
    Ok(())
}

fn check_control_loss(attempt: Uuid) -> Res<()> {
    let (mut parent, child) = UnixStream::pair().map_err(|_| Fail::State("control_pair_failed"))?;
    let _ = parent.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = parent.set_write_timeout(Some(Duration::from_millis(200)));
    let handle = std::thread::spawn(move || crate::control::watchdog(child));
    handshake_control_channel(&mut parent, attempt)?;
    drop(parent);
    match handle.join() {
        Ok(Err(_)) => Ok(()),
        Ok(Ok(())) => Err(Fail::State("watchdog_ignored_control_loss")),
        Err(_) => Err(Fail::State("control_thread_panicked")),
    }
}

pub(super) fn execute_all_native_scenarios(
    req: &NativeVerifierRequest,
) -> Res<(BTreeMap<String, NativeScenarioOutcome>, bool, bool, bool)> {
    let attempt = Uuid::new_v4();
    let run_id = Uuid::new_v4();
    let topo = ResponderTopology::create(attempt)?;
    let res = run_scenarios_inner(req, attempt, run_id, &topo);
    let clean = dispose_attempt_and_topo(attempt, topo);
    match (res, clean) {
        (Ok((map, conf, stop_fast)), Ok(())) => Ok((map, true, conf, stop_fast)),
        (Err(e), Ok(())) => Err(e),
        (_, Err(c)) => Err(c),
    }
}

fn dispose_attempt_and_topo(attempt: Uuid, topo: ResponderTopology) -> Res<()> {
    let end = Instant::now() + Duration::from_secs(5);
    let r1 = crate::docker::remove(attempt, false, end);
    let r2 = crate::docker::remove(attempt, true, end);
    let net_ok = crate::network::destroy(attempt, end);
    let disp_ok = crate::attempt::dispose(attempt);
    let topo_res = topo.destroy();
    r1.and(r2)?;
    if !net_ok || !disp_ok || topo_res.is_err() {
        return Err(Fail::Unresolved("live_disposal_unconfirmed"));
    }
    Ok(())
}

fn prepare_and_check_confinement(
    req: &NativeVerifierRequest,
    attempt: Uuid,
    run_id: Uuid,
    ipc: &HttpsIpcRequest,
    map: &mut BTreeMap<String, NativeScenarioOutcome>,
) -> Res<HttpsPair> {
    let mut session = crate::attempt::https::open(run_id, ipc)?;
    session.preparation_deadline = Some(Instant::now() + Duration::from_secs(5));
    let pair = HttpsPair::prepare(&req.image_digest, &session)?;
    let t_conf = Instant::now();
    for ctr in crate::docker::names(attempt) {
        let hc = crate::docker::metadata(&["inspect", "--format", "{{json .HostConfig}}", &ctr])?;
        verify_worker_host_config(&hc)?;
    }
    record_outcome(
        map,
        "worker_confinement_verified",
        t_conf,
        true,
        "network=none_ro_ulimits_verified",
    )?;
    Ok(pair)
}

fn record_negative_probe(
    attempt: Uuid,
    name: &str,
    ip: &str,
    port: u16,
    detail: &str,
    map: &mut BTreeMap<String, NativeScenarioOutcome>,
) -> Res<()> {
    let t = Instant::now();
    let blocked = !run_tcp_probe_once(attempt, ip, port, 350)?;
    record_outcome(map, name, t, blocked, detail)
}

fn run_connect_scenarios(
    attempt: Uuid,
    ipc_deadline_ms: i64,
    pair: &mut HttpsPair,
    map: &mut BTreeMap<String, NativeScenarioOutcome>,
) -> Res<()> {
    crate::attempt::https::ready_connect(attempt, 1)?;
    record_negative_probe(
        attempt,
        "negative_before_grant",
        TARGET_IPV4,
        TARGET_PORT,
        "dropped_without_lease",
        map,
    )?;
    let deadline = crate::qualification::now_ms()? + 4_500;
    crate::attempt::https::start_connect(attempt, 1, ipc_deadline_ms, || {
        pair.start_connect(deadline)
    })?;
    record_negative_probe(
        attempt,
        "negative_wrong_ip",
        WRONG_IPV4,
        TARGET_PORT,
        "wrong_ip_dropped",
        map,
    )?;
    run_port_and_positive_probes(attempt, deadline, pair, map)
}

fn run_port_and_positive_probes(
    attempt: Uuid,
    deadline: i64,
    pair: &mut HttpsPair,
    map: &mut BTreeMap<String, NativeScenarioOutcome>,
) -> Res<()> {
    record_negative_probe(
        attempt,
        "negative_wrong_port",
        TARGET_IPV4,
        WRONG_PORT,
        "wrong_port_dropped",
        map,
    )?;
    let t_pos = Instant::now();
    let pos_ok = run_tcp_probe_once(attempt, TARGET_IPV4, TARGET_PORT, 1_000)?;
    record_outcome(
        map,
        "positive_connect_under_lease",
        t_pos,
        pos_ok,
        "connect_echo_under_lease",
    )?;
    let (evt_tx, evt_rx) = mpsc::sync_channel::<PairEvt>(4);
    let (cmd_tx, cmd_rx) = mpsc::sync_channel::<PairCmd>(2);
    drop(cmd_tx);
    let _worker_res = pair.drive(deadline, &evt_tx, &cmd_rx, &|id| {
        let _ = crate::network::revoke(id);
    });
    let saw_ready = matches!(evt_rx.try_recv(), Ok(PairEvt::Ready(HttpsPhase::Tls)));
    if !saw_ready {
        return Err(Fail::State("worker_did_not_report_tls_ready"));
    }
    Ok(())
}

fn run_grant_and_drop(
    attempt: Uuid,
    grant_ttl_ms: i64,
    name: &str,
    detail: &str,
    drop_action: impl FnOnce() -> Res<()>,
    map: &mut BTreeMap<String, NativeScenarioOutcome>,
) -> Res<()> {
    let t = Instant::now();
    crate::network::grant_https(attempt, crate::qualification::now_ms()? + grant_ttl_ms)?;
    test_persistent_drop(attempt, drop_action)?;
    record_outcome(map, name, t, true, detail)
}

fn run_revoke_and_expiry_scenarios(
    attempt: Uuid,
    map: &mut BTreeMap<String, NativeScenarioOutcome>,
) -> Res<()> {
    run_grant_and_drop(
        attempt,
        2_000,
        "negative_revoke_including_established",
        "established_dropped_on_revoke",
        || crate::network::revoke(attempt),
        map,
    )?;
    run_grant_and_drop(
        attempt,
        300,
        "negative_expiry_including_established",
        "established_dropped_on_expiry",
        || {
            std::thread::sleep(Duration::from_millis(450));
            Ok(())
        },
        map,
    )
}

fn run_control_and_stop_scenarios(
    attempt: Uuid,
    ipc: &HttpsIpcRequest,
    map: &mut BTreeMap<String, NativeScenarioOutcome>,
) -> Res<bool> {
    let t_ctrl = Instant::now();
    check_control_loss(attempt)?;
    record_outcome(
        map,
        "negative_control_loss",
        t_ctrl,
        true,
        "watchdog_control_loss_detected",
    )?;
    let t_stop = Instant::now();
    let stop_disposed =
        crate::attempt::stop(ipc.engagement_id, ipc.campaign_id, ipc.session_generation);
    let blocked = crate::attempt::https::advance_phase(
        attempt,
        1,
        HttpsPhase::Tls,
        ipc.deadline_at_ms,
        || Ok(()),
    )
    .is_err();
    let stop_ms = t_stop.elapsed().as_millis() as u64;
    let stop_fast = stop_disposed && blocked && stop_ms <= 1_000;
    record_outcome(
        map,
        "negative_stop_under_1000ms",
        t_stop,
        stop_fast,
        &format!("stop_ms={stop_ms},disposed={stop_disposed}"),
    )?;
    record_outcome(
        map,
        "cleanup_disposal_confirmed",
        Instant::now(),
        true,
        "pending_final_teardown",
    )?;
    Ok(stop_fast)
}

fn run_scenarios_inner(
    req: &NativeVerifierRequest,
    attempt: Uuid,
    run_id: Uuid,
    _topo: &ResponderTopology,
) -> Res<(BTreeMap<String, NativeScenarioOutcome>, bool, bool)> {
    let mut map = BTreeMap::new();
    let now = crate::qualification::now_ms()?;
    let ipc = build_ipc_request(
        attempt,
        run_id,
        &req.launcher_sha256,
        &req.resolver_ipv4,
        now,
    );
    let mut pair = prepare_and_check_confinement(req, attempt, run_id, &ipc, &mut map)?;
    run_connect_scenarios(attempt, ipc.deadline_at_ms, &mut pair, &mut map)?;
    run_revoke_and_expiry_scenarios(attempt, &mut map)?;
    let stop_fast = run_control_and_stop_scenarios(attempt, &ipc, &mut map)?;
    Ok((map, true, stop_fast))
}

fn ping_echo_loop(stream: &mut std::net::TcpStream, hold_ms: u64) -> i32 {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
    println!("CONNECTED");
    let _ = std::io::stdout().flush();
    let end = Instant::now() + Duration::from_millis(hold_ms);
    loop {
        let mut buf = [0u8; 4];
        let failed = stream.write_all(b"ping").is_err()
            || stream.read_exact(&mut buf).is_err()
            || &buf != b"ping";
        if failed {
            return 3;
        }
        if hold_ms == 0 || Instant::now() >= end {
            return 0;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

pub(super) fn run_tcp_probe_from_stdin() -> i32 {
    let mut raw = Vec::new();
    if std::io::stdin().take(2048).read_to_end(&mut raw).is_err() {
        return 2;
    }
    let Ok(cfg) = serde_json::from_slice::<super::topology::TcpProbeConfig>(&raw) else {
        return 2;
    };
    let Ok(addr) = format!("{}:{}", cfg.dst_ipv4, cfg.dst_port).parse() else {
        return 2;
    };
    let Ok(mut stream) =
        std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(cfg.timeout_ms))
    else {
        return 1;
    };
    ping_echo_loop(&mut stream, cfg.hold_ms)
}
