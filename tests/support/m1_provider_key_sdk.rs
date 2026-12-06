//! Private SDK tests for provider-key file selection, custody and screening.
use super::*;
use crate::m1_reasoning::inference::{Reservation, Scope};
use serde_json::json;
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::Command;
use uuid::Uuid;

const CHILD_MODE: &str = "DW_TEST_SDK_PROVIDER_KEY_MODE";
const CHILD_PROFILE: &str = "DW_TEST_SDK_PROVIDER_KEY_PROFILE";
const CHILD_EXPECT: &str = "DW_TEST_SDK_PROVIDER_KEY_EXPECT";
const CHILD_CWD: &str = "DW_TEST_SDK_PROVIDER_KEY_CWD";
const SYNTHETIC_KEY: &str = "synthetic-sdk-file-token-r1";
const PRO: &str = profiles::PRO_V2_PROFILE;

struct TestBasis;
impl ProposalBasis for TestBasis {
    fn reference_eligible(&self, _: &str) -> bool {
        true
    }
    fn manifest_eligible(&self, _: &str) -> bool {
        true
    }
    fn current_authority_and_premises(&mut self) -> Res<()> {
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
            "dw_pk_sdk_{label}_{}_{}",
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

fn write_file_mode(path: &Path, bytes: &[u8], mode: u32) {
    let mut file = std::fs::File::create(path).unwrap();
    file.write_all(bytes).unwrap();
    file.sync_all().unwrap();
    set_mode(path, mode);
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) {}

fn bound_sdk_call(profile_name: &str) -> BoundCall {
    let scope = Scope {
        engagement: Uuid::from_u128(0x11),
        campaign: Uuid::from_u128(0x12),
        decision: Uuid::from_u128(0x13),
        permission: Uuid::from_u128(0x14),
        mission_revision: 1,
    };
    let until = Instant::now() + Duration::from_millis(244_000);
    let r = Reservation {
        generation: 1,
        generation_call: Uuid::from_u128(0x15),
        repair_call: Uuid::from_u128(0x16),
        shared_deadline: until,
    };
    let pack = serde_json::to_vec(&json!({
        "version": "m1_context_pack_autonomous_v3",
        "run_profile": "autonomous-dns-fixture-v2",
        "execution_mode": "controlled_fixture",
        "inference_profile": profile_name,
        "engagement_id": scope.engagement, "campaign_id": scope.campaign,
        "decision_id": scope.decision, "permission_id": scope.permission,
        "mission_revision": 1, "references": [{"id": "asset_0"}, {"id": "mission"}],
        "manifests": [{"reference": "dns_udp"}], "question": "synthetic provider key test"
    }))
    .unwrap();
    inference_intent::bind(&scope, &r, r.generation_call, &pack, None).unwrap()
}

fn run_sdk_child(mode: &str) {
    if let Ok(cwd) = std::env::var(CHILD_CWD) {
        std::env::set_current_dir(cwd).unwrap();
    }
    let profile = std::env::var(CHILD_PROFILE).unwrap();
    let expected = std::env::var(CHILD_EXPECT).unwrap();
    let bound = bound_sdk_call(&profile);
    let until = Instant::now() + Duration::from_millis(244_000);
    let permit = Permit::new(until);
    assert!(permit.publish(Instant::now(), until));
    let mut provider = SdkProvider::new(permit, || Err("pre_send_refused"));
    let result = provider.prepare(&bound, until);
    match mode {
        "ok_len" | "ok_exact" => {
            result.unwrap();
            let p = provider.prepared.as_ref().unwrap();
            assert!(p.target.auth.single_key_value().unwrap() == p.key);
            if mode == "ok_len" {
                assert!(p.key.len() == expected.parse::<usize>().unwrap());
                assert_eq!(p.target.endpoint.base_url(), "https://api.deepseek.com/");
            } else {
                assert!(p.key == expected);
            }
        }
        "reflection" => verify_reflection_screening(provider, result),
        _ => {
            assert_eq!(result.err(), Some(expected.as_str()));
            let mut release_called = false;
            let mut basis = TestBasis;
            let res = provider.call(&bound, until, &mut basis, &mut || {
                release_called = true;
                Ok(())
            });
            assert!(matches!(res, Err("inference_transport_unavailable")) && !release_called);
        }
    }
}

fn drain_req(s: &mut std::net::TcpStream) {
    let (mut buf, mut chunk) = (Vec::new(), [0u8; 1024]);
    while let Some(n) = s.read(&mut chunk).ok().filter(|&n| n > 0) {
        buf.extend_from_slice(&chunk[..n]);
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let clen = String::from_utf8_lossy(&buf[..end])
                .to_ascii_lowercase()
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if buf.len() >= end + 4 + clen {
                break;
            }
        }
    }
}

fn serve_once(body: Vec<u8>) -> (SocketAddr, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let h = std::thread::spawn(move || {
        if let Ok((mut s, _)) = listener.accept() {
            drain_req(&mut s);
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = (s.write_all(&body), s.flush());
        }
    });
    (addr, h)
}

fn verify_reflection_screening(mut provider: SdkProvider, prepare_res: Res<()>) {
    prepare_res.unwrap();
    let prepared = provider.prepared.take().unwrap();
    assert!(
        prepared.key == SYNTHETIC_KEY
            && prepared.target.auth.single_key_value().unwrap() == SYNTHETIC_KEY
    );
    let mut proposal = json!({
        "version":"m1_inference_proposal_v1", "hypothesis":"safe", "considered_alternative":"none",
        "references":["asset_0"], "expected_observation":"obs", "falsifying_observation":"fail",
        "uncertainty":"low", "rationale":"safe", "next_intent":{"category":"retain","references":["asset_0"]}
    });
    let wrap = |p: &Value| {
        serde_json::to_vec(&json!({"id":"r1","model":"deepseek-v4-pro","status":"completed",
        "output":[{"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":p.to_string()}]}],
        "usage":{"input_tokens":0,"output_tokens":0,"output_tokens_details":{"reasoning_tokens":0}}})).unwrap()
    };
    let safe_body = wrap(&proposal);
    proposal["hypothesis"] = json!(SYNTHETIC_KEY);
    let raw_reflected = wrap(&proposal);
    let escaped = String::from_utf8(raw_reflected.clone())
        .unwrap()
        .replace('s', "\\u0073")
        .into_bytes();
    for (body, expect_safe) in [(escaped, false), (raw_reflected, false), (safe_body, true)] {
        let (addr, h) = serve_once(body);
        let mut target = prepared.target.clone();
        target.endpoint = Endpoint::from_owned(format!("http://{addr}/"));
        let p = Prepared {
            client: sdk_client(Duration::from_secs(10)).unwrap(),
            target,
            request: prepared.request.clone(),
            options: prepared.options.clone(),
            key: prepared.key.clone(),
            digest: prepared.digest.clone(),
            requested_model: prepared.requested_model,
        };
        let end = Instant::now() + Duration::from_secs(10);
        let permit = Permit::new(end);
        assert!(permit.publish(Instant::now(), end));
        let observed = exchange(p, permit, end).unwrap();
        let _ = h.join();
        let admitted = provider.admit(
            observed.0,
            &observed.1,
            observed.2,
            Duration::ZERO,
            &mut TestBasis,
        );
        assert_eq!(admitted.is_ok(), expect_safe);
        if !expect_safe {
            assert!(matches!(admitted, Err("provider_unsafe_response")));
        }
    }
}

