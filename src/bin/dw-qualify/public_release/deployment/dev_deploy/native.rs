//! Native ARM64 boundary test-executable verification, witness validation, and real-core sentinel.

use super::super::super::custody::{CustodyCtx, read_protected_file_bytes};
use super::super::super::descriptor::ErrorStatus;
use super::super::binding::QualificationManifest;
use super::super::files::write_exclusive_owned_bytes_in;
use super::super::host::CoreAccount;
use super::super::input::{
    DRes, DeployEnv, DeployError, DeployStatus, MAX_MANIFEST_BYTES, new_random_uuid_v4,
    os_random_hex,
};
use super::super::process::{OperationBudget, run_command_window};
use super::super::process_io::SubprocessOut;
use super::evidence::validate_witness_bytes;
use super::input::{
    DEV_NATIVE_SELECTOR, DevDeployRequest, NativeVerifierRequest, write_json_memfd,
};
use duskweave::m1_context_input::{Candidate, ContextRequest, Priority};
use duskweave::m1_https::VERSION_HTTPS_LOOP;
use duskweave::m1_inference_budget::ReservationRequest;
use duskweave::m1_inference_permission::LiveBinding;
use duskweave::m1_inference_profile::{
    HTTPS_PUBLIC_RUN_PROFILE, PRO_V2_PROFILE, PRO_V2_TIMING_PROFILE,
};
use duskweave::m1_run::{RunRequest, RunSeed};
use duskweave::mission::{AssetRef, CampaignId, EngagementId, ExerciseMode, GoalRef, OperatorRef};
use rustix::fd::{AsFd, OwnedFd};
use rustix::fs::{Mode, fchmod, fchown, mkdirat, unlinkat};
use rustix::process::{Gid, Uid, geteuid};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use uuid::Uuid;

pub(super) const DEV_WITNESS_LEAF: &str = "native-completion-witness.json";
const NATIVE_REQ_VERSION: &str = "m1_dev_native_verifier_v1";
const FIXED_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
const SETPRIV_BIN: &str = "/usr/bin/setpriv";
const SENTINEL_HOST: &str = "dev-deploy-sentinel.invalid";
const SENTINEL_STOP_DSN: &str = "host=127.0.0.1 port=5432 dbname=dw_dev_sentinel_invalid user=dw_dev_sentinel_invalid password=dw_dev_sentinel_unused\n";
const EXPECTED_SENTINEL_OUT: &[u8] = b"config_owner=core\nerror=missing_database_url_file\n";

fn find_exact_selector(list_stdout: &[u8]) -> DRes<String> {
    let text = std::str::from_utf8(list_stdout)
        .map_err(|_| DeployError::refused("native_test_list_non_utf8"))?;
    let mut matches = text
        .lines()
        .filter_map(|line| line.strip_suffix(": test"))
        .filter(|name| {
            *name == DEV_NATIVE_SELECTOR || name.ends_with(&format!("::{DEV_NATIVE_SELECTOR}"))
        });
    let exact = matches
        .next()
        .ok_or_else(|| DeployError::refused("native_test_selector_missing"))?;
    if matches.next().is_some() {
        return Err(DeployError::refused("native_test_selector_ambiguous"));
    }
    Ok(exact.to_owned())
}

fn verify_libtest_summary(stdout: &[u8]) -> DRes<()> {
    let text = std::str::from_utf8(stdout)
        .map_err(|_| DeployError::incomplete("native_verifier_output_non_utf8"))?;
    let passed_one = text
        .lines()
        .any(|l| l.contains("test result: ok.") && l.contains("1 passed; 0 failed; 0 ignored"));
    if !passed_one || text.contains("0 passed;") {
        return Err(DeployError::refused("native_verifier_zero_or_failed_tests"));
    }
    Ok(())
}

