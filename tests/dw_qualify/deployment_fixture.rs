//! Isolated protected workspace, synthetic git/bundle builder, OCI linux/arm64 loader, and sudo root runner.

use super::super::super::descriptor::{
    BINARY_MEMBERS, DESCRIPTOR_FILENAME, FIXED_MEMBERS, MAX_DESCRIPTOR_BYTES, MemberEntry,
    PLATFORM, PUBLIC_ROOT_CERT_COUNT, PUBLIC_ROOT_MEMBER, PUBLIC_ROOT_SHA256, PUBLIC_ROOT_SIZE,
    PUBLIC_ROOT_SOURCE_REL, PUBLIC_ROOT_VERSION, PURPOSE, PublicReleaseDescriptor,
    RELEASE_BASELINE_COMMIT, RELEASE_BASELINE_TREE, RUN_PROFILE, SCHEMA_REVISION, sha256_hex,
};
use super::super::input::{DeployEnv, os_random_hex};
use super::deployment_image_fixture::{
    build_and_load_oci_arm64_image, cleanup_pg_artifacts, detect_pg_container_or_fail,
    make_elf64_aarch64_bytes,
};
use rustix::process::{getegid, geteuid};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) struct TestWorkspace {
    pub root: PathBuf,
    pub pkg_dir: PathBuf,
    pub op_dir: PathBuf,
    pub op_exe: PathBuf,
    pub report_root: PathBuf,
    pub config_root: PathBuf,
    pub install_bin_dir: PathBuf,
    pub active_manifest: PathBuf,
    pub lock_path: PathBuf,
    pub build_commit: String,
    pub build_tree: String,
    pub op_commit: String,
    pub op_tree: String,
    pub op_sha256: String,
    pub descriptor_sha256: String,
    pub image_digest: String,
    pub loaded_image_ref: Option<String>,
    pub pg_database: Option<String>,
    pub pg_role_prefix: Option<String>,
    pub pg_container: String,
}

impl Drop for TestWorkspace {
    fn drop(&mut self) {
        if let (Some(db), Some(pfx)) = (&self.pg_database, &self.pg_role_prefix) {
            cleanup_pg_artifacts(&self.pg_container, db, pfx);
        }
        if let Some(ref img) = self.loaded_image_ref {
            let _ = Command::new("docker").args(["rmi", "-f", img]).output();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "dw-test")
        .env("GIT_AUTHOR_EMAIL", "dw@test.local")
        .env("GIT_COMMITTER_NAME", "dw-test")
        .env("GIT_COMMITTER_EMAIL", "dw@test.local")
        .args(args)
        .output()
        .expect("git invocation");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn init_git_repo(dir: &Path) -> (String, String, String, String) {
    fs::create_dir_all(dir.join("src/bin/dw-qualify")).expect("mkdir src");
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname=\"dw-test\"\nversion=\"0.0.0\"\n",
    )
    .expect("cargo toml");
    fs::write(dir.join("src/bin/dw-qualify/main.rs"), "fn main() {}\n").expect("main.rs");
    run_git(dir, &["init", "-q"]);
    run_git(dir, &["add", "."]);
    run_git(dir, &["commit", "-q", "-m", "base"]);
    let base_commit = run_git(dir, &["rev-parse", "HEAD"]);
    fs::write(
        dir.join("src/bin/dw-qualify/main.rs"),
        "fn main() { /* cand */ }\n",
    )
    .expect("update main");
    run_git(dir, &["add", "src/bin/dw-qualify/main.rs"]);
    run_git(dir, &["commit", "-q", "-m", "cand"]);
    let head_commit = run_git(dir, &["rev-parse", "HEAD"]);
    let head_tree = run_git(dir, &["rev-parse", "HEAD^{tree}"]);
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o755));
    (base_commit, head_commit, head_tree, String::new())
}

fn chmod_dirs_0755(dir: &Path) {
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o755));
    if let Ok(rd) = fs::read_dir(dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if ent.file_type().is_ok_and(|t| t.is_dir()) {
                chmod_dirs_0755(&p);
            }
        }
    }
}

fn chmod_tree_protected(path: &Path) {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.is_dir() {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o755));
            if let Ok(rd) = fs::read_dir(path) {
                for ent in rd.flatten() {
                    chmod_tree_protected(&ent.path());
                }
            }
        } else {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o444));
        }
    }
}