fn child_cmd(test: &str, mode: &str, profile: &str, expect: &str) -> Command {
    let filter = format!("m1_reasoning::sdk_transport::provider_key_tests::{test}");
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.env_clear()
        .args(["--exact", &filter, "--test-threads=1"])
        .env(CHILD_MODE, mode)
        .env(CHILD_PROFILE, profile)
        .env(CHILD_EXPECT, expect);
    for var in ["SystemRoot", "LLVM_PROFILE_FILE"] {
        if let Some(val) = std::env::var_os(var) {
            cmd.env(var, val);
        }
    }
    cmd
}

struct Runner<'a>(&'static str, Option<&'a Path>);
impl Runner<'_> {
    fn exec(
        &self,
        mode: &str,
        profile: &str,
        expect: &str,
        file: Option<&OsStr>,
        key: Option<&str>,
    ) {
        let mut cmd = child_cmd(self.0, mode, profile, expect);
        if let Some(dir) = self.1 {
            cmd.env(CHILD_CWD, dir);
        }
        if let Some(s) = file {
            cmd.env("DEEPSEEK_API_KEY_FILE", s);
        }
        if let Some(raw) = key {
            cmd.env("DEEPSEEK_API_KEY", raw);
        }
        let out = cmd.output().unwrap();
        let (so, se) = (
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        assert!(!so.contains(SYNTHETIC_KEY) && !se.contains(SYNTHETIC_KEY));
        if let Some(p) = file.filter(|s| !s.is_empty()).map(|s| s.to_string_lossy()) {
            assert!(!so.contains(&*p) && !se.contains(&*p));
        }
        if let Some(k) = key.filter(|s| s.len() > 4) {
            assert!(!so.contains(k) && !se.contains(k));
        }
        assert!(
            out.status.success() && so.contains("1 passed; 0 failed"),
            "sdk child failed: {mode}"
        );
    }
    fn invalid_file(&self, path: &Path) {
        self.exec("err", PRO, "live_key_invalid", Some(path.as_os_str()), None);
    }
    fn ok(&self, prof: &str, file: Option<&OsStr>, key: Option<&str>, exp: &str) {
        self.exec("ok_exact", prof, exp, file, key);
    }
    fn err(&self, file: Option<&OsStr>, key: Option<&str>, exp: &str) {
        self.exec("err", PRO, exp, file, key);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn file_only_sdk_prepare_loads_protected_key_into_auth_data() {
    if let Ok(mode) = std::env::var(CHILD_MODE) {
        return run_sdk_child(&mode);
    }
    let r = Runner(
        "file_only_sdk_prepare_loads_protected_key_into_auth_data",
        None,
    );
    let dir = TempDir::new("pos");
    for (idx, (mode, content)) in [
        (0o400, format!("{SYNTHETIC_KEY}\n")),
        (0o600, format!("{SYNTHETIC_KEY}\r\n")),
        (0o400, SYNTHETIC_KEY.to_owned()),
    ]
    .into_iter()
    .enumerate()
    {
        let p = dir.0.join(format!("pos_{idx}.key"));
        write_file_mode(&p, content.as_bytes(), mode);
        r.ok(PRO, Some(p.as_os_str()), None, SYNTHETIC_KEY);
    }
    for (idx, (raw, len)) in [
        (vec![b'a'; 4096], "4096"),
        ([vec![b'b'; 4095], b"\n".into()].concat(), "4095"),
        ([vec![b'c'; 4094], b"\r\n".into()].concat(), "4094"),
    ]
    .into_iter()
    .enumerate()
    {
        let p = dir.0.join(format!("bound_{idx}.key"));
        write_file_mode(&p, &raw, 0o400);
        r.exec("ok_len", PRO, len, Some(p.as_os_str()), None);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn file_sourced_key_remains_screened_against_response_reflection() {
    if let Ok(mode) = std::env::var(CHILD_MODE) {
        return run_sdk_child(&mode);
    }
    let dir = TempDir::new("reflect");
    let path = dir.0.join("reflect.key");
    write_file_mode(&path, format!("{SYNTHETIC_KEY}\n").as_bytes(), 0o600);
    let t = "file_sourced_key_remains_screened_against_response_reflection";
    Runner(t, None).exec(
        "reflection",
        PRO,
        SYNTHETIC_KEY,
        Some(path.as_os_str()),
        None,
    );
}

#[test]
fn sdk_key_source_rejects_invalid_files_and_conflicts_without_fallback() {
    if let Ok(mode) = std::env::var(CHILD_MODE) {
        return run_sdk_child(&mode);
    }
    let dir = TempDir::new("conflict");
    let (valid, missing) = (dir.0.join("valid.key"), dir.0.join("missing.key"));
    let key_nl = format!("{SYNTHETIC_KEY}\n");
    write_file_mode(&valid, key_nl.as_bytes(), 0o600);
    write_file_mode(&dir.0.join("relative.key"), key_nl.as_bytes(), 0o600);
    let test = "sdk_key_source_rejects_invalid_files_and_conflicts_without_fallback";
    let r = Runner(test, None);
    r.err(None, None, "live_key_missing");
    Runner(test, Some(&dir.0)).invalid_file(Path::new("relative.key"));
    for (file, key) in [
        (Some(OsStr::new("")), None),
        (Some(missing.as_os_str()), None),
        (Some(valid.as_os_str()), Some("sk-env-conflict")),
        (Some(valid.as_os_str()), Some("")),
        (Some(missing.as_os_str()), Some("sk-env-fallback")),
        (None, Some("")),
        (None, Some("sk\nenv")),
    ] {
        r.err(file, key, "live_key_invalid");
    }
    let (f1, f2) = (
        "fixture-genai-responses-v1",
        profiles::FIXTURE_PRO_V2_PROFILE,
    );
    let rel = OsStr::new("relative.key");
    r.ok(PRO, None, Some("sk-env-compat"), "sk-env-compat");
    r.ok(f1, Some(rel), Some("bad\nkey"), FIXTURE_KEY);
    r.ok(f2, Some(missing.as_os_str()), Some("bad\nkey"), FIXTURE_KEY);
    assert_eq!(
        infrastructure_key(profiles::lookup("deepseek-responses-low-v1").unwrap()),
        Err("inference_unsupported_profile")
    );
}

#[cfg(target_os = "linux")]
#[test]
fn linux_protected_file_policy_enforces_fd_and_token_bounds() {
    if let Ok(mode) = std::env::var(CHILD_MODE) {
        return run_sdk_child(&mode);
    }
    let test = "linux_protected_file_policy_enforces_fd_and_token_bounds";
    let dir = TempDir::new("linux_neg");
    assert_linux_fs_negatives(test, &dir.0);
    assert_linux_content_negatives(test, &dir.0);
    assert_stat_predicate();
}

#[cfg(target_os = "linux")]
fn assert_linux_fs_negatives(test: &'static str, dir: &Path) {
    let r = Runner(test, None);
    let key_bytes = format!("{SYNTHETIC_KEY}\n");
    for mode in [
        0o000, 0o200, 0o440, 0o444, 0o640, 0o644, 0o700, 0o4600, 0o2600, 0o1600,
    ] {
        let p = dir.join(format!("mode_{mode:o}.key"));
        write_file_mode(&p, key_bytes.as_bytes(), mode);
        r.invalid_file(&p);
    }
    let target = dir.join("target.key");
    write_file_mode(&target, key_bytes.as_bytes(), 0o600);
    let leaf_sym = dir.join("leaf_sym.key");
    std::os::unix::fs::symlink(&target, &leaf_sym).unwrap();
    let real_sub = dir.join("real_sub");
    std::fs::create_dir(&real_sub).unwrap();
    write_file_mode(&real_sub.join("k.key"), key_bytes.as_bytes(), 0o600);
    let anc_sym = dir.join("anc_sym");
    std::os::unix::fs::symlink(&real_sub, &anc_sym).unwrap();
    let hard = dir.join("hard.key");
    std::fs::hard_link(&target, &hard).unwrap();
    let sub_dir = dir.join("dir_0600");
    std::fs::create_dir(&sub_dir).unwrap();
    set_mode(&sub_dir, 0o600);
    let fifo = dir.join("fifo.key");
    use rustix::fs::{CWD, FileType, Mode, mknodat};
    mknodat(CWD, &fifo, FileType::Fifo, Mode::from_raw_mode(0o600), 0).unwrap();
    for p in [leaf_sym, anc_sym.join("k.key"), hard, target, sub_dir, fifo] {
        r.invalid_file(&p);
    }
}

#[cfg(target_os = "linux")]
fn assert_linux_content_negatives(test: &'static str, dir: &Path) {
    let r = Runner(test, None);
    let ov_raw = vec![b'x'; 4097];
    let ov_lf = [vec![b'y'; 4096], b"\n".to_vec()].concat();
    let ov_crlf = [vec![b'z'; 4095], b"\r\n".to_vec()].concat();
    let str_cases = "|\n|\r\n|sk-a\r|sk-a\nsk-b\n|sk-a\n\n|sk-a\r\n\r\n| sk-a|sk-a |sk a|sk\ta|\u{00a0}sk-a|sk\x00a|sk\x7fa|export DEEPSEEK_API_KEY=sk-a|A=1\nDEEPSEEK_API_KEY=sk-a";
    let items = [&ov_raw[..], &ov_lf[..], &ov_crlf[..], &[0xff, 0xfe, b'\n']]
        .into_iter()
        .chain(str_cases.split('|').map(str::as_bytes));
    for (idx, bytes) in items.enumerate() {
        let p = dir.join(format!("bad_{idx}.key"));
        write_file_mode(&p, bytes, 0o600);
        r.invalid_file(&p);
    }
    let dotenv_like = dir.join("dotenv_like.key");
    write_file_mode(&dotenv_like, b"DEEPSEEK_API_KEY=sk-only\n", 0o600);
    r.ok(
        PRO,
        Some(dotenv_like.as_os_str()),
        None,
        "DEEPSEEK_API_KEY=sk-only",
    );
}

#[cfg(target_os = "linux")]
fn assert_stat_predicate() {
    use super::super::provider_key::qualify_stat;
    assert_eq!(qualify_stat(true, 1, 0, 0o100400, 1000), Ok(()));
    assert_eq!(qualify_stat(true, 1, 1000, 0o100600, 1000), Ok(()));
    for (f, n, u, m, e) in [
        (true, 1, 1001, 0o100400, 1000),
        (true, 1, 1000, 0o100400, 0),
        (false, 1, 1000, 0o100600, 1000),
        (true, 2, 1000, 0o100600, 1000),
    ] {
        assert_eq!(qualify_stat(f, n, u, m, e), Err("live_key_invalid"));
    }
    if rustix::process::geteuid().as_raw() == 0 {
        let dir = TempDir::new("root_owner");
        let p = dir.0.join("foreign.key");
        write_file_mode(&p, format!("{SYNTHETIC_KEY}\n").as_bytes(), 0o400);
        let fd = std::fs::File::open(&p).unwrap();
        rustix::fs::fchown(&fd, Some(rustix::fs::Uid::from_raw(65534)), None).unwrap();
        let t = "linux_protected_file_policy_enforces_fd_and_token_bounds";
        Runner(t, None).invalid_file(&p);
    }
}

#[cfg(not(target_os = "linux"))]
#[test]
fn non_linux_file_selection_refuses_safely() {
    if let Ok(mode) = std::env::var(CHILD_MODE) {
        return run_sdk_child(&mode);
    }
    let test = "non_linux_file_selection_refuses_safely";
    let dir = TempDir::new("nonlinux");
    let p = dir.0.join("provider.key");
    write_file_mode(&p, format!("{SYNTHETIC_KEY}\n").as_bytes(), 0o600);
    Runner(test, None).invalid_file(&p);
    Runner(test, None).err(Some(p.as_os_str()), Some("sk-env"), "live_key_invalid");
}