fn build_native_req(
    env: &DeployEnv,
    req: &DevDeployRequest,
    installed: &BTreeMap<String, String>,
    boot_id: Uuid,
) -> DRes<NativeVerifierRequest> {
    let hash = |k: &str| {
        installed
            .get(k)
            .cloned()
            .ok_or_else(|| DeployError::incomplete(format!("missing_installed_hash:{k}")))
    };
    Ok(NativeVerifierRequest {
        version: NATIVE_REQ_VERSION.to_owned(),
        operation_id: req.operation_id.clone(),
        nonce: os_random_hex(16)?,
        source_commit: req.source_commit.clone(),
        source_tree: req.source_tree.clone(),
        native_test_exe: req.native_test_exe.clone(),
        native_test_sha256: req.native_test_sha256.clone(),
        image_digest: req.image_digest.clone(),
        boot_id: boot_id.to_string(),
        launcher_sha256: hash("dw-boundary-launcher")?,
        capture_sha256: hash("dw-dns-capture")?,
        exporter_sha256: hash("dw-dns-exporter")?,
        witness_path: env
            .report_root
            .join(&req.operation_id)
            .join(DEV_WITNESS_LEAF)
            .to_string_lossy()
            .into_owned(),
        resolver_ipv4: req.resolver_ipv4.clone(),
    })
}

fn discover_verifier_selector(exe: &str, budget: OperationBudget) -> DRes<String> {
    let mut list_cmd = Command::new(exe);
    list_cmd
        .env_clear()
        .env("PATH", FIXED_PATH)
        .env("LC_ALL", "C")
        .args(["--list", "--format", "terse"]);
    let list_out = run_command_window(
        list_cmd,
        Stdio::null(),
        budget.command_window()?,
        "native_list",
    )?;
    if list_out.code != Some(0) {
        return Err(DeployError::refused("native_test_list_failed"));
    }
    find_exact_selector(&list_out.stdout)
}

fn exec_native_verifier(verifier_req: &NativeVerifierRequest, budget: OperationBudget) -> DRes<()> {
    let exact = discover_verifier_selector(&verifier_req.native_test_exe, budget)?;
    let mut run_cmd = Command::new(&verifier_req.native_test_exe);
    run_cmd
        .env_clear()
        .env("PATH", FIXED_PATH)
        .env("LC_ALL", "C")
        .env("RUST_TEST_THREADS", "1")
        .args([
            "--exact",
            &exact,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ]);
    let req_fd = write_json_memfd(
        "dw_dev_native_req",
        MAX_MANIFEST_BYTES,
        verifier_req,
        DeployStatus::Incomplete,
    )?;
    let out = run_command_window(
        run_cmd,
        Stdio::from(req_fd),
        budget.command_window()?,
        "native_verifier",
    )?;
    if out.code != Some(0) {
        return Err(DeployError::refused("native_verifier_execution_failed"));
    }
    verify_libtest_summary(&out.stdout)
}

pub(super) fn verify_native_boundary(
    env: &DeployEnv,
    op_dir: &OwnedFd,
    req: &DevDeployRequest,
    installed: &BTreeMap<String, String>,
    boot_id: Uuid,
    budget: OperationBudget,
) -> DRes<String> {
    let verifier_req = build_native_req(env, req, installed, boot_id)?;
    let ctx = CustodyCtx::new(&env.expected_uids, ErrorStatus::Refused);
    #[cfg(test)]
    if let Some(res) = super::test_run_native_verifier(&verifier_req) {
        res?;
        let raw = read_protected_file_bytes(
            op_dir,
            DEV_WITNESS_LEAF,
            ctx,
            Some(&[0o400]),
            MAX_MANIFEST_BYTES,
        )
        .map_err(|_| DeployError::refused("native_witness_missing"))?;
        return validate_witness_bytes(&raw, &verifier_req);
    }
    exec_native_verifier(&verifier_req, budget)?;
    let raw = read_protected_file_bytes(
        op_dir,
        DEV_WITNESS_LEAF,
        ctx,
        Some(&[0o400]),
        MAX_MANIFEST_BYTES,
    )
    .map_err(|_| DeployError::refused("native_witness_missing"))?;
    validate_witness_bytes(&raw, &verifier_req)
}

