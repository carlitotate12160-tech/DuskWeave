//! Fixed Docker/visudo subprocess execution and `psql` module registration.

mod psql;

use super::input::{DRes, DeployError};
#[cfg(test)]
pub(super) use super::process_io::REAP_GRACE;
#[cfg(test)]
pub(super) use super::process_io::{CommandWindow, run_bounded_cmd};
pub(super) use super::process_io::{OperationBudget, SubprocessOut, run_command_window};
pub(super) use psql::{
    EventsJoinKey, ReadonlyPsqlQuery, parse_execution_schema_out, run_psql_protected_stdin,
    run_psql_readonly_query,
};
#[cfg(test)]
pub(super) use psql::{classify_psql_script_output, psql_timeout_args};
use std::path::Path;
use std::process::{Command, Stdio};

const DOCKER_BIN: &str = "/usr/bin/docker";
const VISUDO_BIN: &str = "/usr/sbin/visudo";

fn clean_cmd(bin: &str, args: &[&str]) -> Command {
    let mut cmd = Command::new(bin);
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .args(args);
    cmd
}

pub(super) fn run_docker_status(args: &[&str], budget: OperationBudget) -> DRes<SubprocessOut> {
    let window = budget.command_window()?;
    run_command_window(clean_cmd(DOCKER_BIN, args), Stdio::null(), window, "docker")
}

pub(super) fn decode_docker_text(out: SubprocessOut) -> DRes<String> {
    if out.code != Some(0) {
        return Err(DeployError::refused("docker_command_nonzero"));
    }
    String::from_utf8(out.stdout).map_err(|_| DeployError::unknown("docker_output_non_utf8"))
}

pub(super) fn run_docker_text(args: &[&str], budget: OperationBudget) -> DRes<String> {
    decode_docker_text(run_docker_status(args, budget)?)
}

pub(super) fn check_visudo_exit(out: SubprocessOut) -> DRes<()> {
    if out.code != Some(0) {
        return Err(DeployError::refused("sudoers_syntax_invalid"));
    }
    Ok(())
}

pub(super) fn run_visudo_check(sudoers_path: &Path, budget: OperationBudget) -> DRes<()> {
    let window = budget.command_window()?;
    let path_str = sudoers_path.to_string_lossy();
    let out = run_command_window(
        clean_cmd(VISUDO_BIN, &["-cf", &path_str]),
        Stdio::null(),
        window,
        "visudo",
    )?;
    check_visudo_exit(out)
}

pub(super) fn check_docker_available_exit(out: SubprocessOut) -> DRes<()> {
    if out.code != Some(0) {
        return Err(DeployError::unknown("docker_daemon_unavailable"));
    }
    Ok(())
}

pub(super) fn docker_available_check(budget: OperationBudget) -> DRes<()> {
    check_docker_available_exit(run_docker_status(
        &["info", "--format", "{{.ServerVersion}}"],
        budget,
    )?)
}
