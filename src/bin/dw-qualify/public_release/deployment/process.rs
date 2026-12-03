//! Fixed Docker/psql subprocess execution with protected-file stdin, bounded capture, and reap.

use super::super::custody::open_dir_nofollow;
use super::input::{DRes, DeployError};
use super::process_io::SubprocessOut;
pub(super) use super::process_io::run_bounded_cmd;
use rustix::fs::{Mode, OFlags, ResolveFlags, fchmod, fstat, openat2, unlinkat};
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const DOCKER_BIN: &str = "/usr/bin/docker";
const VISUDO_BIN: &str = "/usr/sbin/visudo";
pub(super) const OPERATION_CEILING: Duration = Duration::from_secs(1200);
pub(super) const CHILD_CEILING: Duration = Duration::from_secs(60);
pub(super) const REAP_GRACE: Duration = Duration::from_secs(1);

#[derive(Clone, Copy)]
pub(super) struct OperationBudget {
    deadline: Instant,
    child_cap: Duration,
    reap_grace: Duration,
}

impl OperationBudget {
    pub(super) fn new() -> Self {
        Self {
            deadline: Instant::now() + OPERATION_CEILING,
            child_cap: CHILD_CEILING,
            reap_grace: REAP_GRACE,
        }
    }

    #[cfg(test)]
    pub(super) fn with_caps(total: Duration, child: Duration, reap: Duration) -> Self {
        Self {
            deadline: Instant::now() + total,
            child_cap: child,
            reap_grace: reap,
        }
    }

    pub(super) fn child_timeout(self) -> DRes<Duration> {
        let rem = self.deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(DeployError::unknown("operation_deadline_exceeded"));
        }
        Ok(rem.min(self.child_cap))
    }
}

fn clean_cmd(bin: &str, args: &[&str]) -> Command {
    let mut cmd = Command::new(bin);
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .args(args);
    cmd
}

pub(super) fn run_docker_status(args: &[&str], budget: OperationBudget) -> DRes<SubprocessOut> {
    let timeout = budget.child_timeout()?;
    run_bounded_cmd(
        clean_cmd(DOCKER_BIN, args),
        Stdio::null(),
        timeout,
        budget.reap_grace,
        "docker",
    )
}

pub(super) fn run_docker_text(args: &[&str], budget: OperationBudget) -> DRes<String> {
    let out = run_docker_status(args, budget)?;
    if out.code != Some(0) {
        return Err(DeployError::refused("docker_command_nonzero"));
    }
    String::from_utf8(out.stdout).map_err(|_| DeployError::unknown("docker_output_non_utf8"))
}

pub(super) fn run_visudo_check(sudoers_path: &Path, budget: OperationBudget) -> DRes<()> {
    let timeout = budget.child_timeout()?;
    let path_str = sudoers_path.to_string_lossy();
    let out = run_bounded_cmd(
        clean_cmd(VISUDO_BIN, &["-cf", &path_str]),
        Stdio::null(),
        timeout,
        budget.reap_grace,
        "visudo",
    )?;
    if out.code != Some(0) {
        return Err(DeployError::refused("sudoers_syntax_invalid"));
    }
    Ok(())
}

fn create_unlinked_sql_tmp(scratch_dir: &Path, uids: &[u32], stop_at: &Path) -> DRes<File> {
    let dir_fd = open_dir_nofollow(scratch_dir, uids, stop_at)?;
    let name = format!(
        ".dw-psql-stdin-{}-{}.sql",
        std::process::id(),
        super::input::os_random_hex(6)?
    );
    let flags = OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
    let res_flags = ResolveFlags::BENEATH.union(ResolveFlags::NO_SYMLINKS);
    let fd = openat2(
        &dir_fd,
        name.as_bytes(),
        flags,
        Mode::from_bits_truncate(0o400),
        res_flags,
    )
    .map_err(|_| DeployError::unknown("psql_stdin_file_create_failed"))?;
    if unlinkat(&dir_fd, name.as_bytes(), rustix::fs::AtFlags::empty()).is_err() {
        return Err(DeployError::unknown("psql_stdin_unlink_failed"));
    }
    Ok(File::from(fd))
}

fn populate_and_verify_sql_tmp(mut file: File, sql: &str, uids: &[u32]) -> DRes<File> {
    file.write_all(sql.as_bytes())
        .and_then(|()| file.seek(SeekFrom::Start(0)).map(|_| ()))
        .map_err(|_| DeployError::unknown("psql_stdin_write_failed"))?;
    fchmod(&file, Mode::from_bits_truncate(0o400))
        .map_err(|_| DeployError::unknown("psql_stdin_chmod_failed"))?;
    let st = fstat(&file).map_err(|_| DeployError::unknown("psql_stdin_stat_failed"))?;
    if (!uids.contains(&st.st_uid), st.st_mode & 0o7777) != (false, 0o400) {
        return Err(DeployError::refused("psql_stdin_custody_invalid"));
    }
    Ok(file)
}

fn open_protected_sql_stdin(
    scratch_dir: &Path,
    uids: &[u32],
    stop_at: &Path,
    sql: &str,
) -> DRes<File> {
    let file = create_unlinked_sql_tmp(scratch_dir, uids, stop_at)?;
    populate_and_verify_sql_tmp(file, sql, uids)
}

pub(super) fn run_psql_protected_stdin(
    container: &str,
    database: &str,
    sql: &str,
    scratch_dir: &Path,
    uids: &[u32],
    stop_at: &Path,
    budget: OperationBudget,
) -> DRes<String> {
    let timeout = budget.child_timeout()?;
    let stdin_file = open_protected_sql_stdin(scratch_dir, uids, stop_at, sql)?;
    let args = [
        "exec",
        "-i",
        container,
        "psql",
        "-X",
        "-U",
        "postgres",
        "-d",
        database,
        "-v",
        "ON_ERROR_STOP=1",
        "-At",
        "-f",
        "-",
    ];
    let out = run_bounded_cmd(
        clean_cmd(DOCKER_BIN, &args),
        Stdio::from(stdin_file),
        timeout,
        budget.reap_grace,
        "psql",
    )?;
    if out.code != Some(0) {
        return Err(DeployError::unknown("psql_command_failed"));
    }
    String::from_utf8(out.stdout).map_err(|_| DeployError::unknown("psql_output_non_utf8"))
}

pub(super) fn docker_available_check(budget: OperationBudget) -> DRes<()> {
    let out = run_docker_status(&["info", "--format", "{{.ServerVersion}}"], budget)?;
    if out.code != Some(0) {
        return Err(DeployError::unknown("docker_daemon_unavailable"));
    }
    Ok(())
}
