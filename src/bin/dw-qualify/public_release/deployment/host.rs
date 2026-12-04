//! Read-only host account, sinks, sudoers, and directory custody checks.

use super::super::custody::{CustodyCtx, open_dir_nofollow, validate_dir_stat};
use super::super::descriptor::ErrorStatus;
use super::files::read_protected_path_bytes;
use super::input::{DRes, DeployEnv, DeployError, EXPECTED_LIVE_DNS_OWNER};
use super::process::{OperationBudget, run_visudo_check};
use rustix::fs::{AtFlags, CWD, FileType, Mode, OFlags, ResolveFlags, fstat, openat2, statat};
use rustix::io::Errno;
use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use uuid::Uuid;

pub(super) struct HostPgBridge;

const FORBIDDEN_CORE_GROUPS: [&str; 5] = ["root", "sudo", "docker", "adm", "lxd"];
pub(super) const MAX_PASSWD_GROUP_BYTES: usize = 1_048_576;
pub(super) const MAX_PROC_HOST_BYTES: usize = 65_536;

#[derive(Debug, Clone)]
pub(super) struct CoreAccount {
    pub uid: u32,
    pub gid: u32,
}

#[derive(Debug, Clone)]
pub(super) struct HostSinks {
    pub core: CoreAccount,
    pub boot_id: Uuid,
}

pub(super) fn read_bounded_utf8_with_limit(path: &Path, tag: &str, limit: usize) -> DRes<String> {
    let fd = openat2(
        CWD,
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
        ResolveFlags::empty(),
    )
    .map_err(|e| {
        if e == Errno::LOOP {
            DeployError::refused(format!("{tag}_not_regular"))
        } else {
            DeployError::refused(format!("{tag}_missing"))
        }
    })?;
    let st = fstat(&fd).map_err(|_| DeployError::refused(format!("{tag}_read_failed")))?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return Err(DeployError::refused(format!("{tag}_not_regular")));
    }
    let mut buf = Vec::new();
    File::from(fd)
        .take((limit + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|_| DeployError::refused(format!("{tag}_read_failed")))?;
    if buf.len() > limit {
        return Err(DeployError::refused(format!("{tag}_oversize")));
    }
    String::from_utf8(buf).map_err(|_| DeployError::refused(format!("{tag}_read_failed")))
}

fn read_bounded_utf8(path: &Path, tag: &str) -> DRes<String> {
    read_bounded_utf8_with_limit(path, tag, MAX_PASSWD_GROUP_BYTES)
}

fn parse_passwd_entry<'a>(text: &'a str, name: &str) -> DRes<(u32, u32, &'a str)> {
    for line in text.lines() {
        let mut cols = line.split(':');
        let (Some(u), Some(_), Some(uid_s), Some(gid_s)) =
            (cols.next(), cols.next(), cols.next(), cols.next())
        else {
            continue;
        };
        if u == name {
            let uid = uid_s
                .parse::<u32>()
                .map_err(|_| DeployError::refused("core_account_uid_parse_failed"))?;
            let gid = gid_s
                .parse::<u32>()
                .map_err(|_| DeployError::refused("core_account_gid_parse_failed"))?;
            return Ok((uid, gid, u));
        }
    }
    Err(DeployError::refused("core_account_missing"))
}

fn collect_forbidden_gids(group_text: &str) -> BTreeSet<u32> {
    let mut forbidden = BTreeSet::new();
    for line in group_text.lines() {
        let mut cols = line.split(':');
        let (Some(gname), Some(_), Some(gid_s), Some(_)) =
            (cols.next(), cols.next(), cols.next(), cols.next())
        else {
            continue;
        };
        if FORBIDDEN_CORE_GROUPS.contains(&gname)
            && let Ok(gid) = gid_s.parse::<u32>()
        {
            forbidden.insert(gid);
        }
    }
    forbidden
}

