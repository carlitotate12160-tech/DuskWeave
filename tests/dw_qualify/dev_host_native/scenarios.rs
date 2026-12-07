//! Real Docker/network/attempt/HttpsPair native scenarios, confinement audit, and disposal checks.

use super::evidence::{NativeScenarioOutcome, NativeVerifierRequest, verify_worker_host_config};
use super::probe::{
    REVOKE_LEASE_MS, revoke_before_original_expiry, run_tcp_probe_once, test_persistent_drop,
};
use super::topology::{
    ResponderTopology, TARGET_IPV4, TARGET_PORT, WRONG_IPV4, WRONG_PORT,
    probe_host_positive_control,
};
use crate::relay::https::{HttpsPair, PairCmd, PairEvt};
use duskweave::m1_effect_control::{HostChannel, HostCommand, HostReply};
use duskweave::m1_https::ipc::{HttpsIpcRequest, HttpsLimits, HttpsPhase};
use duskweave::m1_https::{HTTPS_METHOD_HEAD, VERSION_HTTPS_IPC};
use duskweave::m1_inference_profile::{HTTPS_HEAD_PROFILE, HTTPS_PUBLIC_RUN_PROFILE};
use duskweave::{Fail, Res};
use std::collections::BTreeMap;
use std::os::unix::net::UnixStream;
use std::path::Path;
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

