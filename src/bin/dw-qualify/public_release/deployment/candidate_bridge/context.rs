//! Root-only internal child, private mount view, parent/child execution, and fixed core probe.

use super::super::super::custody::{CustodyCtx, open_dir_nofollow, read_protected_file_bytes};
use super::super::super::descriptor::{ErrorStatus, sha256_hex};
use super::super::super::{ErrorReport, emit_json, sanitize_process_env};
use super::super::binding::QualificationManifest;
use super::super::host::{
    CoreAccount, MAX_PROC_HOST_BYTES, read_bounded_utf8_with_limit, resolve_core_account,
};
use super::super::input::{DRes, DeployEnv, DeployError as E, MAX_MANIFEST_BYTES};
use super::super::process::{OperationBudget, run_command_window};
use super::super::process_io::{CommandWindow, SubprocessOut, kill_and_reap};
use super::custody::{
    HostSnapshot, NEG_MANIFEST_LEAF, PROD_BRIDGE_REPORT_ROOT, REQ_NEGATIVE_LEAF, REQ_POSITIVE_LEAF,
    STOP_DSN_LEAF, load_preparation_docs, observe_active_manifest_identity,
};
use super::evidence::ProbeCaseEvidence;
use super::namespace::{
    dispose_namespace_processes, read_mnt_ns_id, read_pid_start_ticks,
    verify_all_private_propagation, verify_no_mount_at_target, verify_readonly_private_bind,
};
use super::probe::{
    MAX_PROBE_REQUEST_BYTES, binding_from_manifest, classify_negative_exit, classify_positive_exit,
    run_core_probe, verify_negative_manifest_copy, verify_probe_request_bytes,
};
use super::protocol::{
    BridgeCase, ControlFrame, ControlPayload, drive_parent_handshake, read_frame,
    validate_child_run, write_frame,
};
use rustix::fd::OwnedFd;
use rustix::net::sockopt::socket_peercred;
use rustix::process::{Pid, geteuid, getppid};
use std::fs;
use std::net::Shutdown;
use std::os::fd::OwnedFd as StdOwnedFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::time::Duration;

const UNSHARE_BIN: &str = "/usr/bin/unshare";
const MOUNT_BIN: &str = "/usr/bin/mount";
const CHILD_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

fn read_mi(env: &DeployEnv, tag: &str) -> DRes<String> {
    read_bounded_utf8_with_limit(
        &env.proc_root.join("self/mountinfo"),
        tag,
        MAX_PROC_HOST_BYTES,
    )
}

fn set_sock_to(s: &UnixStream, to: Duration) -> DRes<()> {
    s.set_read_timeout(Some(to))
        .and_then(|()| s.set_write_timeout(Some(to)))
        .map_err(|_| E::unknown("control_socket_timeout_failed"))
}

fn verify_host_while_mounted(
    env: &DeployEnv,
    snap: &HostSnapshot,
    pid: u32,
    ticks: u64,
    ns: &str,
) -> DRes<()> {
    let tgt = env.active_manifest_path.to_string_lossy();
    verify_no_mount_at_target(&read_mi(env, "parent_mountinfo")?, &tgt)?;
    let ok = [
        read_mnt_ns_id(&env.proc_root, None)? == snap.parent_mnt_ns,
        read_pid_start_ticks(&env.proc_root, pid)? == ticks,
        read_mnt_ns_id(&env.proc_root, Some(pid))? == ns,
        observe_active_manifest_identity(env)? == snap.active_manifest,
    ]
    .into_iter()
    .all(|v| v);
    ok.then_some(())
        .ok_or_else(|| E::unknown("context_concurrent_host_check_failed"))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn drive_spawned_context(
    child: &mut Child,
    mut ps: UnixStream,
    env: &DeployEnv,
    snap: &HostSnapshot,
    run: &ControlFrame,
    exp_sha: &str,
    req_bytes: usize,
    win: CommandWindow,
    read_ticks: impl FnOnce(&Path, u32) -> DRes<u64>,
) -> DRes<ProbeCaseEvidence> {
    let pid = child.id();
    let mut seen_ns = None;
    let res = (|| -> DRes<ProbeCaseEvidence> {
        let ticks = read_ticks(&env.proc_root, pid)?;
        drive_parent_handshake(&mut ps, run, exp_sha, req_bytes, |ns| {
            seen_ns = Some(ns.to_owned());
            verify_host_while_mounted(env, snap, pid, ticks, ns)
        })
    })();
    drop(ps);
    let reap = kill_and_reap(child, pid, win.reap_end(), "bridge_context");
    let disp = seen_ns.as_deref().map_or(Ok(()), |ns| {
        dispose_namespace_processes(&env.proc_root, ns, None, win.reap_end())
    });
    reap?;
    disp?;
    res
}

pub(super) fn run_private_context(
    env: &DeployEnv,
    snap: &HostSnapshot,
    run: &ControlFrame,
    exp_sha: &str,
    req_bytes: usize,
    b: OperationBudget,
) -> DRes<ProbeCaseEvidence> {
    let win = b.command_window()?;
    let exe =
        fs::read_link("/proc/self/exe").map_err(|_| E::unknown("bridge_self_exe_unavailable"))?;
    let (ps, cs) = UnixStream::pair().map_err(|_| E::unknown("control_socketpair_failed"))?;
    set_sock_to(&ps, win.remaining_work())?;
    let mut cmd = Command::new(UNSHARE_BIN);
    cmd.env_clear()
        .envs([("PATH", CHILD_PATH), ("LC_ALL", "C")])
        .args(["--mount", "--propagation", "private", "--"])
        .arg(&exe)
        .args(["public-release", "candidate-bridge", "__context"])
        .process_group(0)
        .stdin(Stdio::from(StdOwnedFd::from(cs)))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|_| E::blocked("unshare_private_mount_ns_spawn_failed"))?;
    drop(cmd);
    drive_spawned_context(
        &mut child,
        ps,
        env,
        snap,
        run,
        exp_sha,
        req_bytes,
        win,
        read_pid_start_ticks,
    )
}

