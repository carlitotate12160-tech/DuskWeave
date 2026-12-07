//! Real Cargo-built binary CLI routing and fail-closed refusal tests for `dw-qualify dev-deploy`.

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

#[test]
fn cli_dev_deploy_missing_or_extra_flags_refuses() {
    for args in [
        &["dev-deploy"][..],
        &["dev-deploy", "--input"][..],
        &["dev-deploy", "--inspect"][..],
        &["dev-deploy", "--unknown", "x"][..],
    ] {
        let (code, stdout, _) = run_bin(args, &[]);
        assert_eq!(code, Some(2), "args={args:?}");
        let (status, reason) = parse_status_reason(&stdout);
        assert_eq!(status, "REFUSED");
        assert_eq!(reason, "dev_deploy_invalid_args");
    }
}

#[test]
fn cli_dev_deploy_inspect_invalid_uuid_refuses() {
    let (code, stdout, _) = run_bin(
        &["dev-deploy", "--inspect", "--operation-id", "not-a-uuid"],
        &[],
    );
    assert_eq!(code, Some(2));
    let (status, reason) = parse_status_reason(&stdout);
    assert_eq!(status, "REFUSED");
    assert_eq!(reason, "operation_id_invalid");
}

#[test]
fn cli_dev_deploy_forbidden_env_refuses() {
    for var in [
        ("LD_PRELOAD", "/tmp/evil.so"),
        ("DW_DATABASE_URL_FILE", "/tmp/fake.dsn"),
    ] {
        let (code, stdout, _) = run_bin(
            &[
                "dev-deploy",
                "--input",
                "/etc/duskweave/m1/dev-host-deploy/request.json",
            ],
            &[var],
        );
        assert_eq!(code, Some(2));
        let (status, reason) = parse_status_reason(&stdout);
        assert_eq!(status, "REFUSED");
        assert!(reason.starts_with("forbidden_env_variable:"), "{reason}");
    }
}

#[test]
fn cli_dev_deploy_non_root_or_missing_inspect_dir_refuses() {
    let (code_ins, out_ins, _) = run_bin(
        &[
            "dev-deploy",
            "--inspect",
            "--operation-id",
            "11111111-1111-4111-8111-111111111111",
        ],
        &[],
    );
    assert_eq!(code_ins, Some(2));
    let (st_ins, r_ins) = parse_status_reason(&out_ins);
    assert_eq!(st_ins, "REFUSED");
    assert_eq!(r_ins, "inspect_operation_dir_missing");

    if rustix::process::geteuid().as_raw() != 0 {
        let (code_in, out_in, _) =
            run_bin(&["dev-deploy", "--input", "/nonexistent/req.json"], &[]);
        assert_eq!(code_in, Some(2));
        let (st_in, r_in) = parse_status_reason(&out_in);
        assert_eq!(st_in, "REFUSED");
        assert_eq!(r_in, "root_euid_required");
    }
}

#[test]
fn cli_dev_deploy_relative_or_missing_input_refuses() {
    let (code, stdout, _) = run_bin(&["dev-deploy", "--input", "relative/request.json"], &[]);
    assert_eq!(code, Some(2));
    let (status, reason) = parse_status_reason(&stdout);
    assert_eq!(status, "REFUSED");
    assert!(
        reason.contains("relative") || reason.contains("not_absolute"),
        "{reason}"
    );
}