fn write_one_pkg_member(
    pkg_dir: &Path,
    m: &str,
    bins: &BTreeMap<&str, Vec<u8>>,
    ca_bytes: &[u8],
    tag: &str,
) -> MemberEntry {
    let content = if let Some(b) = bins.get(m) {
        b.clone()
    } else if m == PUBLIC_ROOT_MEMBER {
        ca_bytes.to_vec()
    } else {
        format!("{m}-{tag}\n").into_bytes()
    };
    let target = pkg_dir.join(m);
    if let Some(p) = target.parent() {
        fs::create_dir_all(p).expect("mkdir member parent");
        fs::set_permissions(p, fs::Permissions::from_mode(0o755)).expect("chmod parent");
    }
    fs::write(&target, &content).expect("write pkg member");
    let mode = if BINARY_MEMBERS.contains(&m) {
        0o555
    } else {
        0o444
    };
    fs::set_permissions(&target, fs::Permissions::from_mode(mode)).expect("chmod member");
    MemberEntry {
        path: m.to_owned(),
        size: content.len() as u64,
        sha256: sha256_hex(&content),
    }
}

struct FixtureBundleArgs<'a> {
    pkg_dir: &'a Path,
    build_commit: &'a str,
    build_tree: &'a str,
    op_commit: &'a str,
    op_tree: &'a str,
    tag: &'a str,
}

struct FixtureImageAssets {
    bins: BTreeMap<&'static str, Vec<u8>>,
    ca_bytes: Vec<u8>,
    loaded_image_ref: Option<String>,
    image_digest: String,
}

fn write_package_bundle(args: &FixtureBundleArgs<'_>, img: &FixtureImageAssets) -> String {
    let members = FIXED_MEMBERS
        .iter()
        .map(|m| write_one_pkg_member(args.pkg_dir, m, &img.bins, &img.ca_bytes, args.tag))
        .collect();
    let desc = PublicReleaseDescriptor {
        schema_version: 1,
        schema_revision: SCHEMA_REVISION.to_owned(),
        purpose: PURPOSE.to_owned(),
        run_profile: RUN_PROFILE.to_owned(),
        platform: PLATFORM.to_owned(),
        release_baseline_commit: RELEASE_BASELINE_COMMIT.to_owned(),
        release_baseline_tree: RELEASE_BASELINE_TREE.to_owned(),
        build_source_commit: args.build_commit.to_owned(),
        build_source_tree: args.build_tree.to_owned(),
        driver_commit: args.op_commit.to_owned(),
        driver_tree: args.op_tree.to_owned(),
        image_ref: img
            .loaded_image_ref
            .clone()
            .unwrap_or_else(|| "dw-pdc-test:offline".to_owned()),
        image_digest: img.image_digest.clone(),
        public_root_version: PUBLIC_ROOT_VERSION.to_owned(),
        public_root_sha256: PUBLIC_ROOT_SHA256.to_owned(),
        public_root_size: PUBLIC_ROOT_SIZE,
        public_root_cert_count: PUBLIC_ROOT_CERT_COUNT,
        synthetic_fixture: true,
        members,
    };
    let mut desc_bytes = serde_json::to_vec_pretty(&desc).expect("serialize desc");
    desc_bytes.push(b'\n');
    assert!(desc_bytes.len() <= MAX_DESCRIPTOR_BYTES);
    let descriptor_sha256 = sha256_hex(&desc_bytes);
    fs::write(args.pkg_dir.join(DESCRIPTOR_FILENAME), &desc_bytes).expect("write desc");
    fs::set_permissions(
        args.pkg_dir.join(DESCRIPTOR_FILENAME),
        fs::Permissions::from_mode(0o444),
    )
    .expect("chmod desc");
    descriptor_sha256
}

fn init_host_dirs_and_proc(root: &Path, op_dir: &Path, src_dir: &Path) {
    let etc_dir = root.join("etc/duskweave/m1");
    let run_dir = root.join("run/duskweave/m1");
    let srv_dir = root.join("srv/duskweave");
    let rpt_parent = srv_dir.join("reports");
    let install_bin_dir = root.join("usr/local/libexec/duskweave");
    let proc_root = root.join("proc");
    for d in [
        &etc_dir,
        &run_dir,
        &srv_dir,
        &rpt_parent,
        &install_bin_dir,
        &proc_root.join("sys/kernel/random"),
        &proc_root.join("sys/fs"),
    ] {
        fs::create_dir_all(d).expect("mkdir sub");
    }
    chmod_dirs_0755(root);
    chmod_tree_protected(op_dir);
    chmod_tree_protected(src_dir);
    fs::set_permissions(&run_dir, fs::Permissions::from_mode(0o700)).expect("chmod control root");
    fs::write(
        proc_root.join("sys/kernel/random/boot_id"),
        "22222222-2222-4222-8222-222222222222\n",
    )
    .unwrap();
    fs::write(
        proc_root.join("swaps"),
        "Filename\tType\tSize\tUsed\tPriority\n",
    )
    .unwrap();
    fs::write(proc_root.join("sys/kernel/core_pattern"), "|/bin/false\n").unwrap();
    fs::write(proc_root.join("sys/fs/suid_dumpable"), "0\n").unwrap();
    fs::write(
        etc_dir.join(".live-dns-owner"),
        "DW-IMPLEMENT-M1-LIVE-DNS-GENAI\n",
    )
    .unwrap();
    fs::set_permissions(
        etc_dir.join(".live-dns-owner"),
        fs::Permissions::from_mode(0o400),
    )
    .unwrap();
}