fn check_core_group_line(
    line: &str,
    core_name: &str,
    core_gid: u32,
    forbidden_gids: &BTreeSet<u32>,
) -> DRes<bool> {
    let mut cols = line.split(':');
    let (Some(gname), Some(_), Some(gid_s), Some(members)) =
        (cols.next(), cols.next(), cols.next(), cols.next())
    else {
        return Ok(false);
    };
    let gid = gid_s.parse::<u32>().ok();
    let is_primary = gid == Some(core_gid);
    let is_member = members.split(',').any(|m| m == core_name);
    let is_forbidden =
        FORBIDDEN_CORE_GROUPS.contains(&gname) || gid.is_some_and(|g| forbidden_gids.contains(&g));
    if (is_primary || is_member) && is_forbidden {
        return Err(DeployError::refused("core_account_forbidden_group"));
    }
    Ok(is_primary)
}

fn check_core_groups(group_text: &str, core_name: &str, core_gid: u32) -> DRes<()> {
    let forbidden_gids = collect_forbidden_gids(group_text);
    let mut saw_primary = false;
    for line in group_text.lines() {
        saw_primary |= check_core_group_line(line, core_name, core_gid, &forbidden_gids)?;
    }
    if !saw_primary {
        return Err(DeployError::refused("core_account_primary_group_missing"));
    }
    Ok(())
}

fn parse_core_uid(env: &DeployEnv) -> DRes<u32> {
    let raw = read_protected_path_bytes(
        &env.core_uid_path,
        &env.expected_uids,
        &env.stop_at,
        Some(&[0o400]),
        64,
        ErrorStatus::Refused,
    )?;
    let uid_text = std::str::from_utf8(&raw)
        .map_err(|_| DeployError::refused("core_account_uid_invalid"))?
        .trim();
    uid_text
        .parse()
        .ok()
        .filter(|&u| u > 0)
        .ok_or_else(|| DeployError::refused("core_account_uid_invalid"))
}

fn verify_core_passwd_and_groups(env: &DeployEnv, uid: u32) -> DRes<u32> {
    let passwd = read_bounded_utf8(&env.passwd_path, "passwd")?;
    let (pw_uid, pw_gid, _) = parse_passwd_entry(&passwd, &env.core_account_name)?;
    if (pw_uid, pw_gid == 0) != (uid, false) {
        return Err(DeployError::refused("core_account_mismatch"));
    }
    let groups = read_bounded_utf8(&env.group_path, "group")?;
    check_core_groups(&groups, &env.core_account_name, pw_gid)?;
    Ok(pw_gid)
}

pub(super) fn resolve_core_account(env: &DeployEnv) -> DRes<CoreAccount> {
    let uid = parse_core_uid(env)?;
    let gid = verify_core_passwd_and_groups(env, uid)?;
    Ok(CoreAccount { uid, gid })
}

pub(super) fn verify_sudoers(env: &DeployEnv, budget: OperationBudget) -> DRes<()> {
    let raw = read_protected_path_bytes(
        &env.sudoers_path,
        &env.expected_uids,
        &env.stop_at,
        Some(&[0o400, 0o440]),
        4096,
        ErrorStatus::Refused,
    )?;
    let text =
        std::str::from_utf8(&raw).map_err(|_| DeployError::refused("sudoers_policy_non_utf8"))?;
    if text != env.expected_sudoers {
        return Err(DeployError::refused("sudoers_policy_mismatch"));
    }
    if env.verify_visudo {
        run_visudo_check(&env.sudoers_path, budget)?;
    }
    Ok(())
}

fn open_host_dir_parent<'a>(
    path: &'a Path,
    ancestor_uids: &[u32],
    stop_at: &Path,
) -> DRes<(rustix::fd::OwnedFd, &'a str)> {
    let parent = path
        .parent()
        .ok_or_else(|| DeployError::refused("host_dir_missing_parent"))?;
    let leaf = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| DeployError::refused("host_dir_invalid_leaf"))?;
    let parent_fd = open_dir_nofollow(parent, ancestor_uids, stop_at)?;
    Ok((parent_fd, leaf))
}

fn stat_optional_host_dir<'a>(
    path: &'a Path,
    ancestor_uids: &[u32],
    stop_at: &Path,
    optional: bool,
) -> DRes<Option<(&'a str, rustix::fs::Stat)>> {
    let (parent_fd, leaf) = open_host_dir_parent(path, ancestor_uids, stop_at)?;
    match statat(&parent_fd, leaf, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(s) => Ok(Some((leaf, s))),
        Err(Errno::NOENT) if optional => Ok(None),
        Err(_) => Err(DeployError::refused(format!("host_dir_unqualified:{leaf}"))),
    }
}

