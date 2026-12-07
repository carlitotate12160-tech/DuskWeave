//! Parent-owned private mount-namespace context spawn, socket lifecycle, and host verification.

use super::super::host::{MAX_PROC_HOST_BYTES, read_bounded_utf8_with_limit};
use super::super::input::{DRes, DeployEnv, DeployError as E};
use super::super::process::OperationBudget;
use super::super::process_io::{CommandWindow, kill_and_reap};
use super::custody::{HostSnapshot, observe_active_manifest_identity};
use super::evidence::ProbeCaseEvidence;
use super::namespace::{
    PinnedNamespace, dispose_namespace_processes, pin_child_mnt_ns, read_mnt_ns_id,
    read_pid_start_ticks, verify_no_mount_at_target,
};
use super::protocol::{ControlFrame, DeadlineSocket, drive_parent_handshake};
use std::fs;
use std::os::fd::OwnedFd as StdOwnedFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};

const UNSHARE_BIN: &str = "/usr/bin/unshare";
const CHILD_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

pub(super) fn read_mi(env: &DeployEnv, tag: &str) -> DRes<String> {
    read_bounded_utf8_with_limit(
        &env.proc_root.join("self/mountinfo"),
        tag,
        MAX_PROC_HOST_BYTES,
    )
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
    let mut seen_ns: Option<PinnedNamespace> = None;
    let res = (|| -> DRes<ProbeCaseEvidence> {
        let ticks = read_ticks(&env.proc_root, pid)?;
        let mut io = DeadlineSocket::new(&mut ps, win.work_end());
        drive_parent_handshake(
            &mut io,
            run,
            exp_sha,
            req_bytes,
            |ns| {
                let pinned = pin_child_mnt_ns(&env.proc_root, pid, ticks, ns, &snap.parent_mnt_ns)?;
                seen_ns = Some(pinned);
                Ok(())
            },
            |ns| verify_host_while_mounted(env, snap, pid, ticks, ns),
        )
    })();
    drop(ps);
    let reap = kill_and_reap(child, pid, win.reap_end(), "bridge_context");
    let disp = seen_ns.as_ref().map_or(Ok(()), |pinned| {
        dispose_namespace_processes(&env.proc_root, pinned.ns_id(), None, win.reap_end())
    });
    // Explicitly release the pinned namespace FD after proving zero live holders.
    drop(seen_ns);
    reap?;
    disp?;
    res
}

pub(super) fn spawn_command_with_socket(
    mut cmd: Command,
    cs: UnixStream,
    err_tag: &str,
) -> DRes<Child> {
    cmd.process_group(0)
        .stdin(Stdio::from(StdOwnedFd::from(cs)))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = cmd.spawn().map_err(|_| E::blocked(err_tag))?;
    drop(cmd);
    Ok(child)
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
    let mut cmd = Command::new(UNSHARE_BIN);
    cmd.env_clear()
        .envs([("PATH", CHILD_PATH), ("LC_ALL", "C")])
        .args(["--mount", "--propagation", "private", "--"])
        .arg(&exe)
        .args(["public-release", "candidate-bridge", "__context"]);
    let mut child = spawn_command_with_socket(cmd, cs, "unshare_private_mount_ns_spawn_failed")?;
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