fn init_host_accounts_and_bins(root: &Path) {
    let run_dir = root.join("run/duskweave/m1");
    let core_uid_path = root.join("srv/duskweave/.core-account-uid");
    let install_bin_dir = root.join("usr/local/libexec/duskweave");
    let (core_acc, core_uid, core_gid) = if geteuid().as_raw() == 0 {
        let _ = rustix::fs::chown(
            &run_dir,
            Some(rustix::fs::Uid::from_raw(65534)),
            Some(rustix::fs::Gid::from_raw(65534)),
        );
        ("nobody", 65534u32, 65534u32)
    } else {
        (
            "nobody",
            geteuid().as_raw().max(1000),
            getegid().as_raw().max(1000),
        )
    };
    fs::write(&core_uid_path, format!("{core_uid}\n")).unwrap();
    fs::set_permissions(&core_uid_path, fs::Permissions::from_mode(0o400)).unwrap();
    fs::write(
        root.join("passwd"),
        format!("{core_acc}:x:{core_uid}:{core_gid}:core:/nonexistent:/bin/false\n"),
    )
    .unwrap();
    fs::write(root.join("group"), format!("nogroup:x:{core_gid}:\n")).unwrap();
    let sudoers = root.join("sudoers");
    fs::write(&sudoers, format!("{core_acc} ALL=(root) NOPASSWD: /usr/local/libexec/duskweave/dw-boundary-launcher \"\"\n")).unwrap();
    fs::set_permissions(&sudoers, fs::Permissions::from_mode(0o400)).unwrap();
    for b in BINARY_MEMBERS {
        let p = install_bin_dir.join(b);
        fs::write(&p, make_elf64_aarch64_bytes(&format!("old-{b}"))).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o555)).unwrap();
    }
}

fn build_fixture_bins_and_image(tag: &str, id: u64, with_docker_image: bool) -> FixtureImageAssets {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let ca_bytes = fs::read(repo_root.join(PUBLIC_ROOT_SOURCE_REL)).expect("read repo CA");
    let mut bins = BTreeMap::new();
    for b in BINARY_MEMBERS {
        bins.insert(b, make_elf64_aarch64_bytes(&format!("cand-{b}-{tag}")));
    }
    let (loaded_image_ref, image_digest) = if with_docker_image {
        let (r, d) = build_and_load_oci_arm64_image(
            &format!("{}_{}", std::process::id(), id),
            &bins["dw-dns-capture"],
            &bins["dw-dns-exporter"],
            &ca_bytes,
        );
        (Some(r), d)
    } else {
        (None, format!("sha256:{}", sha256_hex(b"dummy-img")))
    };
    FixtureImageAssets {
        bins,
        ca_bytes,
        loaded_image_ref,
        image_digest,
    }
}