fn run_mount_step(args: &[&str], b: OperationBudget) -> DRes<()> {
    let mut cmd = Command::new(MOUNT_BIN);
    cmd.env_clear()
        .envs([("PATH", "/usr/bin:/bin"), ("LC_ALL", "C")])
        .args(args);
    if run_command_window(cmd, Stdio::null(), b.command_window()?, "mount")?.code != Some(0) {
        return Err(E::refused("private_bind_mount_failed"));
    }
    Ok(())
}

fn mount_ro_bind(env: &DeployEnv, src: &Path, exp_sha: &str, b: OperationBudget) -> DRes<String> {
    let (s, t) = (
        src.to_string_lossy(),
        env.active_manifest_path.to_string_lossy(),
    );
    run_mount_step(&["--bind", &s, &t], b)?;
    run_mount_step(&["-o", "remount,bind,ro", &t], b)?;
    verify_readonly_private_bind(&read_mi(env, "child_mountinfo")?, &t)?;
    let v = observe_active_manifest_identity(env)?;
    (v.sha256 == exp_sha)
        .then_some(v.sha256)
        .ok_or_else(|| E::refused("child_viewed_manifest_mismatch"))
}

fn load_child_base(
    env: &DeployEnv,
    prep: &str,
) -> DRes<(QualificationManifest, String, CoreAccount)> {
    let rdir = open_dir_nofollow(&env.report_root, &env.expected_uids, &env.stop_at)?;
    let (_, _, cand, csha) = load_preparation_docs(&rdir, prep, env)?;
    let core = resolve_core_account(env)?;
    Ok((cand, csha, core))
}

fn select_case_manifest(
    env: &DeployEnv,
    cand: QualificationManifest,
    csha: String,
    cfd: &OwnedFd,
    cdir: &Path,
    c: BridgeCase,
) -> DRes<(QualificationManifest, PathBuf, &'static str, String)> {
    match c {
        BridgeCase::Positive => Ok((
            cand,
            env.report_root.join("candidate-manifest.json"),
            REQ_POSITIVE_LEAF,
            csha,
        )),
        BridgeCase::Negative => {
            let ctx = CustodyCtx::new(&env.expected_uids, ErrorStatus::Refused);
            let raw = read_protected_file_bytes(
                cfd,
                NEG_MANIFEST_LEAF,
                ctx,
                Some(&[0o400]),
                MAX_MANIFEST_BYTES,
            )?;
            Ok((
                verify_negative_manifest_copy(&cand, &raw)?,
                cdir.join(NEG_MANIFEST_LEAF),
                REQ_NEGATIVE_LEAF,
                sha256_hex(&raw),
            ))
        }
    }
}

fn verify_child_request_file(
    cfd: &OwnedFd,
    leaf: &str,
    core_uid: u32,
    m: &QualificationManifest,
) -> DRes<()> {
    let core_uids = [core_uid];
    let cctx = CustodyCtx::new(&core_uids, ErrorStatus::Refused);
    let req_raw =
        read_protected_file_bytes(cfd, leaf, cctx, Some(&[0o400]), MAX_PROBE_REQUEST_BYTES)?;
    verify_probe_request_bytes(&req_raw, &binding_from_manifest(m)?)?;
    Ok(())
}

fn resolve_child(
    env: &DeployEnv,
    root: &Path,
    op: &str,
    c: BridgeCase,
    prep: &str,
) -> DRes<(CoreAccount, PathBuf, PathBuf, PathBuf, String)> {
    let (cand, csha, core) = load_child_base(env, prep)?;
    let cdir = root.join("operations").join(op).join("context");
    let cfd = open_dir_nofollow(&cdir, &env.expected_uids, &env.stop_at)?;
    let (m, src, leaf, sha) = select_case_manifest(env, cand, csha, &cfd, &cdir, c)?;
    verify_child_request_file(&cfd, leaf, core.uid, &m)?;
    Ok((core, src, cdir.join(leaf), cdir.join(STOP_DSN_LEAF), sha))
}