fn encode_and_check_sentinel_req(rr: &RunRequest) -> DRes<Vec<u8>> {
    let raw =
        serde_json::to_vec(rr).map_err(|_| DeployError::incomplete("sentinel_req_ser_failed"))?;
    let parsed =
        RunRequest::parse(&raw).map_err(|_| DeployError::incomplete("sentinel_req_invalid"))?;
    if parsed.timing_profile().ok().flatten().map(|t| t.name) != Some(PRO_V2_TIMING_PROFILE) {
        return Err(DeployError::incomplete("sentinel_timing_profile_mismatch"));
    }
    Ok(raw)
}

pub(super) fn build_sentinel_run_request(m: &QualificationManifest) -> DRes<Vec<u8>> {
    let qref = Uuid::parse_str(&m.qualification_ref)
        .ok()
        .filter(|u| !u.is_nil())
        .ok_or_else(|| DeployError::incomplete("sentinel_qref_invalid"))?;
    let binding = LiveBinding {
        qualification_ref: qref,
        release_sha256: m.release_sha256.clone(),
        resolver_ipv4: m.resolver_ipv4.clone(),
    };
    let mut ids = Vec::with_capacity(7);
    for _ in 0..7 {
        ids.push(new_random_uuid_v4()?);
    }
    let rr = RunRequest {
        version: VERSION_HTTPS_LOOP.into(),
        run_id: ids[0],
        run_profile: HTTPS_PUBLIC_RUN_PROFILE.into(),
        execution_mode: "live".into(),
        inference_profile: Some(PRO_V2_PROFILE.into()),
        live_binding: Some(binding),
        deadline_at_ms: m.valid_until_ms,
        context: ContextRequest {
            version: "m1_context_prepare_request_v1".into(),
            mission: ReservationRequest {
                version: "m1_inference_reservation_request_v1".into(),
                engagement_id: EngagementId(ids[1]),
                campaign_id: CampaignId(ids[2]),
                operator_ref: OperatorRef(ids[3]),
                expected_mission_revision: 1,
                permission_id: ids[4],
                goal_ref: GoalRef(ids[5]),
                exercise_mode: ExerciseMode::Blind,
            },
            candidates: vec![Candidate {
                asset_ref: AssetRef(ids[6]),
                priority: Priority::High,
            }],
        },
        seed_names: vec![RunSeed {
            asset_ref: AssetRef(ids[6]),
            name: SENTINEL_HOST.into(),
        }],
    };
    encode_and_check_sentinel_req(&rr)
}

pub(super) fn classify_sentinel_output(out: &SubprocessOut) -> DRes<String> {
    if out.code.is_none() {
        return Err(DeployError::incomplete("sentinel_abnormal_termination"));
    }
    if out.code != Some(1) || out.stderr_bytes != 0 {
        return Err(DeployError::incomplete(
            "sentinel_unexpected_exit_or_stderr",
        ));
    }
    if out.stdout != EXPECTED_SENTINEL_OUT {
        return Err(DeployError::incomplete("sentinel_stdout_mismatch"));
    }
    Ok("core_host_qualify_missing_database_url_file".to_owned())
}

struct EphemeralProbeDir {
    parent_fd: OwnedFd,
    leaf: String,
    dir_path: PathBuf,
    dir_fd: OwnedFd,
}

