//! Shared Go public-root image build and single-use network-disabled pair lifecycle.
#![allow(dead_code)]

#[path = "m1_public_https_pair/boundary.rs"]
pub(crate) mod boundary;
#[path = "m1_public_https_pair/disposal.rs"]
pub(crate) mod disposal;

use crate::public_process::{kill_and_reap, run_bounded};
#[allow(unused_imports)]
pub(crate) use boundary::{dec_res, read_eof_res, read_frame_raw_res, write_frame_res};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

pub(crate) const LABEL_PKT: &str = "org.duskweave.packet=DW-M1-PUBLIC-HTTPS-WORKER-INTEGRATION-R1";
pub(crate) const ROOT_SHA: &str =
    "427c064216761a1e72a8b30f0d954d08cb6e4435a82091fb865afd20c8497285";
pub(crate) const CLEAN_WAIT: Duration = Duration::from_secs(20);

const DEFAULT_GO_BIN: &str = "/home/ekoku/duskweave-build/go-1.27.3/toolchain/bin/go";
const DEFAULT_WORK_ROOT: &str =
    "/home/ekoku/duskweave-build/go-1.27.3/public-https-worker-integration-r1";
const DOCKER_WRAP: &str =
    "/home/ekoku/duskweave-reports/https-provider-feedback-r1/tools/bin/docker";
const SYS_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
const PAIR_FLAGS: &str = "--network none --ipc none --read-only --cap-drop ALL --security-opt no-new-privileges --pids-limit 32 --memory 128m --memory-swap 128m --cpus 0.5 --ulimit nofile=64:64 --ulimit core=0:0 --log-driver none --interactive";

pub(crate) fn now_ms() -> i64 {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    i64::try_from(d.as_millis()).unwrap()
}

pub(crate) fn sha256_hex(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

fn env_abs_path(var: &str, default: &str) -> PathBuf {
    let raw = std::env::var(var).unwrap_or_else(|_| default.into());
    assert!(!raw.is_empty(), "{var} must not be empty");
    let path = PathBuf::from(&raw);
    assert!(path.is_absolute(), "{var} must be an absolute path: {raw}");
    path
}

fn docker_bin() -> &'static str {
    if Path::new(DOCKER_WRAP).exists() {
        DOCKER_WRAP
    } else {
        "/usr/bin/docker"
    }
}

fn clean_cmd(bin: &str, extra_bin_dir: Option<&Path>) -> Command {
    let path = extra_bin_dir.map_or_else(
        || SYS_PATH.into(),
        |d| format!("{}:{SYS_PATH}", d.display()),
    );
    let mut cmd = Command::new(bin);
    cmd.env_clear().env("PATH", path);
    if let Ok(home) = std::env::var("HOME") {
        cmd.env("HOME", home);
    }
    cmd
}

pub(crate) fn go_cmd(dir: &Path, go_bin: &Path, work_root: &Path) -> Command {
    let mut cmd = clean_cmd(&go_bin.to_string_lossy(), go_bin.parent());
    cmd.current_dir(dir)
        .env("GOENV", "off")
        .env("CGO_ENABLED", "0")
        .env("GOOS", "linux")
        .env("GOARCH", "amd64")
        .env("GOTOOLCHAIN", "local")
        .env("GOPROXY", "off")
        .env("GOSUMDB", "off")
        .env("GOCACHE", work_root.join("gocache"))
        .env("GOMODCACHE", work_root.join("gomodcache"));
    cmd
}

pub(crate) struct InvocationIdentity {
    pub run_tag: String,
    pub run_label: String,
    pub temp_dir: PathBuf,
    pub image_tag: String,
    pub capture_name: String,
    pub exporter_name: String,
}

pub(crate) fn invocation_identity(
    tag_prefix: &str,
    timestamp_ms: i64,
    work_root: &Path,
    suffix: &str,
) -> InvocationIdentity {
    let run_tag = format!("{tag_prefix}-{timestamp_ms}-{}", Uuid::new_v4().simple());
    let run_label = format!("org.duskweave.run={run_tag}");
    let temp_dir = work_root.join(format!("pair-{run_tag}"));
    let image_tag = format!("dw-public-https-pair:{run_tag}");
    let capture_name = format!("dwpubcap-{run_tag}-{suffix}");
    let exporter_name = format!("dwpubexp-{run_tag}-{suffix}");
    InvocationIdentity {
        run_tag,
        run_label,
        temp_dir,
        image_tag,
        capture_name,
        exporter_name,
    }
}