fn record_outcome(
    map: &mut BTreeMap<String, NativeScenarioOutcome>,
    name: &str,
    start: Instant,
    passed: bool,
    detail: &str,
) -> Res<()> {
    map.insert(
        name.to_owned(),
        NativeScenarioOutcome {
            passed,
            duration_ms: start.elapsed().as_millis() as u64,
            detail: detail.to_owned(),
        },
    );
    if !passed {
        return Err(Fail::State("native_scenario_failed"));
    }
    println!("DW_DEV_NATIVE_PASSED:{name}");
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

pub(super) fn classify_watchdog_outcome(
    joined: std::thread::Result<Res<()>>,
    stopped_latched: bool,
    attempt_disposed: bool,
) -> Res<()> {
    match joined {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(e),
        Err(_) => return Err(Fail::State("control_thread_panicked")),
    }
    if !stopped_latched || !attempt_disposed {
        return Err(Fail::Unresolved("watchdog_stop_or_disposal_incomplete"));
    }
    Ok(())
}

pub(super) fn verify_stop_case_constraints(
    stop_disposed: bool,
    stop_ms: u64,
    lease_ttl_ms: u64,
    advance_blocked: bool,
    absent_ok: bool,
) -> Res<()> {
    if !stop_disposed || !advance_blocked || !absent_ok {
        return Err(Fail::State("stop_disposal_or_latch_failed"));
    }
    if stop_ms > 1_000 || stop_ms >= lease_ttl_ms {
        return Err(Fail::State("stop_exceeded_bound_or_lease"));
    }
    Ok(())
}

/// The one transition observed by both the positive control and the STOP denial.
pub(super) fn advance_to_tls(attempt: Uuid, deadline: i64) -> Res<()> {
    crate::attempt::https::advance_phase(attempt, 1, HttpsPhase::Tls, deadline, || Ok(()))
}

/// A refusal counts only while the deadline was still live, so expiry cannot explain it.
pub(super) fn denied_while_live(transition: Res<()>, now_ms: i64, deadline: i64) -> bool {
    transition.is_err() && now_ms < deadline
}

pub(super) trait CleanupOps {
    fn revoke_egress(&mut self, attempt: Uuid, end: Instant);
    fn remove_capture(&mut self, attempt: Uuid, end: Instant) -> Res<()>;
    fn remove_exporter(&mut self, attempt: Uuid, end: Instant) -> Res<()>;
    fn destroy_network(&mut self, attempt: Uuid, end: Instant) -> bool;
    fn dispose_attempt(&mut self, attempt: Uuid) -> bool;
    fn verify_absent(&mut self, attempt: Uuid) -> bool;
}

struct RealCleanupOps;

impl CleanupOps for RealCleanupOps {
    fn revoke_egress(&mut self, attempt: Uuid, end: Instant) {
        let _ = crate::network::revoke_until(attempt, end);
    }
    fn remove_capture(&mut self, attempt: Uuid, end: Instant) -> Res<()> {
        crate::docker::remove(attempt, false, end)
    }
    fn remove_exporter(&mut self, attempt: Uuid, end: Instant) -> Res<()> {
        crate::docker::remove(attempt, true, end)
    }
    fn destroy_network(&mut self, attempt: Uuid, end: Instant) -> bool {
        crate::network::destroy(attempt, end)
    }
    fn dispose_attempt(&mut self, attempt: Uuid) -> bool {
        crate::attempt::dispose(attempt)
    }
    fn verify_absent(&mut self, attempt: Uuid) -> bool {
        attempt_absent(attempt)
    }
}

pub(super) fn dispose_attempt_with(
    attempt: Uuid,
    guard_table: &str,
    ops: &mut dyn CleanupOps,
    destroy_topo: impl FnOnce() -> Res<()>,
) -> Res<()> {
    let end = Instant::now() + Duration::from_secs(5);
    ops.revoke_egress(
        attempt,
        end.min(Instant::now() + Duration::from_millis(500)),
    );
    let r1 = ops.remove_capture(attempt, end);
    let r2 = ops.remove_exporter(attempt, end);
    let net_ok = ops.destroy_network(attempt, end);
    let disp_ok = ops.dispose_attempt(attempt);
    let absent_ok = ops.verify_absent(attempt);
    if r1.is_err() || r2.is_err() || !net_ok || !disp_ok || !absent_ok {
        // stdout: the operator retains marker lines from stdout only.
        println!("DW_DEV_NATIVE_UNRESOLVED:attempt={attempt}:guard_retained={guard_table}");
        return Err(Fail::Unresolved("live_disposal_unconfirmed"));
    }
    destroy_topo()
}

fn with_isolated_attempt<T>(run_case: impl FnOnce(Uuid, Uuid) -> Res<T>) -> Res<T> {
    let (attempt, run_id) = (Uuid::new_v4(), Uuid::new_v4());
    let topo = ResponderTopology::create(attempt)?;
    let guard_name = topo.guard_table().to_owned();
    let res = run_case(attempt, run_id);
    let mut real = RealCleanupOps;
    let clean = dispose_attempt_with(attempt, &guard_name, &mut real, || topo.destroy());
    match (res, clean) {
        (Ok(val), Ok(())) => Ok(val),
        (Err(e), Ok(())) => Err(e),
        (_, Err(c)) => Err(c),
    }
}

fn prepare_pair_for_attempt(
    req: &NativeVerifierRequest,
    attempt: Uuid,
    run_id: Uuid,
) -> Res<(HttpsIpcRequest, HttpsPair)> {
    let now = crate::qualification::now_ms()?;
    let ipc = build_ipc_request(
        attempt,
        run_id,
        &req.launcher_sha256,
        &req.resolver_ipv4,
        now,
    );
    let mut session = crate::attempt::https::open(run_id, &ipc)?;
    session.preparation_deadline = Some(Instant::now() + Duration::from_secs(5));
    let pair = HttpsPair::prepare(&req.image_digest, &session)?;
    Ok((ipc, pair))
}

fn audit_worker_confinement(
    attempt: Uuid,
    map: &mut BTreeMap<String, NativeScenarioOutcome>,
) -> Res<()> {
    let t = Instant::now();
    for ctr in crate::docker::names(attempt) {
        let hc = crate::docker::metadata(&["inspect", "--format", "{{json .HostConfig}}", &ctr])?;
        verify_worker_host_config(&hc)?;
    }
    record_outcome(
        map,
        "worker_confinement_verified",
        t,
        true,
        "network=none_ro_ulimits_verified",
    )
}

fn run_negative_case(
    attempt: Uuid,
    case: &str,
    ip: &str,
    port: u16,
    detail: &str,
    map: &mut BTreeMap<String, NativeScenarioOutcome>,
) -> Res<()> {
    let t = Instant::now();
    run_tcp_probe_once(attempt, case, ip, port, 350, false)?;
    record_outcome(map, case, t, true, detail)
}

fn run_phase_a_target_filters(
    attempt: Uuid,
    map: &mut BTreeMap<String, NativeScenarioOutcome>,
) -> Res<()> {
    probe_host_positive_control(WRONG_IPV4, TARGET_PORT)?;
    probe_host_positive_control(TARGET_IPV4, WRONG_PORT)?;
    for (name, ip, port, detail) in [
        (
            "negative_wrong_ip",
            WRONG_IPV4,
            TARGET_PORT,
            "wrong_ip_dropped",
        ),
        (
            "negative_wrong_port",
            TARGET_IPV4,
            WRONG_PORT,
            "wrong_port_dropped",
        ),
    ] {
        run_negative_case(attempt, name, ip, port, detail, map)?;
    }
    Ok(())
}

fn grant_phase_a_egress(
    attempt: Uuid,
    deadline: i64,
    pair: &mut HttpsPair,
    map: &mut BTreeMap<String, NativeScenarioOutcome>,
) -> Res<()> {
    crate::attempt::https::ready_connect(attempt, 1)?;
    let (ip, port) = (TARGET_IPV4, TARGET_PORT);
    run_negative_case(
        attempt,
        "negative_before_grant",
        ip,
        port,
        "blocked_before_lease",
        map,
    )?;
    crate::attempt::https::start_connect(attempt, 1, deadline, || pair.start_connect(deadline))
}

fn run_phase_a_core(
    req: &NativeVerifierRequest,
    map: &mut BTreeMap<String, NativeScenarioOutcome>,
) -> Res<()> {
    with_isolated_attempt(|attempt, run_id| {
        let (ipc, mut pair) = prepare_pair_for_attempt(req, attempt, run_id)?;
        audit_worker_confinement(attempt, map)?;
        grant_phase_a_egress(attempt, ipc.deadline_at_ms, &mut pair, map)?;
        run_phase_a_target_filters(attempt, map)?;
        run_positive_and_tls_ready(attempt, ipc.deadline_at_ms, &mut pair, map)?;
        run_revoke_and_expiry_scenarios(attempt, map)
    })
}

fn run_positive_and_tls_ready(
    attempt: Uuid,
    deadline: i64,
    pair: &mut HttpsPair,
    map: &mut BTreeMap<String, NativeScenarioOutcome>,
) -> Res<()> {
    let t_pos = Instant::now();
    run_tcp_probe_once(
        attempt,
        "positive_connect_under_lease",
        TARGET_IPV4,
        TARGET_PORT,
        1_000,
        true,
    )?;
    record_outcome(
        map,
        "positive_connect_under_lease",
        t_pos,
        true,
        "connect_echo_under_lease",
    )?;
    let (evt_tx, evt_rx) = mpsc::sync_channel::<PairEvt>(4);
    let (cmd_tx, cmd_rx) = mpsc::sync_channel::<PairCmd>(2);
    drop(cmd_tx);
    let _ = pair.drive(deadline, &evt_tx, &cmd_rx, &|id| {
        let _ = crate::network::revoke(id);
    });
    if !matches!(evt_rx.try_recv(), Ok(PairEvt::Ready(HttpsPhase::Tls))) {
        return Err(Fail::State("worker_did_not_report_tls_ready"));
    }
    Ok(())
}

fn run_revoke_and_expiry_scenarios(
    attempt: Uuid,
    map: &mut BTreeMap<String, NativeScenarioOutcome>,
) -> Res<()> {
    let (t_rev, wait) = (Instant::now(), Duration::from_millis(1_500));
    let lease_end = || Ok(crate::qualification::now_ms()? + REVOKE_LEASE_MS as i64);
    revoke_before_original_expiry(
        Duration::from_millis(REVOKE_LEASE_MS),
        || crate::network::grant_https(attempt, lease_end()?),
        || test_persistent_drop(attempt, "revoke", || crate::network::revoke(attempt), wait),
    )?;
    record_outcome(
        map,
        "negative_revoke_including_established",
        t_rev,
        true,
        "established_dropped_before_expiry",
    )?;
    let t_exp = Instant::now();
    crate::network::grant_https(attempt, crate::qualification::now_ms()? + 300)?;
    test_persistent_drop(attempt, "expiry", || Ok(()), wait)?;
    record_outcome(
        map,
        "negative_expiry_including_established",
        t_exp,
        true,
        "established_dropped_on_expiry",
    )
}

fn prepare_started_lease(
    req: &NativeVerifierRequest,
    attempt: Uuid,
    run_id: Uuid,
) -> Res<(HttpsIpcRequest, HttpsPair)> {
    let (ipc, mut pair) = prepare_pair_for_attempt(req, attempt, run_id)?;
    crate::attempt::https::ready_connect(attempt, 1)?;
    crate::attempt::https::start_connect(attempt, 1, ipc.deadline_at_ms, || {
        pair.start_connect(ipc.deadline_at_ms)
    })?;
    crate::network::grant_https(attempt, crate::qualification::now_ms()? + 2_000)?;
    Ok((ipc, pair))
}

fn attempt_absent(attempt: Uuid) -> bool {
    !Path::new(&crate::network::netns_path(attempt)).exists()
        && !crate::attempt::dir(attempt).exists()
}

fn run_phase_b_control_loss(
    req: &NativeVerifierRequest,
    map: &mut BTreeMap<String, NativeScenarioOutcome>,
) -> Res<()> {
    with_isolated_attempt(|attempt, run_id| {
        let (ipc, _pair) = prepare_started_lease(req, attempt, run_id)?;
        let (mut parent, child) =
            UnixStream::pair().map_err(|_| Fail::State("control_pair_failed"))?;
        let _ = parent.set_read_timeout(Some(Duration::from_millis(500)));
        let _ = parent.set_write_timeout(Some(Duration::from_millis(200)));
        let handle =
            crate::docker::tests::spawn_sharing_records(move || crate::control::watchdog(child));
        handshake_control_channel(&mut parent, attempt)?;
        let t_ctrl = Instant::now();
        test_persistent_drop(
            attempt,
            "control_loss",
            move || {
                drop(parent);
                Ok(())
            },
            Duration::from_millis(1_800),
        )?;
        let latched = crate::attempt::stopped_ids(ipc.engagement_id, ipc.campaign_id, 1);
        classify_watchdog_outcome(handle.join(), latched, attempt_absent(attempt))?;
        record_outcome(
            map,
            "negative_control_loss",
            t_ctrl,
            true,
            "watchdog_eof_stopped_and_disposed",
        )
    })
}

/// Positive control: on an independent, unstopped attempt the same transition succeeds.
fn run_phase_transition_control(req: &NativeVerifierRequest) -> Res<()> {
    with_isolated_attempt(|attempt, run_id| {
        let (ipc, _pair) = prepare_started_lease(req, attempt, run_id)?;
        advance_to_tls(attempt, ipc.deadline_at_ms)
    })
}

fn run_phase_c_stop_under_1000ms(
    req: &NativeVerifierRequest,
    map: &mut BTreeMap<String, NativeScenarioOutcome>,
) -> Res<bool> {
    run_phase_transition_control(req)?;
    with_isolated_attempt(|attempt, run_id| {
        let (ipc, _pair) = prepare_started_lease(req, attempt, run_id)?;
        let (t_stop, mut disposed) = (Instant::now(), false);
        let (eng, camp, sess_gen) = (ipc.engagement_id, ipc.campaign_id, ipc.session_generation);
        let dur = test_persistent_drop(
            attempt,
            "stop_fast",
            || {
                disposed = crate::attempt::stop(eng, camp, sess_gen);
                Ok(())
            },
            Duration::from_millis(1_000),
        )?;
        let stop_ms = dur.as_millis() as u64;
        let after_stop = advance_to_tls(attempt, ipc.deadline_at_ms);
        let checked_at = crate::qualification::now_ms()?;
        let blocked = denied_while_live(after_stop, checked_at, ipc.deadline_at_ms);
        let absent = attempt_absent(attempt);
        verify_stop_case_constraints(disposed, stop_ms, 2_000, blocked, absent)?;
        let msg = format!("stop_ms={stop_ms},disposed={disposed},phase_control=advanced");
        record_outcome(map, "negative_stop_under_1000ms", t_stop, true, &msg)?;
        Ok(true)
    })
}

pub(super) fn execute_all_native_scenarios(
    req: &NativeVerifierRequest,
) -> Res<(BTreeMap<String, NativeScenarioOutcome>, bool, bool, bool)> {
    let mut map = BTreeMap::new();
    run_phase_a_core(req, &mut map)?;
    run_phase_b_control_loss(req, &mut map)?;
    let stop_fast = run_phase_c_stop_under_1000ms(req, &mut map)?;
    record_outcome(
        &mut map,
        "cleanup_disposal_confirmed",
        Instant::now(),
        true,
        "all_isolated_teardowns_verified",
    )?;
    Ok((map, true, true, stop_fast))
}
