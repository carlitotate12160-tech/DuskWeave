//! Private launch-to-SDK subprocess tests for provider-key file selector handoff.
use super::*;
use duskweave::m1_inference_profile as profiles;
use duskweave::m1_reasoning::inference::{Provider, Reservation, Scope};
use duskweave::m1_reasoning::inference_intent;
use duskweave::m1_reasoning::proposal::ProposalBasis;
use duskweave::m1_reasoning::sdk_transport::SdkProvider;
use duskweave::m1_reasoning::transport_control::Permit;
use std::io::Write;
use std::path::PathBuf;
use uuid::Uuid;

const ROLE_ENV: &str = "DW_TEST_LAUNCH_PROVIDER_KEY_ROLE";
const PHASE_ENV: &str = "DW_TEST_LAUNCH_PROVIDER_KEY_PHASE";
const SYNTHETIC_KEY: &str = "synthetic-launch-file-token-r1";
const PROOF_FILTER: &str = "m1_run_supervision::launch::provider_key_tests::file_only_sdk_decision_forwards_selector_and_prepares_sdk_without_sending";
const MATRIX_FILTER: &str = "m1_run_supervision::launch::provider_key_tests::handoff_matrix_enforces_source_separation_and_refuses_dual_source_without_spawning";

struct TestBasis;
impl ProposalBasis for TestBasis {
    fn reference_eligible(&self, _: &str) -> bool {
        true
    }
    fn manifest_eligible(&self, _: &str) -> bool {
        true
    }
    fn current_authority_and_premises(&mut self) -> Result<(), &'static str> {
        Ok(())
    }
    fn safe_explanation(&self, _: &str) -> bool {
        true
    }
}

