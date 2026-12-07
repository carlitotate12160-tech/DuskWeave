//! Standalone Cargo-built binary CLI routing and fail-closed refusal tests for candidate-bridge.

use serde_json::Value;
use std::process::Command;

fn run_bin(args: &[&str], extra_env: &[(&str, &str)]) -> (Option<i32>, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_dw-qualify"));
    cmd.env_clear();
    cmd.env("PATH", "/usr/local/bin:/usr/bin:/bin");
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        cmd.env("LLVM_PROFILE_FILE", profile);
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let out = cmd.args(args).output().expect("spawn dw-qualify binary");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn parse_status_reason(stdout: &str) -> (String, String) {
    let val: Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("expected JSON output, got {stdout:?}: {e}"));
    (
        val["status"].as_str().unwrap_or_default().to_owned(),
        val["reason"].as_str().unwrap_or_default().to_owned(),
    )
}

fn valid_bridge_args() -> Vec<&'static str> {
    vec![
        "public-release",
        "candidate-bridge",
        "--expected-preparation-sha256",
        "87d9da6210e0b06d939929751fd2c15960be059464f76181fc8668105e9712c9",
        "--bridge-commit",
        "1111111111111111111111111111111111111111",
        "--bridge-tree",
        "2222222222222222222222222222222222222222",
        "--bridge-sha256",
        "3333333333333333333333333333333333333333333333333333333333333333",
        "--operation-id",
        "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee",
    ]
}

fn replace_flag<'a>(args: &mut [&'a str], flag: &str, new_val: &'a str) {
    let idx = args
        .iter()
        .position(|&a| a == flag)
        .unwrap_or_else(|| panic!("missing flag {flag}"));
    args[idx + 1] = new_val;
}

#[test]
fn cli_bridge_refuses_missing_duplicate_and_unknown_flags() {
    let (code, stdout, _) = run_bin(
        &[
            "public-release",
            "candidate-bridge",
            "--operation-id",
            "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee",
        ],
        &[],
    );
    assert_eq!(code, Some(2));
    let (status, reason) = parse_status_reason(&stdout);
    assert_eq!(status, "REFUSED");
    assert_eq!(reason, "missing_required_cli_flag");

    let mut dup = valid_bridge_args();
    dup.extend_from_slice(&["--operation-id", "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee"]);
    let (code2, stdout2, _) = run_bin(&dup, &[]);
    assert_eq!(code2, Some(2));
    let (status2, reason2) = parse_status_reason(&stdout2);
    assert_eq!(status2, "REFUSED");
    assert_eq!(reason2, "duplicate_or_empty_cli_flag");

    let mut extra = valid_bridge_args();
    extra.extend_from_slice(&["--manifest-path", "/etc/duskweave/m1/deployment.json"]);
    let (code3, stdout3, _) = run_bin(&extra, &[]);
    assert_eq!(code3, Some(2));
    let (status3, reason3) = parse_status_reason(&stdout3);
    assert_eq!(status3, "REFUSED");
    assert_eq!(reason3, "unknown_cli_flag");
}

#[test]
fn cli_bridge_refuses_malformed_pins_and_operation_id() {
    let cases = [
        (
            "--expected-preparation-sha256",
            "not-hex",
            "expected_preparation_sha256_invalid",
        ),
        ("--bridge-commit", "abc", "bridge_commit_invalid"),
        ("--bridge-tree", "XYZ", "bridge_tree_invalid"),
        ("--bridge-sha256", "1234", "bridge_sha256_invalid"),
        (
            "--operation-id",
            "00000000-0000-0000-0000-000000000000",
            "operation_id_invalid",
        ),
        ("--operation-id", "not-a-uuid", "operation_id_invalid"),
    ];
    for (flag, bad_val, expected_reason) in cases {
        let mut args = valid_bridge_args();
        replace_flag(&mut args, flag, bad_val);
        let (code, stdout, _) = run_bin(&args, &[]);
        assert_eq!(code, Some(2), "flag {flag} val {bad_val}");
        let (status, reason) = parse_status_reason(&stdout);
        assert_eq!(status, "REFUSED");
        assert_eq!(reason, expected_reason);
    }
}

#[test]
fn cli_bridge_refuses_sensitive_env_without_echo() {
    let args = valid_bridge_args();
    let secret = "bridge_secret_sentinel_991";
    let (code, stdout, stderr) = run_bin(&args, &[("DW_DATABASE_URL", secret)]);
    assert_eq!(code, Some(2));
    assert!(!stdout.contains(secret));
    assert!(!stderr.contains(secret));
    let (status, reason) = parse_status_reason(&stdout);
    assert_eq!(status, "REFUSED");
    assert_eq!(reason, "forbidden_env_variable:DW_DATABASE_URL");
}

#[test]
fn cli_bridge_refuses_non_root_and_direct_internal_context() {
    if rustix::process::geteuid().as_raw() != 0 {
        let args = valid_bridge_args();
        let (code, stdout, _) = run_bin(&args, &[]);
        assert_eq!(code, Some(2));
        let (status, reason) = parse_status_reason(&stdout);
        assert_eq!(status, "REFUSED");
        assert_eq!(reason, "root_euid_required");
    }

    let (code_extra, stdout_extra, _) = run_bin(
        &["public-release", "candidate-bridge", "__context", "--extra"],
        &[],
    );
    assert_eq!(code_extra, Some(2));
    let (st_extra, r_extra) = parse_status_reason(&stdout_extra);
    assert_eq!(st_extra, "REFUSED");
    assert_eq!(r_extra, "internal_context_unexpected_args");

    let (code_env, stdout_env, stderr_env) = run_bin(
        &["public-release", "candidate-bridge", "__context"],
        &[("DEEPSEEK_API_KEY", "sk-secret-sentinel-777")],
    );
    assert_eq!(code_env, Some(2));
    assert!(!stdout_env.contains("sk-secret-sentinel-777"));
    assert!(!stderr_env.contains("sk-secret-sentinel-777"));
    let (st_env, r_env) = parse_status_reason(&stdout_env);
    assert_eq!(st_env, "REFUSED");
    assert_eq!(r_env, "internal_context_forbidden_env");

    let (code_ctx, stdout_ctx, _) =
        run_bin(&["public-release", "candidate-bridge", "__context"], &[]);
    assert_eq!(code_ctx, Some(2));
    let (st_ctx, r_ctx) = parse_status_reason(&stdout_ctx);
    assert_eq!(st_ctx, "REFUSED");
    if rustix::process::geteuid().as_raw() != 0 {
        assert_eq!(r_ctx, "root_euid_required");
    } else {
        assert_eq!(r_ctx, "internal_context_channel_invalid");
    }
}
