//! Linux-only private credential-file custody and real-CLI host-refusal witness.
use crate::pub_fixture::{
    db_now_ms, ensure_0039_then_0040, public_registration_json, public_run_request_json,
    register_campaign, seed_public_qual, sha256_hex,
};
use crate::{native, run_support};
use duskweave::m1_inference_profile::PRO_V2_TIMING_PROFILE;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;
use uuid::Uuid;

const DSN_FILES: [(&str, &str, &str); 6] = [
    ("DW_TEST_DATABASE_URL", "DW_DATABASE_URL_FILE", "core.dsn"),
    (
        "DW_INFERENCE_BROKER_DATABASE_URL",
        "DW_INFERENCE_BROKER_DATABASE_URL_FILE",
        "broker.dsn",
    ),
    (
        "DW_COGNITION_DATABASE_URL",
        "DW_COGNITION_DATABASE_URL_FILE",
        "cognition.dsn",
    ),
    (
        "DW_TRAJECTORY_DATABASE_URL",
        "DW_TRAJECTORY_DATABASE_URL_FILE",
        "trajectory.dsn",
    ),
    (
        "DW_TERRAIN_DATABASE_URL",
        "DW_TERRAIN_DATABASE_URL_FILE",
        "terrain.dsn",
    ),
    (
        "DW_STOP_WRITER_DATABASE_URL",
        "DW_STOP_WRITER_DATABASE_URL_FILE",
        "stop.dsn",
    ),
];

pub(super) struct PrivateDsnDir(PathBuf);
type FileModeDsns = (PrivateDsnDir, Vec<(&'static str, PathBuf)>);

impl Drop for PrivateDsnDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write_private_dsns_in<F>(dir: PathBuf, mut read_var: F) -> Result<FileModeDsns, String>
where
    F: FnMut(&str) -> Result<String, String>,
{
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .map_err(|e| format!("create private dsn dir: {e}"))?;
    let guard = PrivateDsnDir(dir);
    let mut out = Vec::with_capacity(DSN_FILES.len());
    for (src_env, file_env, fname) in DSN_FILES {
        let val = read_var(src_env)?;
        let path = guard.0.join(fname);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| format!("create {fname}: {e}"))?;
        file.write_all(val.as_bytes())
            .map_err(|e| format!("write {fname}: {e}"))?;
        out.push((file_env, path));
    }
    Ok((guard, out))
}

fn write_private_file_mode_dsns() -> FileModeDsns {
    let dir = std::env::temp_dir().join(format!("dw-pub-dsn-{}", Uuid::new_v4()));
    write_private_dsns_in(dir, |src_env| {
        std::env::var(src_env).map_err(|_| format!("missing {src_env}"))
    })
    .unwrap_or_else(|e| panic!("{e}"))
}

pub(super) fn run_unqualified_host_zero_effects() {
    let _guard = native::qualified_existing_db();
    let mut a = native::admin();
    ensure_0039_then_0040(&mut a);

    let bin = std::env::var("DW_TEST_RUN_BINARY")
        .unwrap_or_else(|_| env!("CARGO_BIN_EXE_duskweave").to_owned());
    let bin_sha = sha256_hex(&std::fs::read(&bin).expect("read duskweave binary"));
    let (e, c, run_id, qref) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    seed_public_qual(&mut a, qref, &bin_sha);
    let now_ms = db_now_ms(&mut a);
    let reg = public_registration_json(e, c, qref, &bin_sha, now_ms / 1000);
    register_campaign(&reg).unwrap();
    let req_v = public_run_request_json(&reg, run_id, qref, &bin_sha, now_ms + 600_000);
    let req_path = run_support::path(&req_v);
    let (_dsn_dir, file_envs) = write_private_file_mode_dsns();

    let mut cmd = std::process::Command::new(&bin);
    cmd.args([
        "m1-run",
        "--input",
        req_path.to_str().unwrap(),
        "--timing-profile",
        PRO_V2_TIMING_PROFILE,
    ]);
    for drop_env in [
        "DEEPSEEK_API_KEY",
        "DW_DATABASE_URL",
        "DW_INFERENCE_BROKER_DATABASE_URL",
        "DW_COGNITION_DATABASE_URL",
        "DW_TRAJECTORY_DATABASE_URL",
        "DW_TERRAIN_DATABASE_URL",
        "DW_STOP_WRITER_DATABASE_URL",
    ] {
        cmd.env_remove(drop_env);
    }
    cmd.env("DW_DATABASE_CONFIG_MODE", "file");
    cmd.env("DW_M1_RUN_CONTROL_ROOT", run_support::control_root());
    for (k, p) in &file_envs {
        cmd.env(k, p);
    }
    let out = cmd.output().expect("spawn duskweave m1-run");
    let _ = std::fs::remove_file(&req_path);
    assert!(!out.status.success(), "unqualified host must refuse m1-run");
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        combined.contains("error=live_host_unavailable")
            || combined.contains("error=live_host_unqualified"),
        "expected closed host qualification refusal, got: {combined}"
    );
    for (tbl, pred, id) in [
        ("execution.autonomous_runs", "run_id=$1", run_id),
        ("execution.live_effect_sessions", "run_id=$1", run_id),
        ("execution.live_dns_results", "run_id=$1", run_id),
        ("execution.live_https_results", "run_id=$1", run_id),
        ("execution.inference_reservations", "campaign_id=$1", c),
        ("execution.inference_calls", "c=$1", c),
        ("cognition.reasoning_decisions", "c=$1", c),
    ] {
        let count: i64 = a
            .query_one(&format!("SELECT count(*) FROM {tbl} WHERE {pred}"), &[&id])
            .unwrap()
            .get(0);
        assert_eq!(
            count, 0,
            "unqualified refusal must leave zero rows in {tbl}"
        );
    }
}