impl EphemeralProbeDir {
    fn create(env: &DeployEnv, core: &CoreAccount) -> DRes<Self> {
        let parent = env
            .lock_path
            .parent()
            .ok_or_else(|| DeployError::incomplete("lock_parent_missing"))?;
        let parent_fd = super::super::super::custody::open_dir_nofollow(
            parent,
            &env.expected_uids,
            &env.stop_at,
        )?;
        let leaf = format!("dev-host-probe-{}", os_random_hex(4)?);
        mkdirat(&parent_fd, leaf.as_bytes(), Mode::from_bits_truncate(0o750))
            .map_err(|_| DeployError::incomplete("sentinel_probe_dir_create_failed"))?;
        let dir_fd = rustix::fs::openat2(
            &parent_fd,
            leaf.as_bytes(),
            rustix::fs::OFlags::RDONLY
                | rustix::fs::OFlags::DIRECTORY
                | rustix::fs::OFlags::CLOEXEC,
            Mode::empty(),
            rustix::fs::ResolveFlags::BENEATH | rustix::fs::ResolveFlags::NO_SYMLINKS,
        )
        .map_err(|_| DeployError::incomplete("sentinel_probe_dir_open_failed"))?;
        fchown(
            dir_fd.as_fd(),
            Some(Uid::from_raw(geteuid().as_raw())),
            Some(Gid::from_raw(core.gid)),
        )
        .and_then(|()| fchmod(dir_fd.as_fd(), Mode::from_bits_truncate(0o750)))
        .map_err(|_| DeployError::incomplete("sentinel_probe_dir_perm_failed"))?;
        Ok(Self {
            parent_fd,
            dir_path: parent.join(&leaf),
            leaf,
            dir_fd,
        })
    }
}

impl Drop for EphemeralProbeDir {
    fn drop(&mut self) {
        let _ = unlinkat(&self.dir_fd, "request.json", rustix::fs::AtFlags::empty());
        let _ = unlinkat(&self.dir_fd, "stop.dsn", rustix::fs::AtFlags::empty());
        let _ = unlinkat(
            &self.parent_fd,
            self.leaf.as_bytes(),
            rustix::fs::AtFlags::REMOVEDIR,
        );
    }
}

fn write_sentinel_probe_files(
    dir: &EphemeralProbeDir,
    core: &CoreAccount,
    req_bytes: &[u8],
) -> DRes<()> {
    let root_uid = geteuid().as_raw();
    write_exclusive_owned_bytes_in(
        &dir.dir_fd,
        "request.json",
        req_bytes,
        0o440,
        (root_uid, core.gid),
        &[root_uid],
    )?;
    write_exclusive_owned_bytes_in(
        &dir.dir_fd,
        "stop.dsn",
        SENTINEL_STOP_DSN.as_bytes(),
        0o400,
        (core.uid, core.gid),
        &[core.uid],
    )?;
    Ok(())
}

pub(super) fn run_core_host_qualify_sentinel(
    env: &DeployEnv,
    core: &CoreAccount,
    manifest: &QualificationManifest,
    budget: OperationBudget,
) -> DRes<String> {
    let req_bytes = build_sentinel_run_request(manifest)?;
    #[cfg(test)]
    if let Some(res) = super::test_run_core_sentinel(manifest, &req_bytes) {
        return res;
    }
    let dir = EphemeralProbeDir::create(env, core)?;
    write_sentinel_probe_files(&dir, core, &req_bytes)?;
    let (uid_s, gid_s) = (core.uid.to_string(), core.gid.to_string());
    let mut cmd = Command::new(SETPRIV_BIN);
    cmd.env_clear()
        .envs([
            ("PATH", FIXED_PATH),
            ("LC_ALL", "C"),
            ("DW_DATABASE_CONFIG_MODE", "file"),
        ])
        .env(
            "DW_STOP_WRITER_DATABASE_URL_FILE",
            dir.dir_path.join("stop.dsn"),
        )
        .args(["--reuid", &uid_s, "--regid", &gid_s, "--clear-groups", "--"])
        .arg(env.install_bin_dir.join("duskweave"))
        .args(["m1-run", "--input"])
        .arg(dir.dir_path.join("request.json"))
        .args(["--timing-profile", PRO_V2_TIMING_PROFILE]);
    classify_sentinel_output(&run_command_window(
        cmd,
        Stdio::null(),
        budget.command_window()?,
        "core_sentinel",
    )?)
}