fn check_host_dir(
    path: &Path,
    owner_uid: u32,
    expected_mode: u32,
    ancestor_uids: &[u32],
    stop_at: &Path,
    optional: bool,
) -> DRes<()> {
    let Some((leaf, st)) = stat_optional_host_dir(path, ancestor_uids, stop_at, optional)? else {
        return Ok(());
    };
    validate_dir_stat(&st, CustodyCtx::new(&[owner_uid], ErrorStatus::Refused))?;
    if (st.st_mode & 0o7777) != expected_mode {
        return Err(DeployError::refused(format!(
            "host_dir_owner_or_mode:{leaf}"
        )));
    }
    Ok(())
}

pub(super) fn observe_boot_id(env: &DeployEnv) -> DRes<Uuid> {
    let boot_raw = read_bounded_utf8_with_limit(
        &env.proc_root.join("sys/kernel/random/boot_id"),
        "boot_id",
        MAX_PROC_HOST_BYTES,
    )?;
    let id = Uuid::parse_str(boot_raw.trim())
        .map_err(|_| DeployError::refused("invalid_host_boot_id"))?;
    if id.is_nil() {
        return Err(DeployError::refused("invalid_host_boot_id"));
    }
    Ok(id)
}

fn verify_proc_core_sinks(env: &DeployEnv) -> DRes<()> {
    let swaps = read_bounded_utf8_with_limit(
        &env.proc_root.join("swaps"),
        "proc_swaps",
        MAX_PROC_HOST_BYTES,
    )?;
    if swaps.lines().filter(|l| !l.trim().is_empty()).count() > 1 {
        return Err(DeployError::refused("active_swap_detected"));
    }
    let core_pat = read_bounded_utf8_with_limit(
        &env.proc_root.join("sys/kernel/core_pattern"),
        "core_pattern",
        MAX_PROC_HOST_BYTES,
    )?;
    let suid_dump = read_bounded_utf8_with_limit(
        &env.proc_root.join("sys/fs/suid_dumpable"),
        "suid_dumpable",
        MAX_PROC_HOST_BYTES,
    )?;
    if (core_pat.trim_end_matches('\n'), suid_dump.trim()) != ("|/bin/false", "0") {
        return Err(DeployError::refused("unsafe_host_core_sink"));
    }
    Ok(())
}

fn verify_live_dns_owner(env: &DeployEnv) -> DRes<()> {
    let owner_raw = read_protected_path_bytes(
        &env.live_dns_owner_path,
        &env.expected_uids,
        &env.stop_at,
        Some(&[0o400]),
        128,
        ErrorStatus::Refused,
    )?;
    let owner_text = std::str::from_utf8(&owner_raw)
        .map_err(|_| DeployError::refused("live_dns_owner_mismatch"))?;
    if owner_text.trim_end_matches('\n') != EXPECTED_LIVE_DNS_OWNER {
        return Err(DeployError::refused("live_dns_owner_mismatch"));
    }
    Ok(())
}

fn verify_host_dirs_and_sudoers(
    env: &DeployEnv,
    core_uid: u32,
    budget: OperationBudget,
) -> DRes<()> {
    check_host_dir(
        &env.control_root,
        core_uid,
        0o700,
        &env.expected_uids,
        &env.stop_at,
        false,
    )?;
    check_host_dir(
        &env.launcher_root,
        env.expected_uids[0],
        0o700,
        &env.expected_uids,
        &env.stop_at,
        true,
    )?;
    open_dir_nofollow(&env.install_bin_dir, &env.expected_uids, &env.stop_at)?;
    verify_sudoers(env, budget)
}

pub(super) fn observe_host_sinks(env: &DeployEnv, budget: OperationBudget) -> DRes<HostSinks> {
    let core = resolve_core_account(env)?;
    let boot_id = observe_boot_id(env)?;
    verify_proc_core_sinks(env)?;
    verify_live_dns_owner(env)?;
    verify_host_dirs_and_sudoers(env, core.uid, budget)?;
    Ok(HostSinks { core, boot_id })
}
