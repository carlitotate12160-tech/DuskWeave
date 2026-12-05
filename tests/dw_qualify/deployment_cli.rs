//! Standalone Cargo-built binary CLI routing and fail-closed refusal tests for deployment closure.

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

fn valid_prepare_base_args() -> Vec<&'static str> {
    vec![
        "public-release",
        "prepare-deployment",
        "--package-dir",
        "/nonexistent/pkg",
        "--expected-descriptor-sha256",
        "0000000000000000000000000000000000000000000000000000000000000000",
        "--expected-commit",
        "1111111111111111111111111111111111111111",
        "--expected-tree",
        "2222222222222222222222222222222222222222",
        "--expected-driver-commit",
        "3333333333333333333333333333333333333333",
        "--expected-driver-tree",
        "4444444444444444444444444444444444444444",
        "--expected-image-digest",
        "sha256:5555555555555555555555555555555555555555555555555555555555555555",
        "--operator-commit",
        "6666666666666666666666666666666666666666",
        "--operator-tree",
        "7777777777777777777777777777777777777777",
        "--operator-sha256",
        "8888888888888888888888888888888888888888888888888888888888888888",
        "--resolver-ipv4",
        "1.1.1.1",
        "--valid-from-ms",
        "1",
        "--valid-until-ms",
        "9999999999999",
    ]
}

#[test]
fn cli_unknown_subcommand_refuses() {
    let (code, stdout, _) = run_bin(&["public-release", "publish-now"], &[]);
    assert_eq!(code, Some(2));
    let (status, reason) = parse_status_reason(&stdout);
    assert_eq!(status, "REFUSED");
    assert_eq!(reason, "unknown_public_release_subcommand");
}

#[test]
fn cli_prepare_refuses_missing_flags_and_bad_resolver() {
    let (code, stdout, _) = run_bin(
        &[
            "public-release",
            "prepare-deployment",
            "--package-dir",
            "/tmp",
        ],
        &[],
    );
    assert_ne!(code, Some(0));
    let (status, _) = parse_status_reason(&stdout);
    assert_eq!(status, "REFUSED");

    let mut args = valid_prepare_base_args();
    let idx = args
        .iter()
        .position(|&a| a == "1.1.1.1")
        .expect("resolver pos");
    args[idx] = "127.0.0.1";
    let (code2, stdout2, _) = run_bin(&args, &[]);
    assert_eq!(code2, Some(2));
    let (status2, reason2) = parse_status_reason(&stdout2);
    assert_eq!(status2, "REFUSED");
    assert_eq!(reason2, "resolver_ipv4_not_global");
}

#[test]
fn cli_prepare_refuses_sensitive_env_without_echo() {
    let args = valid_prepare_base_args();
    let secret = "sentinel_db_value_999";
    let (code, stdout, stderr) = run_bin(&args, &[("DW_DATABASE_URL", secret)]);
    assert_eq!(code, Some(2));
    assert!(!stdout.contains(secret));
    assert!(!stderr.contains(secret));
    let (status, reason) = parse_status_reason(&stdout);
    assert_eq!(status, "REFUSED");
    assert_eq!(reason, "forbidden_env_variable:DW_DATABASE_URL");
}

#[test]
fn cli_reconcile_refuses_bad_digest_and_secret_env() {
    let bad_args = [
        "public-release",
        "reconcile-deployment",
        "--operator-commit",
        "6666666666666666666666666666666666666666",
        "--operator-tree",
        "7777777777777777777777777777777777777777",
        "--operator-sha256",
        "8888888888888888888888888888888888888888888888888888888888888888",
        "--expected-preparation-sha256",
        "not_hex",
    ];
    let (code, stdout, _) = run_bin(&bad_args, &[]);
    assert_eq!(code, Some(2));
    let (status, reason) = parse_status_reason(&stdout);
    assert_eq!(status, "REFUSED");
    assert_eq!(reason, "expected_preparation_sha256_invalid");

    let valid_args = [
        "public-release",
        "reconcile-deployment",
        "--operator-commit",
        "6666666666666666666666666666666666666666",
        "--operator-tree",
        "7777777777777777777777777777777777777777",
        "--operator-sha256",
        "8888888888888888888888888888888888888888888888888888888888888888",
        "--expected-preparation-sha256",
        "9999999999999999999999999999999999999999999999999999999999999999",
    ];
    let (code2, stdout2, stderr2) =
        run_bin(&valid_args, &[("DW_GENAI_API_KEY", "sentinel-tok-123")]);
    assert_ne!(code2, Some(0));
    assert!(!stdout2.contains("sentinel-tok-123"));
    assert!(!stderr2.contains("sentinel-tok-123"));
    let (status2, reason2) = parse_status_reason(&stdout2);
    assert_eq!(status2, "REFUSED");
    assert_eq!(reason2, "forbidden_env_variable:DW_GENAI_API_KEY");

    if rustix::process::geteuid().as_raw() != 0 {
        let (code3, stdout3, _) = run_bin(&valid_args, &[]);
        assert_eq!(code3, Some(2));
        let (status3, reason3) = parse_status_reason(&stdout3);
        assert_eq!(status3, "REFUSED");
        assert_eq!(reason3, "root_euid_required");
    }
}

#[test]
fn cli_internal_pg_probe_refuses_args_secret_env_and_non_root() {
    let (code, stdout, _) = run_bin(&["public-release", "__internal-pg-probe", "--extra"], &[]);
    assert_eq!(code, Some(2));
    let (status, reason) = parse_status_reason(&stdout);
    assert_eq!(status, "REFUSED");
    assert_eq!(reason, "internal_probe_unexpected_args");

    let (code2, stdout2, stderr2) = run_bin(
        &["public-release", "__internal-pg-probe"],
        &[("DW_DATABASE_URL", "postgres://secret-val")],
    );
    assert_eq!(code2, Some(2));
    assert!(!stdout2.contains("secret-val"));
    assert!(!stderr2.contains("secret-val"));
    let (status2, reason2) = parse_status_reason(&stdout2);
    assert_eq!(status2, "REFUSED");
    assert_eq!(reason2, "internal_probe_forbidden_env");

    if rustix::process::geteuid().as_raw() != 0 {
        let (code3, stdout3, _) = run_bin(&["public-release", "__internal-pg-probe"], &[]);
        assert_eq!(code3, Some(2));
        let (status3, reason3) = parse_status_reason(&stdout3);
        assert_eq!(status3, "REFUSED");
        assert_eq!(reason3, "root_euid_required");
    }
}
