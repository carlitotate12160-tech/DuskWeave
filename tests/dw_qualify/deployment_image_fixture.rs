//! In-memory linux/arm64 OCI tar image builder and owned PG container detection.

use super::super::super::descriptor::sha256_hex;
use super::super::input::os_random_hex;
use super::deployment_resources::OwnedDockerImage;
use std::io::Write;
use std::process::{Command, Stdio};

pub(super) fn detect_pg_container_or_fail() -> (String, bool) {
    for candidate in ["dw-live-dns-20261030-pg", "dwpg"] {
        let out = Command::new("/usr/bin/docker")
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
    tag_prefix: &str,
    capture_bytes: &[u8],
    exporter_bytes: &[u8],
    ca_bytes: &[u8],
) -> OwnedDockerImage {
    let unique = os_random_hex(6).expect("image tag random");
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
    let repo_tag = format!("dw-pdc-fix1:{tag_prefix}-{unique}");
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

    let mut child = Command::new("/usr/bin/docker")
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
    // Register ownership immediately after successful `docker load`, before post-load inspection.
    let mut owned = OwnedDockerImage::new_loaded(repo_tag.clone());
    let insp = Command::new("/usr/bin/docker")
        .args(["image", "inspect", "--format", "{{.Id}}", &repo_tag])
        .output()
        .expect("inspect loaded image id");
    assert!(
        insp.status.success(),
        "docker image inspect {repo_tag} failed: {}",
        String::from_utf8_lossy(&insp.stderr)
    );
    let actual_id = String::from_utf8_lossy(&insp.stdout).trim().to_owned();
    assert!(
        actual_id.starts_with("sha256:") && actual_id.len() == 71,
        "unexpected loaded image id: {actual_id}"
    );
    owned.set_verified_digest(actual_id);
    owned
}
