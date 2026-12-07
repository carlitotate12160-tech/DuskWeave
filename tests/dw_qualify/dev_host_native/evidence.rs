//! Protected verifier request parsing, binary/boot verification, and exclusive witness creation.

use duskweave::{Fail, Res};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use uuid::Uuid;

pub(super) const MAX_REQ_WITNESS_BYTES: usize = 16_384;
pub(super) const NATIVE_REQ_VERSION: &str = "m1_dev_native_verifier_v1";
pub(super) const NATIVE_WITNESS_VERSION: &str = "m1_dev_native_witness_v1";
const BIN_DIR: &str = "/usr/local/libexec/duskweave";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct NativeVerifierRequest {
    pub version: String,
    pub operation_id: String,
    pub nonce: String,
    pub source_commit: String,
    pub source_tree: String,
    pub native_test_exe: String,
    pub native_test_sha256: String,
    pub image_digest: String,
    pub boot_id: String,
    pub launcher_sha256: String,
    pub capture_sha256: String,
    pub exporter_sha256: String,
    pub witness_path: String,
    pub resolver_ipv4: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct NativeScenarioOutcome {
    pub passed: bool,
    pub duration_ms: u64,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct NativeCompletionWitness {
    pub version: String,
    pub operation_id: String,
    pub nonce: String,
    pub source_commit: String,
    pub source_tree: String,
    pub native_test_exe: String,
    pub native_test_sha256: String,
    pub image_digest: String,
    pub boot_id: String,
    pub launcher_sha256: String,
    pub capture_sha256: String,
    pub exporter_sha256: String,
    pub disposal_confirmed: bool,
    pub confinement_verified: bool,
    pub stop_within_1000ms: bool,
    pub scenarios: BTreeMap<String, NativeScenarioOutcome>,
}

fn is_hex_lower(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn verifier_req_fields_valid(req: &NativeVerifierRequest) -> bool {
    let checks = [
        Uuid::parse_str(&req.operation_id).is_ok_and(|u| !u.is_nil()),
        Uuid::parse_str(&req.boot_id).is_ok_and(|u| !u.is_nil()),
        is_hex_lower(&req.nonce, 32),
        is_hex_lower(&req.source_commit, 40),
        is_hex_lower(&req.source_tree, 40),
        is_hex_lower(&req.native_test_sha256, 64),
        is_hex_lower(&req.launcher_sha256, 64),
        is_hex_lower(&req.capture_sha256, 64),
        is_hex_lower(&req.exporter_sha256, 64),
        Path::new(&req.witness_path).is_absolute(),
        Path::new(&req.native_test_exe).is_absolute(),
        req.version == NATIVE_REQ_VERSION,
    ];
    checks.into_iter().all(std::convert::identity)
}

pub(super) fn parse_verifier_request_bytes(raw: &[u8]) -> Res<NativeVerifierRequest> {
    if raw.is_empty() || raw.len() > MAX_REQ_WITNESS_BYTES {
        return Err(Fail::Config("native_req_size_invalid"));
    }
    let text = std::str::from_utf8(raw).map_err(|_| Fail::Config("native_req_non_utf8"))?;
    let req: NativeVerifierRequest =
        serde_json::from_str(text).map_err(|_| Fail::Config("native_req_malformed"))?;
    if !verifier_req_fields_valid(&req) {
        return Err(Fail::Config("native_req_fields_invalid"));
    }
    Ok(req)
}

pub(super) fn read_stdin_request() -> Res<NativeVerifierRequest> {
    let mut buf = Vec::new();
    std::io::stdin()
        .take((MAX_REQ_WITNESS_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|_| Fail::Config("native_req_stdin_failed"))?;
    parse_verifier_request_bytes(&buf)
}

fn sha256_file(path: &Path) -> Res<String> {
    let mut f = File::open(path).map_err(|_| Fail::Config("live_host_unqualified"))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65_536];
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|_| Fail::Config("live_host_unqualified"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

fn check_env_and_root() -> Res<()> {
    let forbidden = std::env::vars().any(|(k, _)| k.starts_with("TEST_") || k.starts_with("DW_"));
    if forbidden {
        return Err(Fail::Config("native_verifier_forbidden_env"));
    }
    if rustix::process::geteuid().as_raw() != 0 {
        return Err(Fail::Config("native_verifier_requires_root"));
    }
    Ok(())
}

fn check_installed_bins_digest(req: &NativeVerifierRequest) -> Res<()> {
    let bins = [
        ("dw-boundary-launcher", &req.launcher_sha256),
        ("dw-dns-capture", &req.capture_sha256),
        ("dw-dns-exporter", &req.exporter_sha256),
    ];
    for (name, exp) in bins {
        if sha256_file(&Path::new(BIN_DIR).join(name))? != *exp {
            return Err(Fail::Config("native_verifier_installed_bin_mismatch"));
        }
    }
    Ok(())
}

pub(super) fn verify_runtime_host_identity(req: &NativeVerifierRequest) -> Res<()> {
    check_env_and_root()?;
    let boot_raw = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map_err(|_| Fail::Config("live_host_unqualified"))?;
    let boot =
        Uuid::parse_str(boot_raw.trim()).map_err(|_| Fail::Config("live_host_unqualified"))?;
    if boot.to_string() != req.boot_id {
        return Err(Fail::Config("native_verifier_boot_id_mismatch"));
    }
    check_installed_bins_digest(req)?;
    crate::docker::qualify(&req.image_digest)
}

pub(super) fn write_exclusive_witness(
    req: &NativeVerifierRequest,
    scenarios: BTreeMap<String, NativeScenarioOutcome>,
    disposal_confirmed: bool,
    confinement_verified: bool,
    stop_within_1000ms: bool,
) -> Res<()> {
    let witness = NativeCompletionWitness {
        version: NATIVE_WITNESS_VERSION.to_owned(),
        operation_id: req.operation_id.clone(),
        nonce: req.nonce.clone(),
        source_commit: req.source_commit.clone(),
        source_tree: req.source_tree.clone(),
        native_test_exe: req.native_test_exe.clone(),
        native_test_sha256: req.native_test_sha256.clone(),
        image_digest: req.image_digest.clone(),
        boot_id: req.boot_id.clone(),
        launcher_sha256: req.launcher_sha256.clone(),
        capture_sha256: req.capture_sha256.clone(),
        exporter_sha256: req.exporter_sha256.clone(),
        disposal_confirmed,
        confinement_verified,
        stop_within_1000ms,
        scenarios,
    };
    let mut raw = serde_json::to_vec_pretty(&witness)
        .map_err(|_| Fail::Config("native_witness_serialize_failed"))?;
    raw.push(b'\n');
    if raw.len() > MAX_REQ_WITNESS_BYTES {
        return Err(Fail::Config("native_witness_oversize"));
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o400)
        .open(&req.witness_path)
        .map_err(|_| Fail::Config("native_witness_create_failed"))?;
    file.write_all(&raw)
        .and_then(|()| file.sync_all())
        .map_err(|_| Fail::Config("native_witness_write_failed"))
}

pub(super) fn verify_worker_host_config(json_str: &str) -> Res<()> {
    let v: serde_json::Value = serde_json::from_str(json_str.trim())
        .map_err(|_| Fail::Config("worker_inspect_malformed"))?;
    let nofile_ok = v["Ulimits"].as_array().is_some_and(|a| {
        a.iter()
            .any(|u| u["Name"] == "nofile" && u["Soft"] == 64 && u["Hard"] == 64)
    });
    let core_ok = v["Ulimits"].as_array().is_some_and(|a| {
        a.iter()
            .any(|u| u["Name"] == "core" && u["Soft"] == 0 && u["Hard"] == 0)
    });
    let nnp_ok = v["SecurityOpt"].as_array().is_some_and(|a| {
        a.iter().any(|s| {
            s.as_str()
                .is_some_and(|x| x == "no-new-privileges" || x == "no-new-privileges:true")
        })
    });
    let cap_add_empty =
        v["CapAdd"].is_null() || v["CapAdd"].as_array().is_some_and(|a| a.is_empty());
    let cap_ok = cap_add_empty
        && v["CapDrop"]
            .as_array()
            .is_some_and(|a| a.len() == 1 && a[0] == "ALL");
    let ok = [
        v["NetworkMode"] == "none",
        v["ReadonlyRootfs"] == true,
        v["LogConfig"]["Type"] == "none",
        cap_ok,
        nnp_ok,
        v["PidsLimit"] == 32,
        v["Memory"] == 134_217_728,
        v["MemorySwap"] == 134_217_728,
        v["NanoCpus"] == 500_000_000,
        nofile_ok,
        core_ok,
    ]
    .into_iter()
    .all(std::convert::identity);
    if !ok {
        return Err(Fail::Config("worker_confinement_mismatch"));
    }
    Ok(())
}
