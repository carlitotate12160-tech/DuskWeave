//! Exact libtest selection, bounded root/phase child launcher, one-use witness, and LLVM profile custody.

use super::super::input::os_random_hex;
use super::super::process::{REAP_GRACE, run_bounded_cmd};
use super::deployment_resources::OwnedTempDir;
use rustix::fs::Mode;
use rustix::process::geteuid;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const FIXED_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
const WITNESS_PATH_ENV: &str = "TEST_PDC_WITNESS_PATH";
const WITNESS_TOKEN_ENV: &str = "TEST_PDC_WITNESS_TOKEN";
const WITNESS_SCENARIO_ENV: &str = "TEST_PDC_WITNESS_SCENARIO";
const CHILD_TIMEOUT: Duration = Duration::from_secs(240);
const LIST_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct CompletionWitness {
    scenario: String,
    token: String,
    pid: u32,
}

pub(super) struct ChildRunSpec<'a> {
    pub exact_name: &'a str,
    pub label: &'a str,
    pub use_sudo: bool,
    pub extra_env: &'a [(&'a str, &'a str)],
    pub timeout: Duration,
}

pub(super) fn canonical_test_name(module_path_str: &str, fn_name: &str) -> String {
    let trimmed = module_path_str
        .strip_prefix("dw_qualify::")
        .unwrap_or(module_path_str);
    format!("{trimmed}::{fn_name}")
}

pub(super) fn list_libtest_inventory(exe: &Path) -> Result<Vec<String>, String> {
    let mut cmd = Command::new(exe);
    cmd.env_clear()
        .env("PATH", FIXED_PATH)
        .args(["--list", "--format", "terse"]);
    let out = run_bounded_cmd(cmd, Stdio::null(), LIST_TIMEOUT, REAP_GRACE, "libtest_list")
        .map_err(|e| format!("inventory_list_failed:{}", e.reason))?;
    if out.code != Some(0) {
        return Err(format!("inventory_list_exit:{:?}", out.code));
    }
    let text = String::from_utf8(out.stdout).map_err(|_| "inventory_list_non_utf8".to_owned())?;
    let tests = text
        .lines()
        .filter_map(|line| line.strip_suffix(": test"))
        .map(str::to_owned)
        .collect();
    Ok(tests)
}

pub(super) fn resolve_exact_test_name(exe: &Path, expected_name: &str) -> Result<String, String> {
    let inventory = list_libtest_inventory(exe)?;
    let matches: Vec<&String> = inventory
        .iter()
        .filter(|name| name.as_str() == expected_name)
        .collect();
    if matches.len() != 1 {
        return Err(format!(
            "exact_test_selection_mismatch:{expected_name}:matched={}",
            matches.len()
        ));
    }
    Ok(matches[0].clone())
}

pub(super) fn derive_child_profile_path(label: &str) -> Option<(PathBuf, PathBuf, String)> {
    let parent_prof = std::env::var("LLVM_PROFILE_FILE").ok()?;
    let path = PathBuf::from(&parent_prof);
    let dir = path.parent()?.to_path_buf();
    let file_name = path.file_name()?.to_str()?;
    let base = file_name.strip_suffix(".profraw").unwrap_or(file_name);
    let prefix = base.split('%').next().unwrap_or(base);
    let token = os_random_hex(6).expect("profile token");
    let child_file = dir.join(format!("{prefix}sub-{label}-{token}.profraw"));
    Some((child_file, dir, prefix.to_owned()))
}

fn check_child_profile_path(
    child_path: &Path,
    expected_dir: &Path,
    expected_prefix: &str,
) -> Result<(), String> {
    let name = child_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "child_profile_name_invalid".to_owned())?;
    let matches_merge_set = (
        child_path.parent(),
        name.starts_with(expected_prefix),
        name.ends_with(".profraw"),
    ) == (Some(expected_dir), true, true);
    if !matches_merge_set {
        return Err("child_profile_outside_merge_set".to_owned());
    }
    Ok(())
}

pub(super) fn verify_child_profile(
    prof: Option<&(PathBuf, PathBuf, String)>,
) -> Result<(), String> {
    let Some((child_path, expected_dir, expected_prefix)) = prof else {
        return Ok(());
    };
    check_child_profile_path(child_path, expected_dir, expected_prefix)?;
    let meta = fs::metadata(child_path)
        .map_err(|e| format!("child_profile_missing:{}:{e}", child_path.display()))?;
    if (!meta.is_file(), meta.len() == 0) != (false, false) {
        return Err(format!("child_profile_empty:{}", child_path.display()));
    }
    if geteuid().as_raw() == 0 {
        let _ = fs::set_permissions(child_path, fs::Permissions::from_mode(0o644));
    }
    File::open(child_path)
        .map_err(|e| format!("child_profile_unreadable:{}:{e}", child_path.display()))?;
    Ok(())
}