fn docker_run(args: &[&str], stdin: Option<&[u8]>, lbl: &str) -> Result<String, String> {
    run_bounded(clean_cmd(docker_bin(), None).args(args), stdin, lbl)
}

fn append_tar(tar: &mut Vec<u8>, name: &str, mode: u32, data: &[u8]) {
    let mut hdr = [0u8; 512];
    hdr[..name.len()].copy_from_slice(name.as_bytes());
    hdr[100..108].copy_from_slice(format!("{mode:07o}\0").as_bytes());
    hdr[108..124].copy_from_slice(b"0000000\x000000000\0");
    hdr[124..136].copy_from_slice(format!("{:011o}\0", data.len()).as_bytes());
    hdr[136..157].copy_from_slice(b"00000000000\0        0");
    hdr[257..265].copy_from_slice(b"ustar\x0000");
    let sum: u32 = hdr.iter().map(|&b| u32::from(b)).sum();
    hdr[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    tar.extend_from_slice(&hdr);
    tar.extend_from_slice(data);
    tar.extend(std::iter::repeat_n(0u8, (512 - data.len() % 512) % 512));
}

fn build_tar_image(
    lbl: &str,
    tag: &str,
    df: (&str, &[u8]),
    bins: (&[u8], &[u8]),
    pem: Option<&[u8]>,
) -> String {
    let mut tar = Vec::new();
    for (n, m, b) in [
        (df.0, 0o644, df.1),
        ("dw-dns-capture", 0o755, bins.0),
        ("dw-dns-exporter", 0o755, bins.1),
    ] {
        append_tar(&mut tar, n, m, b);
    }
    if let Some(bytes) = pem {
        append_tar(&mut tar, "cacert-2026-11-05.pem", 0o644, bytes);
    }
    tar.extend(std::iter::repeat_n(0u8, 1024));
    let mut cmd = clean_cmd(docker_bin(), None);
    cmd.args(["build", "--pull=false", "--no-cache", "-f", df.0])
        .args(["--label", LABEL_PKT, "--label", lbl, "-t", tag, "-"]);
    run_bounded(&mut cmd, Some(&tar), tag).unwrap();
    docker_run(
        &["image", "inspect", "--format", "{{.Id}}", tag],
        None,
        "inspect",
    )
    .unwrap()
    .trim()
    .into()
}

fn list_owned(lbl: &str, what: &[&str]) -> Result<String, String> {
    let f = format!("label={lbl}");
    let mut c = clean_cmd(docker_bin(), None);
    c.args(what).args(["-q", "--filter", &f]);
    run_bounded(&mut c, None, "list")
}

struct OwnedResources {
    run_label: String,
    temp_dir: PathBuf,
}

impl OwnedResources {
    fn sweep(&self, what: &[&str], rm: &str) -> Result<(), String> {
        for id in list_owned(&self.run_label, what)?.split_whitespace() {
            docker_run(&[rm, "-f", id], None, rm)?;
        }
        list_owned(&self.run_label, what)?
            .trim()
            .is_empty()
            .then_some(())
            .ok_or_else(|| rm.into())
    }

    fn cleanup_strict(&self) -> Result<(), String> {
        let mut errs: Vec<_> = [(&["ps", "-a"][..], "rm"), (&["images"][..], "rmi")]
            .into_iter()
            .filter_map(|(w, rm)| self.sweep(w, rm).err())
            .collect();
        if self.temp_dir.exists() && std::fs::remove_dir_all(&self.temp_dir).is_err() {
            errs.push("temp dir cleanup failed".into());
        }
        errs.is_empty().then_some(()).ok_or_else(|| errs.join("; "))
    }
}

impl Drop for OwnedResources {
    fn drop(&mut self) {
        let _ = self.cleanup_strict();
    }
}

fn parse_warm_metadata(
    raw: &str,
    user: &str,
    exp_img: Option<&str>,
) -> Option<(String, String, String, String)> {
    let p: Vec<&str> = raw.trim().split('|').collect();
    if p.len() != 7 || p[0].is_empty() || exp_img.is_some_and(|e| p[3] != e) {
        return None;
    }
    let cols = (p[1], p[2], p[4], p[5], p[6]);
    (cols == ("true", user, "none", "true", "none"))
        .then(|| (p[0].into(), p[2].into(), p[3].into(), p[4].into()))
}

fn wait_pair_container_warm(
    mut child: Child,
    name: &str,
    user: &str,
    exp_img: Option<&str>,
) -> (Child, (String, String, String, String)) {
    let deadline = Instant::now() + CLEAN_WAIT;
    let fmt = "{{.Id}}|{{.State.Running}}|{{.Config.User}}|{{.Image}}|{{.HostConfig.NetworkMode}}|{{.HostConfig.ReadonlyRootfs}}|{{.HostConfig.IpcMode}}";
    loop {
        let out =
            docker_run(&["inspect", "--format", fmt, name], None, "warm").unwrap_or_else(|e| {
                kill_and_reap(&mut child);
                panic!("{name} inspect: {e}");
            });
        if let Some(meta) = parse_warm_metadata(&out, user, exp_img) {
            return (child, meta);
        }
        if Instant::now() >= deadline {
            kill_and_reap(&mut child);
            panic!("{name} warm: {out}");
        }
        thread::sleep(Duration::from_millis(25));
    }
}

pub(crate) struct PairContainer {
    pub name: String,
    pub container_id: String,
    pub image_id: String,
    pub user: String,
    pub network_mode: String,
    pub child: Option<Child>,
    pub stdin: Option<ChildStdin>,
    pub stdout: Option<ChildStdout>,
    observed_exit: Option<ExitStatus>,
    cleaned: bool,
    wait_timeout: Duration,
    remove_hook: Option<disposal::RemoveHook>,
}

impl PairContainer {
    fn spawn(
        run_label: &str,
        name: &str,
        image_tag: &str,
        exp_img: Option<&str>,
        exporter: bool,
    ) -> Self {
        let (entry, user) = if exporter {
            ("/dw-dns-exporter", "65533:65533")
        } else {
            ("/dw-dns-capture", "65532:65532")
        };
        let mut create = clean_cmd(docker_bin(), None);
        create.args([
            "create", "--name", name, "--label", LABEL_PKT, "--label", run_label,
        ]);
        create.args(PAIR_FLAGS.split_whitespace()).args([
            "--user",
            user,
            "--entrypoint",
            entry,
            image_tag,
        ]);
        run_bounded(&mut create, None, name).unwrap();
        let mut cmd = clean_cmd(docker_bin(), None);
        cmd.args(["start", "-a", "-i", name])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = cmd.spawn().unwrap_or_else(|e| panic!("start {name}: {e}"));
        let (mut child, (container_id, user, image_id, network_mode)) =
            wait_pair_container_warm(child, name, user, exp_img);
        let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
        Self {
            name: name.into(),
            container_id,
            image_id,
            user,
            network_mode,
            child: Some(child),
            stdin,
            stdout,
            observed_exit: None,
            cleaned: false,
            wait_timeout: CLEAN_WAIT,
            remove_hook: None,
        }
    }
}

pub(crate) struct SingleUsePair {
    pub capture: PairContainer,
    pub exporter: PairContainer,
}

impl SingleUsePair {
    pub(crate) fn assert_distinct_network_disabled(&self, exp_img: Option<&str>) {
        assert_ne!(self.capture.container_id, self.exporter.container_id);
        assert_eq!(self.capture.user, "65532:65532");
        assert_eq!(self.exporter.user, "65533:65533");
        assert_eq!(self.capture.network_mode, "none");
        assert_eq!(self.exporter.network_mode, "none");
        assert_eq!(self.capture.image_id, self.exporter.image_id);
        if let Some(expected) = exp_img {
            assert_eq!(self.capture.image_id, expected);
        }
    }
}

pub(crate) struct BuiltPairImage {
    pub run_tag: String,
    pub run_label: String,
    pub image_tag: String,
    pub image_id: String,
    pub capture_bin: Vec<u8>,
    pub exporter_bin: Vec<u8>,
    pub capture_sha256: String,
    pub exporter_sha256: String,
    pub pem: Vec<u8>,
    pub df_pub: Vec<u8>,
    pub go_bin: PathBuf,
    pub work_root: PathBuf,
    resources: OwnedResources,
}

impl BuiltPairImage {
    pub(crate) fn temp_dir(&self) -> &Path {
        &self.resources.temp_dir
    }

    pub(crate) fn prepare_public(tag_prefix: &str) -> Self {
        assert_eq!(
            (std::env::consts::OS, std::env::consts::ARCH),
            ("linux", "x86_64")
        );
        let go_bin = env_abs_path("DW_TEST_PUBLIC_HTTPS_GO", DEFAULT_GO_BIN);
        assert!(go_bin.is_file(), "missing Go binary: {}", go_bin.display());
        let work_root = env_abs_path("DW_TEST_PUBLIC_HTTPS_WORK_ROOT", DEFAULT_WORK_ROOT);
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let go_ver = run_bounded(
            go_cmd(&root.join("boundary"), &go_bin, &work_root).args(["version"]),
            None,
            "go",
        )
        .unwrap();
        assert_eq!(go_ver.trim(), "go version go1.27.3 linux/amd64");
        let dinfo = docker_run(
            &["info", "--format", "{{.OSType}} {{.Architecture}}"],
            None,
            "info",
        )
        .unwrap();
        assert!(dinfo.contains("linux") && (dinfo.contains("x86_64") || dinfo.contains("amd64")));

        let pem = std::fs::read(root.join("boundary/trust/cacert-2026-11-05.pem")).unwrap();
        assert_eq!((pem.len(), sha256_hex(&pem).as_str()), (200_116, ROOT_SHA));
        let df_pub = std::fs::read(root.join("boundary/Dockerfile.https-public")).unwrap();

        let id = invocation_identity(tag_prefix, now_ms(), &work_root, "init");
        let (run_tag, run_label, temp_dir, image_tag) =
            (id.run_tag, id.run_label, id.temp_dir, id.image_tag);
        for d in [
            work_root.join("gocache"),
            work_root.join("gomodcache"),
            temp_dir.clone(),
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        let resources = OwnedResources {
            run_label: run_label.clone(),
            temp_dir: temp_dir.clone(),
        };

        let [capture_bin, exporter_bin] = ["capture", "exporter"].map(|n| {
            let p = temp_dir.join(format!("dw-dns-{n}"));
            let mut c = go_cmd(&root.join("boundary"), &go_bin, &work_root);
            c.args(["build", "-trimpath", "-buildvcs=false", "-o"])
                .arg(&p)
                .arg(format!("./cmd/dw-dns-{n}"));
            run_bounded(&mut c, None, n).unwrap();
            std::fs::read(p).unwrap()
        });
        let (capture_sha256, exporter_sha256) =
            (sha256_hex(&capture_bin), sha256_hex(&exporter_bin));
        let image_id = build_tar_image(
            &run_label,
            &image_tag,
            ("Dockerfile.https-public", &df_pub),
            (&capture_bin, &exporter_bin),
            Some(&pem),
        );
        Self {
            run_tag,
            run_label,
            image_tag,
            image_id,
            capture_bin,
            exporter_bin,
            capture_sha256,
            exporter_sha256,
            pem,
            df_pub,
            go_bin,
            work_root,
            resources,
        }
    }

    pub(crate) fn build_variant_image(
        &self,
        suffix: &str,
        df: (&str, &[u8]),
        pem: Option<&[u8]>,
    ) -> (String, String) {
        let tag = format!("dw-public-https-{suffix}:{}", self.run_tag);
        let id = build_tar_image(
            &self.run_label,
            &tag,
            df,
            (&self.capture_bin, &self.exporter_bin),
            pem,
        );
        (tag, id)
    }

    pub(crate) fn spawn_pair(&self, suffix: &str) -> SingleUsePair {
        self.spawn_pair_for(suffix, &self.image_tag, Some(&self.image_id))
    }

    pub(crate) fn spawn_pair_for(
        &self,
        suffix: &str,
        image_tag: &str,
        expected_image_id: Option<&str>,
    ) -> SingleUsePair {
        let capture = PairContainer::spawn(
            &self.run_label,
            &format!("dwpubcap-{}-{suffix}", self.run_tag),
            image_tag,
            expected_image_id,
            false,
        );
        let exporter = PairContainer::spawn(
            &self.run_label,
            &format!("dwpubexp-{}-{suffix}", self.run_tag),
            image_tag,
            expected_image_id,
            true,
        );
        let pair = SingleUsePair { capture, exporter };
        pair.assert_distinct_network_disabled(expected_image_id);
        pair
    }

    pub(crate) fn spawn_capture_only(&self, suffix: &str) -> PairContainer {
        PairContainer::spawn(
            &self.run_label,
            &format!("dwpubneg-{}-{suffix}", self.run_tag),
            &self.image_tag,
            Some(&self.image_id),
            false,
        )
    }

    pub(crate) fn cleanup(self) -> Result<(), String> {
        self.resources.cleanup_strict()
    }
}