#[test]
fn private_dsn_dir_cleans_up_partial_writes_on_failure_and_unwind() {
    use std::os::unix::fs::MetadataExt;

    let synth = "postgres://synthetic_role@127.0.0.1:5432/synthetic_db";
    let dir_err = std::env::temp_dir().join(format!("dw-pub-dsn-err-{}", Uuid::new_v4()));
    let mut saw_first_file = false;
    let err_res = write_private_dsns_in(dir_err.clone(), |key| {
        if key == "DW_TEST_DATABASE_URL" {
            return Ok(synth.into());
        }
        let first = dir_err.join("core.dsn");
        let dir_meta = std::fs::symlink_metadata(&dir_err).expect("dir exists");
        let file_meta = std::fs::symlink_metadata(&first).expect("first file exists");
        assert_eq!(dir_meta.mode() & 0o777, 0o700);
        assert_eq!(file_meta.mode() & 0o777, 0o600);
        saw_first_file = true;
        Err("synthetic_later_read_failure".into())
    });
    assert!(
        saw_first_file,
        "first DSN file must be created before failure"
    );
    assert!(err_res.is_err());
    let leaked_err = dir_err.exists();
    if leaked_err {
        let _ = std::fs::remove_dir_all(&dir_err);
    }
    assert!(
        !leaked_err,
        "owned DSN directory must be removed on partial-write error"
    );

    let dir_panic = std::env::temp_dir().join(format!("dw-pub-dsn-panic-{}", Uuid::new_v4()));
    let mut saw_first_unwind = false;
    let unwind_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = write_private_dsns_in(dir_panic.clone(), |key| {
            if key == "DW_TEST_DATABASE_URL" {
                return Ok(synth.into());
            }
            assert!(dir_panic.join("core.dsn").is_file());
            saw_first_unwind = true;
            panic!("synthetic_later_unwind");
        });
    }));
    assert!(saw_first_unwind, "first DSN file must exist before unwind");
    assert!(unwind_res.is_err());
    let leaked_panic = dir_panic.exists();
    if leaked_panic {
        let _ = std::fs::remove_dir_all(&dir_panic);
    }
    assert!(
        !leaked_panic,
        "owned DSN directory must be removed on partial-write unwind"
    );

    let dir_ok = std::env::temp_dir().join(format!("dw-pub-dsn-ok-{}", Uuid::new_v4()));
    let (guard, envs) = write_private_dsns_in(dir_ok.clone(), |_| Ok(synth.into())).unwrap();
    assert_eq!(envs.len(), DSN_FILES.len());
    assert_eq!(
        std::fs::symlink_metadata(&dir_ok).unwrap().mode() & 0o777,
        0o700
    );
    for (_, path) in &envs {
        assert_eq!(
            std::fs::symlink_metadata(path).unwrap().mode() & 0o777,
            0o600
        );
    }
    drop(guard);
    assert!(!dir_ok.exists(), "dropping PrivateDsnDir removes owned dir");
}