struct TempDir(PathBuf);
impl TempDir {
    fn new(label: &str) -> Self {
        let base = std::env::temp_dir()
            .canonicalize()
            .unwrap_or_else(|_| std::env::temp_dir());
        let dir = base.join(format!(
            "dw_pk_launch_{label}_{}_{}",
            std::process::id(),
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write_protected_file(path: &std::path::Path, bytes: &[u8]) {
    let mut file = std::fs::File::create(path).unwrap();
    file.write_all(bytes).unwrap();
    file.sync_all().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

fn run_record(version: &str, run_profile: &str, profile: Option<&str>) -> RunRecord {
    let id = Uuid::from_u128(0x88);
    let mut record = serde_json::json!({
        "request": {
            "version": version,
            "run_id": id,
            "run_profile": run_profile,
            "execution_mode": "controlled_fixture",
            "deadline_at_ms": 1700004000000i64,
            "context": {
                "version": "m1_context_prepare_request_v1",
                "mission": {
                    "version": "m1_inference_reservation_request_v1",
                    "engagement_id": id,
                    "campaign_id": id,
                    "operator_ref": id,
                    "expected_mission_revision": 1,
                    "permission_id": id,
                    "goal_ref": id,
                    "exercise_mode": "blind"
                },
                "candidates": [{"asset_ref": id, "priority": "high"}]
            },
            "seed_names": [{"asset_ref": id, "name": "seed.example.invalid"}]
        },
        "decision_one": id,
        "decision_two": id,
        "attempt": id,
        "result": id,
        "terrain_operation": id,
        "release_sha256": "ab",
        "qualification_ref": id,
        "status": "running",
        "deadline_at_ms": 1700004000000i64
    });
    if let Some(name) = profile {
        record["request"]["inference_profile"] = serde_json::json!(name);
    }
    serde_json::from_value(record).unwrap()
}

fn sdk_run_record(index: usize, version: &str, run_profile: &str, profile: &str) -> RunRecord {
    let mut record = run_record(version, run_profile, Some(profile));
    record.request.run_id = Uuid::from_u128(0x8801 + index as u128);
    record
}

#[cfg(unix)]
fn init_sdk_binding(run: &RunRecord) {
    crate::m1_run_control::Binding::initialize(&run.request).unwrap();
}

#[cfg(not(unix))]
fn init_sdk_binding(_run: &RunRecord) {}

fn run_sdk_child_phase() {
    let scope = Scope {
        engagement: Uuid::from_u128(0x21),
        campaign: Uuid::from_u128(0x22),
        decision: Uuid::from_u128(0x23),
        permission: Uuid::from_u128(0x24),
        mission_revision: 1,
    };
    let until = Instant::now() + Duration::from_millis(244_000);
    let reservation = Reservation {
        generation: 1,
        generation_call: Uuid::from_u128(0x25),
        repair_call: Uuid::from_u128(0x26),
        shared_deadline: until,
    };
    let pack = serde_json::to_vec(&serde_json::json!({
        "version": "m1_context_pack_autonomous_v3",
        "run_profile": "autonomous-dns-fixture-v2",
        "execution_mode": "controlled_fixture",
        "inference_profile": profiles::PRO_V2_PROFILE,
        "engagement_id": scope.engagement,
        "campaign_id": scope.campaign,
        "decision_id": scope.decision,
        "permission_id": scope.permission,
        "mission_revision": 1,
        "references": [{"id": "asset_0"}, {"id": "mission"}],
        "manifests": [{"reference": "dns_udp"}],
        "question": "synthetic launch child test"
    }))
    .unwrap();
    let bound = inference_intent::bind(
        &scope,
        &reservation,
        reservation.generation_call,
        &pack,
        None,
    )
    .unwrap();
    let permit = Permit::new(until);
    assert!(permit.publish(Instant::now(), until));
    let mut provider = SdkProvider::new(permit, || Err("pre_send_refused"));
    let mut release_called = false;
    let mut basis = TestBasis;
    #[cfg(target_os = "linux")]
    {
        provider.prepare(&bound, until).unwrap();
        let outcome = provider.call(&bound, until, &mut basis, &mut || {
            release_called = true;
            Ok(())
        });
        assert!(matches!(outcome, Err("pre_send_refused")));
    }
    #[cfg(not(target_os = "linux"))]
    {
        assert_eq!(
            provider.prepare(&bound, until).err(),
            Some("live_key_invalid")
        );
        let outcome = provider.call(&bound, until, &mut basis, &mut || {
            release_called = true;
            Ok(())
        });
        assert!(matches!(outcome, Err("inference_transport_unavailable")));
    }
    assert!(!release_called);
}

fn clean_child_cmd(args: &[&str]) -> Command {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.env_clear().args(args);
    for var in ["SystemRoot", "LLVM_PROFILE_FILE"] {
        if let Some(val) = std::env::var_os(var) {
            cmd.env(var, val);
        }
    }
    cmd
}

fn run_parent_handoff_role() {
    let phase = RunPhase::parse(&std::env::var(PHASE_ENV).unwrap()).unwrap();
    let run = run_record(
        "m1_autonomous_run_request_v3",
        "autonomous-dns-fixture-v2",
        Some(profiles::PRO_V2_PROFILE),
    );
    let mut child = clean_child_cmd(&["--exact", PROOF_FILTER, "--test-threads=1"]);
    child.env(ROLE_ENV, "child");
    install_provider_environment(&mut child, phase, &run).unwrap();
    assert!(!child.get_envs().any(|(k, _)| k == "DEEPSEEK_API_KEY"));
    assert!(
        child
            .get_envs()
            .any(|(k, v)| k == "DEEPSEEK_API_KEY_FILE" && v.is_some())
    );
    let output = child.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stdout.contains(SYNTHETIC_KEY));
    assert!(!stderr.contains(SYNTHETIC_KEY));
    assert!(
        output.status.success() && stdout.contains("1 passed; 0 failed"),
        "child phase failed: status={:?}",
        output.status.code()
    );
}

#[test]
fn file_only_sdk_decision_forwards_selector_and_prepares_sdk_without_sending() {
    match std::env::var(ROLE_ENV).as_deref() {
        Ok("parent") => {
            run_parent_handoff_role();
            return;
        }
        Ok("child") => {
            run_sdk_child_phase();
            return;
        }
        _ => {}
    }
    let dir = TempDir::new("handoff");
    let path = dir.0.join("provider.key");
    write_protected_file(&path, format!("{SYNTHETIC_KEY}\n").as_bytes());
    let path_str = path.to_string_lossy().into_owned();
    for phase in ["decision_one", "decision_two"] {
        let output = clean_child_cmd(&["--exact", PROOF_FILTER, "--test-threads=1"])
            .env(ROLE_ENV, "parent")
            .env(PHASE_ENV, phase)
            .env("DEEPSEEK_API_KEY_FILE", &path)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stdout.contains(SYNTHETIC_KEY));
        assert!(!stderr.contains(SYNTHETIC_KEY));
        assert!(!stdout.contains(&path_str));
        assert!(!stderr.contains(&path_str));
        assert!(
            output.status.success() && stdout.contains("1 passed; 0 failed"),
            "parent handoff failed: phase={phase} status={:?}",
            output.status.code()
        );
    }
}

fn env_value<'a>(cmd: &'a Command, key: &str) -> Option<&'a std::ffi::OsStr> {
    cmd.get_envs().find(|(k, _)| *k == key).and_then(|(_, v)| v)
}

fn assert_matrix_in_child(mode: &str) {
    let sdk_runs = [
        (
            "m1_autonomous_run_request_v3",
            "autonomous-dns-fixture-v2",
            "deepseek-genai-responses-low-v1",
        ),
        (
            "m1_autonomous_run_request_v3",
            "autonomous-dns-fixture-v2",
            "deepseek-genai-v4-pro-low-v1",
        ),
        (
            "m1_autonomous_run_request_v3",
            "autonomous-dns-fixture-v2",
            profiles::PRO_V2_PROFILE,
        ),
        (
            "m1_https_loop_v1",
            "m1_https_loop_v1",
            profiles::PRO_V2_PROFILE,
        ),
    ];
    let phases = [
        RunPhase::DecisionOne,
        RunPhase::DecisionTwo,
        RunPhase::DecisionThree,
        RunPhase::DecisionFour,
        RunPhase::Acquisition,
        RunPhase::AcquisitionOne,
    ];
    let dual = mode.starts_with("both");
    for (index, (ver, rp, name)) in sdk_runs.into_iter().enumerate() {
        let run = sdk_run_record(index, ver, rp, name);
        init_sdk_binding(&run);
        for phase in phases {
            let mut cmd = Command::new("unused");
            cmd.env_clear();
            let res = install_provider_environment(&mut cmd, phase, &run);
            if dual && phase.is_decision() {
                assert_eq!(res, Err(Fail::Config("live_key_invalid")));
                #[cfg(unix)]
                assert_eq!(
                    phase_command(&run, phase).err(),
                    Some(Fail::Config("live_key_invalid"))
                );
                continue;
            }
            res.unwrap();
            assert_eq!(
                env_value(&cmd, "DEEPSEEK_API_KEY").is_some(),
                mode == "key" && phase.is_decision()
            );
            assert_eq!(
                env_value(&cmd, "DEEPSEEK_API_KEY_FILE").is_some(),
                mode == "file" && phase.is_decision()
            );
        }
    }
    assert_legacy_and_fixture_matrix(mode, &phases);
}

fn assert_legacy_and_fixture_matrix(mode: &str, phases: &[RunPhase]) {
    let legacy_or_fixture: &[(&str, &str, Option<&str>, bool)] = &[
        (
            "m1_autonomous_run_request_v1",
            "autonomous-dns-provider-fixture-v1",
            None,
            true,
        ),
        (
            "m1_autonomous_run_request_v2",
            "autonomous-dns-fixture-v2",
            Some("deepseek-responses-low-v1"),
            true,
        ),
        (
            "m1_autonomous_run_request_v2",
            "autonomous-dns-fixture-v2",
            Some("deepseek-responses-reasoning-v1"),
            true,
        ),
        (
            "m1_autonomous_run_request_v2",
            "autonomous-dns-fixture-v2",
            Some("fixture-responses-v1"),
            false,
        ),
        (
            "m1_autonomous_run_request_v3",
            "autonomous-dns-fixture-v2",
            Some("fixture-genai-responses-v1"),
            false,
        ),
        (
            "m1_autonomous_run_request_v3",
            "autonomous-dns-fixture-v2",
            Some(profiles::FIXTURE_PRO_V2_PROFILE),
            false,
        ),
        (
            "m1_https_loop_v1",
            "m1_https_loop_v1",
            Some(profiles::FIXTURE_PRO_V2_PROFILE),
            false,
        ),
        (
            "m1_autonomous_run_request_v3",
            "autonomous-dns-fixture-v2",
            Some("synthetic-unknown-profile"),
            false,
        ),
    ];
    for (ver, rp, prof, expects_raw) in legacy_or_fixture {
        let run = run_record(ver, rp, *prof);
        for &phase in phases {
            let mut cmd = Command::new("unused");
            cmd.env_clear();
            install_provider_environment(&mut cmd, phase, &run).unwrap();
            assert_eq!(
                env_value(&cmd, "DEEPSEEK_API_KEY").is_some(),
                *expects_raw && phase.is_decision() && mode != "file"
            );
            assert!(env_value(&cmd, "DEEPSEEK_API_KEY_FILE").is_none());
        }
    }
}

#[cfg(unix)]
fn unix_control_root() -> TempDir {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new("ctrl");
    std::fs::set_permissions(&dir.0, std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

#[test]
fn handoff_matrix_enforces_source_separation_and_refuses_dual_source_without_spawning() {
    if let Ok(mode) = std::env::var(ROLE_ENV) {
        assert_matrix_in_child(&mode);
        return;
    }
    for (mode, envs) in [
        (
            "file",
            &[(
                "DEEPSEEK_API_KEY_FILE",
                "/nonexistent/selector-not-opened.key",
            )][..],
        ),
        (
            "key",
            &[("DEEPSEEK_API_KEY", "synthetic-raw-env-sentinel")][..],
        ),
        (
            "both_empty",
            &[
                ("DEEPSEEK_API_KEY_FILE", "/nonexistent/selector.key"),
                ("DEEPSEEK_API_KEY", ""),
            ][..],
        ),
        (
            "both_set",
            &[
                ("DEEPSEEK_API_KEY_FILE", "/nonexistent/selector.key"),
                ("DEEPSEEK_API_KEY", "synthetic-raw-env-sentinel"),
            ][..],
        ),
    ] {
        #[cfg(unix)]
        let ctrl = unix_control_root();
        let mut cmd = clean_child_cmd(&["--exact", MATRIX_FILTER, "--test-threads=1"]);
        cmd.env(ROLE_ENV, mode);
        #[cfg(unix)]
        cmd.env("DW_M1_RUN_CONTROL_ROOT", &ctrl.0);
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let output = cmd.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed; 0 failed"),
            "matrix child failed: mode={mode} status={:?}",
            output.status.code()
        );
    }
}