pub(super) fn emit_completion_witness(expected_scenario: &str) {
    let witness_path =
        std::env::var(WITNESS_PATH_ENV).expect("missing TEST_PDC_WITNESS_PATH in child");
    let token = std::env::var(WITNESS_TOKEN_ENV).expect("missing TEST_PDC_WITNESS_TOKEN in child");
    let scenario =
        std::env::var(WITNESS_SCENARIO_ENV).expect("missing TEST_PDC_WITNESS_SCENARIO in child");
    assert_eq!(
        scenario, expected_scenario,
        "witness scenario mismatch in child"
    );
    let doc = CompletionWitness {
        scenario,
        token,
        pid: std::process::id(),
    };
    let bytes = serde_json::to_vec(&doc).expect("serialize witness");
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&witness_path)
        .expect("exclusive create completion witness");
    f.write_all(&bytes).expect("write witness");
    f.set_permissions(fs::Permissions::from_mode(0o644))
        .expect("chmod witness");
    f.sync_all().expect("sync witness");
}

fn verify_completion_witness(
    witness_path: &Path,
    expected_scenario: &str,
    expected_token: &str,
) -> Result<u32, String> {
    let raw = fs::read(witness_path).map_err(|e| format!("missing_or_unreadable_witness:{e}"))?;
    let parsed: CompletionWitness =
        serde_json::from_slice(&raw).map_err(|e| format!("malformed_witness:{e}"))?;
    if parsed.scenario != expected_scenario {
        return Err(format!(
            "witness_scenario_mismatch:expected={expected_scenario}:got={}",
            parsed.scenario
        ));
    }
    if parsed.token != expected_token {
        return Err("witness_token_mismatch".to_owned());
    }
    if parsed.pid == 0 {
        return Err("witness_pid_invalid".to_owned());
    }
    let _ = fs::remove_file(witness_path);
    Ok(parsed.pid)
}

fn verify_sudo_ready() -> Result<(), String> {
    let mut cmd = Command::new("/usr/bin/sudo");
    cmd.env_clear().env("PATH", FIXED_PATH).args(["-n", "true"]);
    let out = run_bounded_cmd(
        cmd,
        Stdio::null(),
        Duration::from_secs(5),
        REAP_GRACE,
        "sudo_check",
    )
    .map_err(|e| format!("sudo_check_failed:{}", e.reason))?;
    if out.code != Some(0) {
        return Err(
            "missing prerequisite: noninteractive `/usr/bin/sudo -n` root access".to_owned(),
        );
    }
    Ok(())
}

fn build_child_command(
    exe: &Path,
    spec: &ChildRunSpec<'_>,
    witness_path: &Path,
    token: &str,
    prof_path: Option<&Path>,
) -> Command {
    let mut cmd = if spec.use_sudo {
        let mut c = Command::new("/usr/bin/sudo");
        c.args(["-n", "/usr/bin/env", "-i"]);
        c
    } else {
        let mut c = Command::new("/usr/bin/env");
        c.arg("-i");
        c
    };
    cmd.env_clear().env("PATH", FIXED_PATH);
    cmd.arg(format!("PATH={FIXED_PATH}"))
        .arg("RUST_TEST_THREADS=1")
        .arg(format!("{WITNESS_PATH_ENV}={}", witness_path.display()))
        .arg(format!("{WITNESS_TOKEN_ENV}={token}"))
        .arg(format!("{WITNESS_SCENARIO_ENV}={}", spec.exact_name));
    if let Some(p) = prof_path {
        cmd.arg(format!("LLVM_PROFILE_FILE={}", p.display()));
    }
    for (k, v) in spec.extra_env {
        cmd.arg(format!("{k}={v}"));
    }
    cmd.arg(exe)
        .args(["--exact", spec.exact_name, "--nocapture"]);
    cmd
}