impl TestWorkspace {
    pub(super) fn create(tag: &str, with_docker_image: bool) -> (Self, String, String, String) {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("dw_pdc_{}_{}_{}", tag, std::process::id(), id));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create workspace");
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).expect("chmod workspace");
        let op_dir = root.join("op-src");
        let (_, op_commit, op_tree, _) = init_git_repo(&op_dir);
        let src_dir = root.join("build-src");
        let (baseline_commit, build_commit, build_tree, _) = init_git_repo(&src_dir);
        let op_exe_bytes = make_elf64_aarch64_bytes("dw-qualify-test-op");
        let op_sha256 = sha256_hex(&op_exe_bytes);
        let op_exe = root.join("dw-qualify-op");
        fs::write(&op_exe, &op_exe_bytes).expect("write op exe");
        fs::set_permissions(&op_exe, fs::Permissions::from_mode(0o555)).expect("chmod op exe");
        let pkg_dir = root.join("package");
        fs::create_dir_all(&pkg_dir).expect("mkdir pkg");
        fs::set_permissions(&pkg_dir, fs::Permissions::from_mode(0o755)).expect("chmod pkg");
        let img = build_fixture_bins_and_image(tag, id, with_docker_image);
        let descriptor_sha256 = write_package_bundle(
            &FixtureBundleArgs {
                pkg_dir: &pkg_dir,
                build_commit: &build_commit,
                build_tree: &build_tree,
                op_commit: &op_commit,
                op_tree: &op_tree,
                tag,
            },
            &img,
        );
        init_host_dirs_and_proc(&root, &op_dir, &src_dir);
        init_host_accounts_and_bins(&root);
        let (pg_container, _log_none) = if geteuid().as_raw() == 0 {
            detect_pg_container_or_fail()
        } else {
            ("dw-live-dns-20261030-pg".to_owned(), true)
        };
        let etc_dir = root.join("etc/duskweave/m1");
        let ws = Self {
            report_root: root.join("srv/duskweave/reports/candidate"),
            config_root: etc_dir.join("candidate"),
            active_manifest: etc_dir.join("deployment.json"),
            lock_path: root.join("run/duskweave/op.lock"),
            install_bin_dir: root.join("usr/local/libexec/duskweave"),
            root,
            pkg_dir,
            op_dir,
            op_exe,
            build_commit,
            build_tree,
            op_commit,
            op_tree,
            op_sha256,
            descriptor_sha256,
            image_digest: img.image_digest,
            loaded_image_ref: img.loaded_image_ref,
            pg_database: None,
            pg_role_prefix: None,
            pg_container,
        };
        (
            ws,
            baseline_commit,
            os_random_hex(2).unwrap(),
            op_sha256_stub(),
        )
    }

    pub(super) fn deploy_env(&mut self, baseline_commit: &str, verify_visudo: bool) -> DeployEnv {
        let uid = geteuid().as_raw();
        let mut env = DeployEnv::production();
        env.stop_at = self.root.clone();
        env.expected_uids = vec![uid];
        env.operator_exe_uids = vec![uid];
        env.operator_source_root = self.op_dir.clone();
        env.operator_baseline_commit = Some(baseline_commit.to_owned());
        env.operator_exe_override = Some(self.op_exe.clone());
        env.report_root = self.report_root.clone();
        env.config_root = self.config_root.clone();
        env.install_bin_dir = self.install_bin_dir.clone();
        env.active_manifest_path = self.active_manifest.clone();
        env.lock_path = self.lock_path.clone();
        env.core_uid_path = self.root.join("srv/duskweave/.core-account-uid");
        env.sudoers_path = self.root.join("sudoers");
        env.expected_sudoers =
            "nobody ALL=(root) NOPASSWD: /usr/local/libexec/duskweave/dw-boundary-launcher \"\"\n"
                .to_owned();
        env.verify_visudo = verify_visudo;
        env.live_dns_owner_path = self.root.join("etc/duskweave/m1/.live-dns-owner");
        env.control_root = self.root.join("run/duskweave/m1");
        env.launcher_root = self.root.join("run/duskweave/launcher");
        env.netns_dir = self.root.join("run/netns");
        env.proc_root = self.root.join("proc");
        env.passwd_path = self.root.join("passwd");
        env.group_path = self.root.join("group");
        env.core_account_name = "nobody".to_owned();
        if geteuid().as_raw() == 0 {
            let (pg_ctr, log_none) = detect_pg_container_or_fail();
            env.pg_container = pg_ctr;
            env.require_log_driver_none = log_none;
        }
        env.expected_pg_image = None;
        env.retained_dbs = Vec::new();
        env.allow_synthetic_bundle = true;
        env.require_root_euid = geteuid().as_raw() == 0;
        let rand = os_random_hex(3).unwrap();
        let db = format!("dw_native_pdc_{rand}");
        let pfx = format!("dw_pdc_{rand}");
        self.pg_database = Some(db.clone());
        self.pg_role_prefix = Some(pfx.clone());
        env.database = db;
        env.role_prefix = pfx;
        env
    }

    pub(super) fn prepare_arg_strings(&self, now_ms: i64) -> Vec<String> {
        vec![
            "--package-dir".into(),
            self.pkg_dir.to_string_lossy().into_owned(),
            "--expected-descriptor-sha256".into(),
            self.descriptor_sha256.clone(),
            "--expected-commit".into(),
            self.build_commit.clone(),
            "--expected-tree".into(),
            self.build_tree.clone(),
            "--expected-driver-commit".into(),
            self.op_commit.clone(),
            "--expected-driver-tree".into(),
            self.op_tree.clone(),
            "--expected-image-digest".into(),
            self.image_digest.clone(),
            "--operator-commit".into(),
            self.op_commit.clone(),
            "--operator-tree".into(),
            self.op_tree.clone(),
            "--operator-sha256".into(),
            self.op_sha256.clone(),
            "--resolver-ipv4".into(),
            "1.1.1.1".into(),
            "--valid-from-ms".into(),
            (now_ms - 10_000).to_string(),
            "--valid-until-ms".into(),
            (now_ms + 300_000).to_string(),
        ]
    }
}

fn op_sha256_stub() -> String {
    String::new()
}
