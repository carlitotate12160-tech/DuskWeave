//! In-memory linux/arm64 OCI tar image builder and fail-closed sudo root test harness.

use super::super::super::descriptor::sha256_hex;
use rustix::fs::Mode;
use rustix::process::geteuid;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub(super) fn detect_pg_container_or_fail() -> (String, bool) {
    for candidate in ["dw-live-dns-20261030-pg", "dwpg"] {
        let out = Command::new("docker")
            .args([
                "inspect",
                "--format",
                "{{.State.Running}}|{{.HostConfig.LogConfig.Type}}",
                candidate,
            ])
            .output();
        if let Ok(o) = out
            && o.status.success()
        {
            let text = String::from_utf8_lossy(&o.stdout);
            let mut parts = text.trim().splitn(2, '|');
            if parts.next() == Some("true") {
                let log_none = parts.next() == Some("none");
                return (candidate.to_owned(), log_none);
            }
        }
    }
    panic!(
        "missing prerequisite: running Docker PostgreSQL container dw-live-dns-20261030-pg or dwpg"
    )
}

pub(super) fn forward_llvm_profile(cmd: &mut Command, suffix: &str) {
    if let Ok(prof) = std::env::var("LLVM_PROFILE_FILE") {
        let p = PathBuf::from(&prof);
        let dir = p.parent().unwrap_or_else(|| Path::new("/tmp"));
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("w0-root");
        let stem = name.strip_suffix(".profraw").unwrap_or(name);
        let root_prof = dir.join(format!("{stem}_{suffix}_%p_%m.profraw"));
        cmd.arg(format!("LLVM_PROFILE_FILE={}", root_prof.display()));
    }
}