fn kill_child_group_and_reap(child: &mut std::process::Child, pgid: u32) {
    if let Some(pid) = i32::try_from(pgid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn run_test_child_bounded(
    mut cmd: Command,
    timeout: Duration,
    label: &str,
) -> Result<(Option<i32>, String, String), String> {
    use std::os::unix::process::CommandExt;
    use std::time::Instant;
    cmd.process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("child_spawn_failed:{label}:{e}"))?;
    let pgid = child.id();
    let deadline = Instant::now() + timeout;
    loop {
        if child
            .try_wait()
            .map_err(|e| format!("child_wait_failed:{label}:{e}"))?
            .is_some()
        {
            let out = child
                .wait_with_output()
                .map_err(|e| format!("child_output_failed:{label}:{e}"))?;
            return Ok((
                out.status.code(),
                String::from_utf8_lossy(&out.stdout).into_owned(),
                String::from_utf8_lossy(&out.stderr).into_owned(),
            ));
        }
        if Instant::now() >= deadline {
            kill_child_group_and_reap(&mut child, pgid);
            return Err(format!("child_timeout:{label}"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn verify_child_exit_and_summary(
    exact_name: &str,
    code: Option<i32>,
    stdout: &str,
    stderr: &str,
) -> Result<(), String> {
    if code != Some(0) {
        return Err(format!(
            "child_nonzero:{exact_name}:exit={code:?}:stdout={stdout}:stderr={stderr}"
        ));
    }
    if !stdout.contains("test result: ok. 1 passed; 0 failed;") {
        return Err(format!(
            "child_missing_single_pass:{exact_name}:stdout={stdout}"
        ));
    }
    Ok(())
}

fn prepare_child_preflight(
    exe: &Path,
    spec: &ChildRunSpec<'_>,
    require_inventory: bool,
) -> Result<(), String> {
    if require_inventory {
        resolve_exact_test_name(exe, spec.exact_name)?;
    }
    if spec.use_sudo {
        verify_sudo_ready()?;
    }
    Ok(())
}

fn verify_child_completion(
    exact_name: &str,
    code: Option<i32>,
    stdout: &str,
    stderr: &str,
    witness_path: &Path,
    token: &str,
    prof: Option<&(PathBuf, PathBuf, String)>,
) -> Result<u32, String> {
    verify_child_exit_and_summary(exact_name, code, stdout, stderr)?;
    let child_pid = verify_completion_witness(witness_path, exact_name, token)?;
    verify_child_profile(prof)?;
    Ok(child_pid)
}

pub(super) fn run_exact_child_with_witness(
    spec: &ChildRunSpec<'_>,
    require_inventory: bool,
) -> Result<(String, u32), String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe_failed:{e}"))?;
    prepare_child_preflight(&exe, spec, require_inventory)?;
    let witness_dir = OwnedTempDir::new("witness");
    let witness_path = witness_dir.path().join("witness.json");
    let token = os_random_hex(16).map_err(|e| format!("token_gen_failed:{}", e.reason))?;
    let prof = derive_child_profile_path(spec.label);
    let prof_ref = prof.as_ref().map(|(p, _, _)| p.as_path());
    let cmd = build_child_command(&exe, spec, &witness_path, &token, prof_ref);
    let (code, stdout, stderr) = run_test_child_bounded(cmd, spec.timeout, spec.label)?;
    let child_pid = verify_child_completion(
        spec.exact_name,
        code,
        &stdout,
        &stderr,
        &witness_path,
        &token,
        prof.as_ref(),
    )?;
    Ok((stdout, child_pid))
}

pub(super) fn is_active_witness_child(expected_scenario: &str) -> bool {
    let is_root = geteuid().as_raw() == 0;
    let has_cargo_leak = std::env::var_os("CARGO_PKG_LICENSE_FILE").is_some();
    let scenario_ok =
        std::env::var(WITNESS_SCENARIO_ENV).ok().as_deref() == Some(expected_scenario);
    is_root
        && !has_cargo_leak
        && scenario_ok
        && std::env::var_os(WITNESS_PATH_ENV).is_some()
        && std::env::var_os(WITNESS_TOKEN_ENV).is_some()
}

pub(super) fn run_as_root_with_witness<F>(module_path_str: &str, fn_name: &str, body: F)
where
    F: FnOnce(),
{
    let exact_name = canonical_test_name(module_path_str, fn_name);
    if is_active_witness_child(&exact_name) {
        rustix::process::umask(Mode::from_bits_truncate(0o022));
        body();
        emit_completion_witness(&exact_name);
        return;
    }
    let spec = ChildRunSpec {
        exact_name: &exact_name,
        label: "root",
        use_sudo: geteuid().as_raw() != 0,
        extra_env: &[],
        timeout: CHILD_TIMEOUT,
    };
    let (_stdout, _pid) = run_exact_child_with_witness(&spec, true)
        .unwrap_or_else(|e| panic!("root test harness failed for {exact_name}: {e}"));
}

pub(super) fn run_fresh_phase_child_with_witness(
    module_path_str: &str,
    fn_name: &str,
    label: &str,
    extra_env: &[(&str, &str)],
) -> String {
    let exact_name = canonical_test_name(module_path_str, fn_name);
    let spec = ChildRunSpec {
        exact_name: &exact_name,
        label,
        use_sudo: false,
        extra_env,
        timeout: CHILD_TIMEOUT,
    };
    let (stdout, _pid) = run_exact_child_with_witness(&spec, true)
        .unwrap_or_else(|e| panic!("fresh phase child {label} failed for {exact_name}: {e}"));
    stdout
}

#[test]
fn harness_rejects_nonexistent_exact_test_and_zero_test_execution() {
    let fake = "public_release::deployment::tests::nonexistent_scenario_never_exists";
    let spec = ChildRunSpec {
        exact_name: fake,
        label: "neg_inv",
        use_sudo: false,
        extra_env: &[],
        timeout: Duration::from_secs(10),
    };
    let err_inv = run_exact_child_with_witness(&spec, true).unwrap_err();
    assert!(
        err_inv.contains("exact_test_selection_mismatch"),
        "expected inventory rejection, got: {err_inv}"
    );
    let err_zero = run_exact_child_with_witness(&spec, false).unwrap_err();
    assert!(
        err_zero.contains("child_missing_single_pass"),
        "expected zero-test rejection even bypassing inventory, got: {err_zero}"
    );
}
