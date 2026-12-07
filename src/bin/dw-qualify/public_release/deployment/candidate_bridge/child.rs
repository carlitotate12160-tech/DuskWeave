//! Root-only internal child lifecycle, private mount view, request custody, and fixed core probe.

use super::super::super::custody::{
    CustodyCtx, confirm_unchanged, open_dir_nofollow, open_protected_file_in,
    read_protected_file_bytes,
};
use super::super::super::descriptor::{ErrorStatus, sha256_hex};
use super::super::super::{ErrorReport, emit_json, sanitize_process_env};
use super::super::binding::QualificationManifest;
use super::super::host::{CoreAccount, resolve_core_account};
use super::super::input::{DRes, DeployEnv, DeployError as E, MAX_MANIFEST_BYTES};
use super::super::process::{OperationBudget, run_command_window};
use super::super::process_io::{CommandWindow, SubprocessOut};
use super::context::read_mi;
use super::custody::{
    NEG_MANIFEST_LEAF, PROD_BRIDGE_REPORT_ROOT, REQ_NEGATIVE_LEAF, REQ_POSITIVE_LEAF,
    STOP_DSN_LEAF, load_preparation_docs, observe_active_manifest_identity,
};
use super::namespace::{
    dispose_namespace_processes, read_mnt_ns_id, read_pid_start_ticks,
    verify_all_private_propagation, verify_readonly_private_bind,
};
use super::probe::{
    MAX_PROBE_REQUEST_BYTES, binding_from_manifest, classify_negative_exit, classify_positive_exit,
    run_core_probe, verify_negative_manifest_copy, verify_probe_request_bytes,
};
use super::protocol::{
    BridgeCase, ControlFrame, ControlPayload, DeadlineSocket, read_frame, validate_child_run,
    write_frame,
};
use rustix::fd::{AsFd, OwnedFd};
use rustix::fs::fstat;
use rustix::net::sockopt::socket_peercred;
use rustix::process::{Pid, geteuid, getppid};
use std::io::Read;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Instant;

const MOUNT_BIN: &str = "/usr/bin/mount";

type MountReq<'a> = (&'a Path, &'a str, CommandWindow);
type ProbeReq<'a> = (&'a CoreAccount, &'a Path, &'a Path, CommandWindow);