fn is_valid_proceed(pf: &ControlFrame, op: &str, case: BridgeCase) -> bool {
    matches!(
        pf.payload,
        ControlPayload::Proceed {
            host_unchanged: true
        }
    ) && pf.ok_for(op, case)
}

fn verify_child_mount_isolation(env: &DeployEnv, pns: &str) -> DRes<String> {
    let cns = read_mnt_ns_id(&env.proc_root, None)?;
    if cns == pns {
        return Err(E::refused("child_mnt_ns_not_isolated"));
    }
    verify_all_private_propagation(&read_mi(env, "child_mountinfo")?)?;
    Ok(cns)
}

fn init_child_session(
    sock: &mut UnixStream,
    env: &DeployEnv,
    b: OperationBudget,
) -> DRes<(CommandWindow, String, BridgeCase, String, String)> {
    let win = b.command_window()?;
    set_sock_to(sock, win.remaining_work())?;
    let (op, case, prep, pns) = validate_child_run(read_frame(sock)?)?;
    let cns = verify_child_mount_isolation(env, &pns)?;
    Ok((win, op, case, prep, cns))
}

fn await_child_proceed(
    sock: &mut UnixStream,
    op: &str,
    case: BridgeCase,
    cns: &str,
    manifest_sha: String,
) -> DRes<()> {
    let vr = ControlPayload::ViewReady {
        child_ns: cns.to_owned(),
        manifest_sha,
        ro: true,
        private: true,
    };
    write_frame(sock, &ControlFrame::new(op, case, vr))?;
    let pf = read_frame(sock)?;
    if !is_valid_proceed(&pf, op, case) {
        return Err(E::refused("child_proceed_invalid"));
    }
    Ok(())
}

fn classify_case_exit(case: BridgeCase, out: &SubprocessOut) -> DRes<String> {
    match case {
        BridgeCase::Positive => classify_positive_exit(out),
        BridgeCase::Negative => classify_negative_exit(out),
    }
}

fn run_and_classify_child_probe(
    env: &DeployEnv,
    case: BridgeCase,
    core: &CoreAccount,
    paths: (&Path, &Path),
    ctx: (&str, OperationBudget, CommandWindow),
) -> DRes<ControlPayload> {
    let bin = env.install_bin_dir.join("duskweave");
    let out = run_core_probe(&bin, core, paths.0, paths.1, ctx.1)?;
    let pid = std::process::id();
    dispose_namespace_processes(&env.proc_root, ctx.0, Some(pid), ctx.2.reap_end())?;
    let disposition = classify_case_exit(case, &out)?;
    let ticks = read_pid_start_ticks(&env.proc_root, pid)?;
    Ok(ControlPayload::Result {
        disposition,
        exit_code: out.code.unwrap_or(-1),
        pid,
        ticks,
    })
}

fn execute_child(mut sock: UnixStream, env: &DeployEnv, root: &Path) -> DRes<()> {
    let b = OperationBudget::new();
    let (win, op, case, prep, cns) = init_child_session(&mut sock, env, b)?;
    let (core, src, req, dsn, exp_sha) = resolve_child(env, root, &op, case, &prep)?;
    let manifest_sha = mount_ro_bind(env, &src, &exp_sha, b)?;
    await_child_proceed(&mut sock, &op, case, &cns, manifest_sha)?;
    let rf = run_and_classify_child_probe(env, case, &core, (&req, &dsn), (&cns, b, win))?;
    write_frame(&mut sock, &ControlFrame::new(&op, case, rf))?;
    let _ = sock.shutdown(Shutdown::Write);
    Ok(())
}

pub(super) fn verify_peer_credentials(peer: rustix::net::UCred, ppid: Option<Pid>) -> DRes<()> {
    (peer.uid.as_raw() == 0 && Some(peer.pid) == ppid)
        .then_some(())
        .ok_or_else(|| E::refused("internal_context_channel_invalid"))
}

fn accept_context_socket(args: &[&str]) -> Result<UnixStream, &'static str> {
    if !args.is_empty() {
        return Err("internal_context_unexpected_args");
    }
    if sanitize_process_env().is_err() {
        return Err("internal_context_forbidden_env");
    }
    if geteuid().as_raw() != 0 {
        return Err("root_euid_required");
    }
    let s = rustix::io::dup(std::io::stdin())
        .map(UnixStream::from)
        .map_err(|_| "internal_context_channel_invalid")?;
    let peer = socket_peercred(&s).map_err(|_| "internal_context_channel_invalid")?;
    verify_peer_credentials(peer, getppid()).map_err(|_| "internal_context_channel_invalid")?;
    Ok(s)
}

pub(super) fn run_internal_context_cli(args: &[&str]) -> ExitCode {
    let sock = match accept_context_socket(args) {
        Ok(s) => s,
        Err(reason) => {
            emit_json(&ErrorReport {
                status: "REFUSED",
                reason,
            });
            return ExitCode::from(2);
        }
    };
    match execute_child(
        sock,
        &DeployEnv::production(),
        Path::new(PROD_BRIDGE_REPORT_ROOT),
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::from(1),
    }
}