pub(super) fn reexec_root_or_run(test_full_name: &str) -> bool {
    let is_root = geteuid().as_raw() == 0;
    let has_cargo_leak = std::env::var_os("CARGO_PKG_LICENSE_FILE").is_some();
    if is_root && !has_cargo_leak {
        rustix::process::umask(Mode::from_bits_truncate(0o022));
        let _ = detect_pg_container_or_fail();
        return true;
    }
    if !is_root {
        let sudo_ok = Command::new("/usr/bin/sudo")
            .args(["-n", "true"])
            .status()
            .is_ok_and(|s| s.success());
        assert!(
            sudo_ok,
            "missing prerequisite: noninteractive `/usr/bin/sudo -n` root access required for {test_full_name}"
        );
    }
    let _ = detect_pg_container_or_fail();
    let exe = std::env::current_exe().expect("current test exe");
    let mut cmd = if is_root {
        let mut c = Command::new("/usr/bin/env");
        c.arg("-i");
        c
    } else {
        let mut c = Command::new("/usr/bin/sudo");
        c.arg("-n").arg("env").arg("-i");
        c
    };
    let path_val = std::env::var("PATH").unwrap_or_else(|_| {
        "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_owned()
    });
    cmd.arg(format!("PATH={path_val}"));
    cmd.arg("RUST_TEST_THREADS=1");
    forward_llvm_profile(&mut cmd, "root");
    cmd.arg(&exe)
        .args(["--exact", test_full_name, "--nocapture"]);
    let out = cmd.output().expect("spawn root test child");
    assert!(
        out.status.success(),
        "root child {test_full_name} failed ({:?}):\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    false
}

pub(super) fn make_elf64_aarch64_bytes(tag: &str) -> Vec<u8> {
    let mut buf = vec![0u8; 4096];
    buf[0..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
    buf[4] = 2;
    buf[5] = 1;
    buf[6] = 1;
    buf[16..18].copy_from_slice(&3u16.to_le_bytes());
    buf[18..20].copy_from_slice(&183u16.to_le_bytes());
    buf[20..24].copy_from_slice(&1u32.to_le_bytes());
    let t = tag.as_bytes();
    let end = 64 + t.len().min(512);
    buf[64..end].copy_from_slice(&t[..end - 64]);
    buf
}

fn write_tar_header(name: &str, mode: u32, size: usize, is_dir: bool) -> [u8; 512] {
    let mut hdr = [0u8; 512];
    let nb = name.as_bytes();
    hdr[..nb.len().min(100)].copy_from_slice(&nb[..nb.len().min(100)]);
    hdr[100..108].copy_from_slice(format!("{mode:07o}\0").as_bytes());
    hdr[108..116].copy_from_slice(b"0000000\0");
    hdr[116..124].copy_from_slice(b"0000000\0");
    hdr[124..136].copy_from_slice(format!("{size:011o}\0").as_bytes());
    hdr[136..148].copy_from_slice(b"00000000000\0");
    hdr[148..156].fill(b' ');
    hdr[156] = if is_dir { b'5' } else { b'0' };
    hdr[257..263].copy_from_slice(b"ustar\0");
    hdr[263..265].copy_from_slice(b"00");
    let csum: u32 = hdr.iter().map(|&b| b as u32).sum();
    hdr[148..156].copy_from_slice(format!("{csum:06o}\0 ").as_bytes());
    hdr
}

fn append_tar_entry(out: &mut Vec<u8>, name: &str, mode: u32, data: Option<&[u8]>) {
    let is_dir = data.is_none();
    let bytes = data.unwrap_or(&[]);
    out.extend_from_slice(&write_tar_header(name, mode, bytes.len(), is_dir));
    if !bytes.is_empty() {
        out.extend_from_slice(bytes);
        let pad = (512 - (bytes.len() % 512)) % 512;
        out.resize(out.len() + pad, 0);
    }
}

pub(super) fn build_and_load_oci_arm64_image(
    tag: &str,
    capture_bytes: &[u8],
    exporter_bytes: &[u8],
    ca_bytes: &[u8],
) -> (String, String) {
    let mut layer = Vec::new();
    append_tar_entry(&mut layer, "etc/", 0o755, None);
    append_tar_entry(&mut layer, "etc/duskweave/", 0o755, None);
    append_tar_entry(
        &mut layer,
        "etc/duskweave/public-roots-2026-11-05.pem",
        0o444,
        Some(ca_bytes),
    );
    append_tar_entry(&mut layer, "dw-dns-capture", 0o555, Some(capture_bytes));
    append_tar_entry(&mut layer, "dw-dns-exporter", 0o555, Some(exporter_bytes));
    layer.resize(layer.len() + 1024, 0);

    let diff_id = format!("sha256:{}", sha256_hex(&layer));
    let config_json = serde_json::json!({
        "architecture": "arm64",
        "os": "linux",
        "config": { "Entrypoint": ["/dw-dns-exporter"] },
        "rootfs": { "type": "layers", "diff_ids": [diff_id] }
    })
    .to_string();
    let config_hex = sha256_hex(config_json.as_bytes());
    let config_name = format!("{config_hex}.json");
    let repo_tag = format!("dw-pdc-test:{tag}");
    let manifest_json = serde_json::json!([{
        "Config": config_name,
        "RepoTags": [repo_tag],
        "Layers": ["layer.tar"]
    }])
    .to_string();

    let mut top = Vec::new();
    append_tar_entry(&mut top, &config_name, 0o644, Some(config_json.as_bytes()));
    append_tar_entry(&mut top, "layer.tar", 0o644, Some(&layer));
    append_tar_entry(
        &mut top,
        "manifest.json",
        0o644,
        Some(manifest_json.as_bytes()),
    );
    top.resize(top.len() + 1024, 0);

    let mut child = Command::new("docker")
        .arg("load")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn docker load");
    child
        .stdin
        .as_mut()
        .expect("stdin")
        .write_all(&top)
        .expect("write tar");
    let out = child.wait_with_output().expect("wait docker load");
    assert!(
        out.status.success(),
        "docker load failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    (repo_tag, format!("sha256:{config_hex}"))
}

pub(super) fn cleanup_pg_artifacts(container: &str, db: &str, role_prefix: &str) {
    let sql = format!(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{db}' AND pid <> pg_backend_pid();\n\
         DROP DATABASE IF EXISTS {db};\n\
         DO $$ DECLARE r text; BEGIN FOR r IN SELECT rolname FROM pg_roles WHERE rolname LIKE '{role_prefix}_%' LOOP EXECUTE format('DROP ROLE %I', r); END LOOP; END $$;"
    );
    if let Ok(mut child) = Command::new("docker")
        .args([
            "exec", "-i", container, "psql", "-X", "-U", "postgres", "-d", "postgres",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(sql.as_bytes());
        }
        let _ = child.wait();
    }
}