trait ChildEffects {
    fn mount_ro_bind(&mut self, env: &DeployEnv, m: MountReq<'_>) -> DRes<String>;
    fn run_probe(&mut self, env: &DeployEnv, p: ProbeReq<'_>) -> DRes<SubprocessOut>;
    fn dispose_child_ns(&mut self, root: &Path, ns: &str, pid: u32, end: Instant) -> DRes<()>;
}

struct ProdChildEffects;

fn run_mount_step(args: &[&str], win: CommandWindow) -> DRes<()> {
    let mut cmd = Command::new(MOUNT_BIN);
    cmd.env_clear()
        .envs([("PATH", "/usr/bin:/bin"), ("LC_ALL", "C")])
        .args(args);
    if run_command_window(cmd, Stdio::null(), win, "mount")?.code != Some(0) {
        return Err(E::refused("private_bind_mount_failed"));
    }
    Ok(())
}

fn mount_ro_bind_prod(env: &DeployEnv, (src, exp_sha, win): MountReq<'_>) -> DRes<String> {
    let (s, t) = (
        src.to_string_lossy(),
        env.active_manifest_path.to_string_lossy(),
    );
    run_mount_step(&["--bind", &s, &t], win)?;
    run_mount_step(&["-o", "remount,bind,ro", &t], win)?;
    verify_readonly_private_bind(&read_mi(env, "child_mountinfo")?, &t)?;
    let v = observe_active_manifest_identity(env)?;
    (v.sha256 == exp_sha)
        .then_some(v.sha256)
        .ok_or_else(|| E::refused("child_viewed_manifest_mismatch"))
}

impl ChildEffects for ProdChildEffects {
    fn mount_ro_bind(&mut self, env: &DeployEnv, m: MountReq<'_>) -> DRes<String> {
        mount_ro_bind_prod(env, m)
    }

    fn run_probe(
        &mut self,
        env: &DeployEnv,
        (core, req, dsn, win): ProbeReq<'_>,
    ) -> DRes<SubprocessOut> {
        run_core_probe(&env.install_bin_dir.join("duskweave"), core, req, dsn, win)
    }

    fn dispose_child_ns(&mut self, root: &Path, ns: &str, pid: u32, end: Instant) -> DRes<()> {
        dispose_namespace_processes(root, ns, Some(pid), end)
    }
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

fn verify_request_gid(fd: &std::fs::File, core_gid: u32) -> DRes<()> {
    let st = fstat(fd.as_fd()).map_err(|_| E::refused("probe_request_stat_failed"))?;
    (st.st_gid == core_gid)
        .then_some(())
        .ok_or_else(|| E::refused("probe_request_group_mismatch"))
}

fn read_verified_request_bytes(
    pf: &mut super::super::super::custody::ProtectedFile,
    leaf: &str,
    ctx: CustodyCtx<'_>,
    core_gid: u32,
) -> DRes<Vec<u8>> {
    verify_request_gid(&pf.file, core_gid)?;
    let mut req_raw = Vec::with_capacity(pf.len as usize);
    (&mut pf.file)
        .take(pf.len + 1)
        .read_to_end(&mut req_raw)
        .map_err(|_| E::refused("probe_request_read_failed"))?;
    if req_raw.len() as u64 != pf.len {
        return Err(E::refused("probe_request_size_changed"));
    }
    confirm_unchanged(pf, leaf, ctx)?;
    verify_request_gid(&pf.file, core_gid)?;
    Ok(req_raw)
}

fn verify_child_request_file(
    cfd: &OwnedFd,
    leaf: &str,
    expected_uids: &[u32],
    core_gid: u32,
    m: &QualificationManifest,
) -> DRes<()> {
    let ctx = CustodyCtx::new(expected_uids, ErrorStatus::Refused);
    let mut pf = open_protected_file_in(
        cfd,
        leaf,
        ctx,
        Some(&[0o440]),
        MAX_PROBE_REQUEST_BYTES as u64,
    )?;
    let req_raw = read_verified_request_bytes(&mut pf, leaf, ctx, core_gid)?;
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
    verify_child_request_file(&cfd, leaf, &env.expected_uids, core.gid, &m)?;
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

fn is_valid_ns_ack(ack: &ControlFrame, op: &str, case: BridgeCase, cns: &str) -> bool {
    matches!(
        &ack.payload,
        ControlPayload::NamespaceAck { child_ns } if child_ns == cns
    ) && ack.ok_for(op, case)
}

fn verify_child_mount_isolation(env: &DeployEnv, pns: &str) -> DRes<String> {
    let cns = read_mnt_ns_id(&env.proc_root, None)?;
    if cns == pns {
        return Err(E::refused("child_mnt_ns_not_isolated"));
    }
    verify_all_private_propagation(&read_mi(env, "child_mountinfo")?)?;
    Ok(cns)
}

fn exchange_namespace_ack(
    io: &mut DeadlineSocket<'_>,
    op: &str,
    case: BridgeCase,
    cns: &str,
) -> DRes<()> {
    let nr = ControlPayload::NamespaceReady {
        child_ns: cns.to_owned(),
    };
    write_frame(io, &ControlFrame::new(op, case, nr))?;
    let ack = read_frame(io)?;
    if !is_valid_ns_ack(&ack, op, case, cns) {
        return Err(E::refused("child_namespace_ack_invalid"));
    }
    Ok(())
}

fn init_child_session(
    io: &mut DeadlineSocket<'_>,
    env: &DeployEnv,
) -> DRes<(String, BridgeCase, String, String)> {
    let (op, case, prep, pns) = validate_child_run(read_frame(io)?)?;
    let cns = verify_child_mount_isolation(env, &pns)?;
    exchange_namespace_ack(io, &op, case, &cns)?;
    Ok((op, case, prep, cns))
}

fn await_child_proceed(
    io: &mut DeadlineSocket<'_>,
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
    write_frame(io, &ControlFrame::new(op, case, vr))?;
    let pf = read_frame(io)?;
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
    ctx: (&str, CommandWindow),
    effects: &mut impl ChildEffects,
) -> DRes<ControlPayload> {
    let out = effects.run_probe(env, (core, paths.0, paths.1, ctx.1))?;
    let pid = std::process::id();
    effects.dispose_child_ns(&env.proc_root, ctx.0, pid, ctx.1.reap_end())?;
    let disposition = classify_case_exit(case, &out)?;
    let ticks = read_pid_start_ticks(&env.proc_root, pid)?;
    Ok(ControlPayload::Result {
        disposition,
        exit_code: out.code.unwrap_or(-1),
        pid,
        ticks,
    })
}

fn drive_child_mounted_probe(
    io: &mut DeadlineSocket<'_>,
    env: &DeployEnv,
    root: &Path,
    meta: (&str, BridgeCase, &str, &str),
    win: CommandWindow,
    effects: &mut impl ChildEffects,
) -> DRes<ControlPayload> {
    let (op, case, prep, cns) = meta;
    let (core, src, req, dsn, exp_sha) = resolve_child(env, root, op, case, prep)?;
    let manifest_sha = effects.mount_ro_bind(env, (&src, &exp_sha, win))?;
    await_child_proceed(io, op, case, cns, manifest_sha)?;
    run_and_classify_child_probe(env, case, &core, (&req, &dsn), (cns, win), effects)
}

fn execute_child_with(
    mut sock: UnixStream,
    env: &DeployEnv,
    root: &Path,
    b: OperationBudget,
    effects: &mut impl ChildEffects,
) -> DRes<()> {
    let win = b.command_window()?;
    let mut io = DeadlineSocket::new(&mut sock, win.work_end());
    let (op, case, prep, cns) = init_child_session(&mut io, env)?;
    let rf = drive_child_mounted_probe(&mut io, env, root, (&op, case, &prep, &cns), win, effects)?;
    io.check_deadline()?;
    write_frame(&mut io, &ControlFrame::new(&op, case, rf))?;
    let _ = sock.shutdown(Shutdown::Write);
    Ok(())
}

fn execute_child(sock: UnixStream, env: &DeployEnv, root: &Path) -> DRes<()> {
    execute_child_with(
        sock,
        env,
        root,
        OperationBudget::new(),
        &mut ProdChildEffects,
    )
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

#[cfg(test)]
#[path = "../../../../../../tests/dw_qualify/candidate_bridge/context_child.rs"]
mod tests;
