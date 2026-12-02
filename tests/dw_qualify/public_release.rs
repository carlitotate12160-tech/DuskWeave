//! Owner-local deterministic regressions for public HTTPS release packaging and verification.

#[path = "public_release_fixture.rs"]
mod fixture;
#[path = "public_release_source.rs"]
mod source_tests;

use super::custody::{FaultStage, ReadSeamStage};
use super::descriptor::{
    ExpectedVerifyPins, IdentityPins, MAX_DESCRIPTOR_BYTES, PUBLIC_ROOT_SHA256, PUBLIC_ROOT_SIZE,
    RELEASE_BASELINE_COMMIT, RELEASE_BASELINE_TREE, parse_and_validate, validate_identity_pins,
};
use super::package::{package_release, verify_release};
use super::{
    PackageOptions, allowed_uids, check_non_overlapping, is_forbidden_env_key, parse_flags,
    validate_abs_path,
};
use fixture::{
    RepoFixture, TempWorkspace, base_opts, check_real_pem_constants, exclusive_create_numbered,
    make_req, pkg_err, setup_repo_and_artifacts, synthetic_elf_aarch64, ver_err,
};
use std::cell::RefCell;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::sync::atomic::AtomicUsize;
use std::time::{Duration, SystemTime};

type FaultSlot = Option<(FaultStage, &'static str)>;
type ReadSeamHook = Option<Box<dyn FnMut(ReadSeamStage, &str)>>;
type HeadHook = Option<Box<dyn FnMut(&Path)>>;

thread_local! {
    static FAULT_SLOT: RefCell<FaultSlot> = const { RefCell::new(None) };
    static READ_SEAM: RefCell<ReadSeamHook> = RefCell::new(None);
    static HEAD_HOOK: RefCell<HeadHook> = RefCell::new(None);
}

pub(super) fn fault_hit(stage: FaultStage, leaf: &str) -> bool {
    FAULT_SLOT.with(|c| *c.borrow() == Some((stage, leaf)))
}

pub(super) fn read_seam_hit(stage: ReadSeamStage, leaf: &str) {
    READ_SEAM.with(|c| {
        if let Some(cb) = c.borrow_mut().as_mut() {
            cb(stage, leaf);
        }
    });
}

pub(super) fn after_head_pinned_hit(source_root: &Path) {
    HEAD_HOOK.with(|c| {
        if let Some(cb) = c.borrow_mut().as_mut() {
            cb(source_root);
        }
    });
}

fn with_fault<R>(stage: FaultStage, leaf: &'static str, f: impl FnOnce() -> R) -> R {
    struct Reset(FaultSlot);
    impl Drop for Reset {
        fn drop(&mut self) {
            FAULT_SLOT.with(|c| *c.borrow_mut() = self.0);
        }
    }
    let _guard = Reset(FAULT_SLOT.with(|c| c.borrow_mut().replace((stage, leaf))));
    f()
}

fn with_read_seam<R>(cb: impl FnMut(ReadSeamStage, &str) + 'static, f: impl FnOnce() -> R) -> R {
    struct Reset(ReadSeamHook);
    impl Drop for Reset {
        fn drop(&mut self) {
            READ_SEAM.with(|c| *c.borrow_mut() = self.0.take());
        }
    }
    let _guard = Reset(READ_SEAM.with(|c| c.borrow_mut().replace(Box::new(cb))));
    f()
}

pub(super) fn with_head_hook<R>(cb: impl FnMut(&Path) + 'static, f: impl FnOnce() -> R) -> R {
    struct Reset(HeadHook);
    impl Drop for Reset {
        fn drop(&mut self) {
            HEAD_HOOK.with(|c| *c.borrow_mut() = self.0.take());
        }
    }
    let _guard = Reset(HEAD_HOOK.with(|c| c.borrow_mut().replace(Box::new(cb))));
    f()
}

fn overwrite_same_len_bump_mtime(path: &Path, byte: u8) {
    let mut data = fs::read(path).unwrap();
    data[0] = byte;
    fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
    let mut file = fs::OpenOptions::new().write(true).open(path).unwrap();
    file.write_all(&data).unwrap();
    file.set_modified(SystemTime::now() + Duration::from_secs(5))
        .unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o555)).unwrap();
}

#[test]
fn real_pinned_pem_matches_constants() {
    assert!(check_real_pem_constants());
}

#[test]
fn exclusive_fixture_creation_preserves_stale_collisions() {
    let parent = TempWorkspace::new("excl-parent");
    let stale = parent.0.join("stale-0");
    fs::create_dir(&stale).unwrap();
    fs::write(stale.join("keep.txt"), b"stale").unwrap();
    let seq = AtomicUsize::new(0);
    let created = exclusive_create_numbered(&parent.0, "stale", &seq);
    assert_eq!(created, parent.0.join("stale-1"));
    assert_eq!(fs::read(stale.join("keep.txt")).unwrap(), b"stale");
}

#[test]
fn package_then_verify_round_trip_and_tamper_refusal() {
    let ws = TempWorkspace::new("roundtrip");
    let f = setup_repo_and_artifacts(&ws.0);
    let pkg = ws.0.join("bundle");
    let img = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let prep = package_release(&make_req(&f, &pkg), &base_opts(&f, &ws.0)).expect("pkg");
    assert_eq!(prep.status, "BUNDLE_PREPARED");
    assert!(
        !prep.image_host_qualification_established && prep.descriptor_bytes <= MAX_DESCRIPTOR_BYTES
    );

    let pins = ExpectedVerifyPins {
        expected_descriptor_sha256: &prep.descriptor_sha256,
        expected_commit: &f.head_commit,
        expected_tree: &f.head_tree,
        expected_driver_commit: &f.head_commit,
        expected_driver_tree: &f.head_tree,
        expected_image_digest: img,
    };
    let verified = verify_release(&pkg, &pins, None, Some(&ws.0), false).expect("verify");
    assert_eq!(verified.status, "BUNDLE_VERIFIED");
    assert_eq!(verified.descriptor_sha256, prep.descriptor_sha256);

    let target_bin = pkg.join("duskweave");
    fs::set_permissions(&target_bin, fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(&target_bin, synthetic_elf_aarch64(b"tampered")).unwrap();
    fs::set_permissions(&target_bin, fs::Permissions::from_mode(0o555)).unwrap();
    let r = verify_release(&pkg, &pins, None, Some(&ws.0), false)
        .unwrap_err()
        .reason;
    assert!(r.starts_with("member_size_mismatch:") || r.starts_with("member_digest_mismatch:"));
}

fn sample_descriptor_value() -> serde_json::Value {
    let h = "b".repeat(64);
    let c1 = "1111111111111111111111111111111111111111";
    let c2 = "2222222222222222222222222222222222222222";
    let mut members: Vec<_> = [
        "duskweave",
        "dw-boundary-launcher",
        "dw-dns-capture",
        "dw-dns-exporter",
        "third_party/genai/LICENSE-APACHE",
        "third_party/genai/LICENSE-MIT",
        "third_party/genai/source-manifest.json",
    ]
    .into_iter()
    .map(|p| serde_json::json!({"path": p, "size": 10, "sha256": h}))
    .collect();
    members.insert(
        4,
        serde_json::json!({"path": "cacert-2026-11-05.pem", "size": PUBLIC_ROOT_SIZE, "sha256": PUBLIC_ROOT_SHA256}),
    );
    serde_json::json!({
        "schema_version": 4, "schema_revision": "0041", "purpose": "LIVE",
        "run_profile": "autonomous-https-genai-live-v1", "platform": "linux/arm64",
        "release_baseline_commit": RELEASE_BASELINE_COMMIT, "release_baseline_tree": RELEASE_BASELINE_TREE,
        "build_source_commit": c1, "build_source_tree": c2, "driver_commit": c1, "driver_tree": c2,
        "image_ref": "dw-public:r1", "image_digest": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "public_root_version": "curl-cacert-2026-11-05", "public_root_sha256": PUBLIC_ROOT_SHA256,
        "public_root_size": PUBLIC_ROOT_SIZE, "public_root_cert_count": 118,
        "synthetic_fixture": false, "members": members
    })
}

#[test]
fn descriptor_rejects_duplicate_keys_unknown_fields_bad_pins_and_synthetic_default() {
    let text = sample_descriptor_value().to_string();
    assert!(parse_and_validate(text.as_bytes(), false).is_ok());
    for (from, to) in [
        (
            "\"purpose\":\"LIVE\"",
            "\"purpose\":\"LIVE\",\"purpose\":\"LIVE\"",
        ),
        ("\"purpose\":\"LIVE\"", "\"purpose\":\"LIVE\",\"extra\":1"),
        (
            "\"platform\":\"linux/arm64\"",
            "\"platform\":\"linux/amd64\"",
        ),
        ("\"schema_version\":4", "\"schema_version\":3"),
        (
            "\"driver_commit\":\"1111111111111111111111111111111111111111\"",
            "\"driver_commit\":\"2222222222222222222222222222222222222222\"",
        ),
    ] {
        assert!(parse_and_validate(text.replacen(from, to, 1).as_bytes(), false).is_err());
    }
    let syn = text.replacen(
        "\"synthetic_fixture\":false",
        "\"synthetic_fixture\":true",
        1,
    );
    assert!(parse_and_validate(syn.as_bytes(), false).is_err());
    assert!(parse_and_validate(syn.as_bytes(), true).is_ok());

    let bad_hex = IdentityPins {
        build_source_commit: "xyz",
        build_source_tree: "2222222222222222222222222222222222222222",
        driver_commit: "1111111111111111111111111111111111111111",
        driver_tree: "2222222222222222222222222222222222222222",
    };
    assert!(validate_identity_pins(&bad_hex).is_err());
    let base_reuse = IdentityPins {
        build_source_commit: RELEASE_BASELINE_COMMIT,
        ..bad_hex
    };
    assert!(validate_identity_pins(&base_reuse).is_err());
}

#[test]
fn descriptor_rejects_positional_arrays_at_top_level_and_member_records() {
    let base = sample_descriptor_value();
    let h = "b".repeat(64);
    let c1 = "1111111111111111111111111111111111111111";
    let c2 = "2222222222222222222222222222222222222222";
    let mut member_arr = base.clone();
    member_arr["members"][0] = serde_json::json!(["duskweave", 10, h]);
    assert!(parse_and_validate(member_arr.to_string().as_bytes(), false).is_err());

    let top_array = serde_json::json!([
        4,
        "0041",
        "LIVE",
        "autonomous-https-genai-live-v1",
        "linux/arm64",
        RELEASE_BASELINE_COMMIT,
        RELEASE_BASELINE_TREE,
        c1,
        c2,
        c1,
        c2,
        "dw-public:r1",
        "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "curl-cacert-2026-11-05",
        PUBLIC_ROOT_SHA256,
        PUBLIC_ROOT_SIZE,
        118,
        false,
        base["members"]
    ]);
    assert!(parse_and_validate(top_array.to_string().as_bytes(), false).is_err());
}

#[test]
fn package_returns_incomplete_when_genai_dir_lost_after_preflight() {
    let ws = TempWorkspace::new("genai-loss");
    let f = setup_repo_and_artifacts(&ws.0);
    let pkg = ws.0.join("b-genai-loss");
    let genai_src = f.src.join("third_party/genai");
    let err = with_read_seam(
        move |stage, _| {
            if stage == ReadSeamStage::OutputDirsCreated {
                let _ = fs::remove_dir_all(&genai_src);
            }
        },
        || package_release(&make_req(&f, &pkg), &base_opts(&f, &ws.0)).unwrap_err(),
    );
    assert_eq!(err.status.as_str(), "INCOMPLETE");
    assert_eq!(err.reason, "protected_dir_open_failed");
    assert!(pkg.exists() && !pkg.join("release-descriptor.json").exists());
}

#[test]
fn custody_read_seams_reject_mode_and_same_length_mutations_by_phase() {
    let ws = TempWorkspace::new("read-seams");
    let f = setup_repo_and_artifacts(&ws.0);
    let opts = base_opts(&f, &ws.0);

    // 1. Preflight mode change on cacert -> REFUSED, no output dir created.
    let pem = f.src.join("boundary/trust/cacert-2026-11-05.pem");
    let pem_c = pem.clone();
    let p_pre = ws.0.join("b-pre-mode");
    let err = with_read_seam(
        move |stage, leaf| {
            if stage == ReadSeamStage::FirstChunkRead && leaf == "cacert-2026-11-05.pem" {
                let _ = fs::set_permissions(&pem_c, fs::Permissions::from_mode(0o666));
            }
        },
        || package_release(&make_req(&f, &p_pre), &opts).unwrap_err(),
    );
    assert_eq!(err.status.as_str(), "REFUSED");
    assert!(!p_pre.exists());
    fs::set_permissions(&pem, fs::Permissions::from_mode(0o644)).unwrap();

    // 2. Write-phase ELF header same-length mutation after ELF check -> INCOMPLETE.
    let bin = f.art.join("duskweave");
    let bin_c = bin.clone();
    let p_hdr = ws.0.join("b-elf-mut");
    let mut created_once = false;
    let err = with_read_seam(
        move |stage, leaf| {
            if stage == ReadSeamStage::OutputDirsCreated {
                created_once = true;
            } else if created_once && stage == ReadSeamStage::ElfChecked && leaf == "duskweave" {
                overwrite_same_len_bump_mtime(&bin_c, b'X');
            }
        },
        || package_release(&make_req(&f, &p_hdr), &opts).unwrap_err(),
    );
    assert_eq!(err.status.as_str(), "INCOMPLETE");
    assert!(!p_hdr.join("release-descriptor.json").exists());

    // 3. Verify-phase same-length byte change after first chunk -> REFUSED.
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(&bin, synthetic_elf_aarch64(b"duskweave")).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o555)).unwrap();
    let p_ok = ws.0.join("b-ok-verify");
    let prep = package_release(&make_req(&f, &p_ok), &opts).unwrap();
    let pins = ExpectedVerifyPins {
        expected_descriptor_sha256: &prep.descriptor_sha256,
        expected_commit: &f.head_commit,
        expected_tree: &f.head_tree,
        expected_driver_commit: &f.head_commit,
        expected_driver_tree: &f.head_tree,
        expected_image_digest: "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    };
    let pkg_pem = p_ok.join("cacert-2026-11-05.pem");
    let err = with_read_seam(
        move |stage, leaf| {
            if stage == ReadSeamStage::FirstChunkRead && leaf == "cacert-2026-11-05.pem" {
                overwrite_same_len_bump_mtime(&pkg_pem, b'Z');
                let _ = fs::set_permissions(&pkg_pem, fs::Permissions::from_mode(0o444));
            }
        },
        || verify_release(&p_ok, &pins, None, Some(&ws.0), false).unwrap_err(),
    );
    assert_eq!(err.status.as_str(), "REFUSED");
}

#[test]
fn custody_faults_and_symlink_or_cargo_rejections() {
    let ws = TempWorkspace::new("faults");
    let f = setup_repo_and_artifacts(&ws.0);
    let opts = base_opts(&f, &ws.0);

    let err = with_fault(FaultStage::Fsync, "release-descriptor.json", || {
        package_release(&make_req(&f, &ws.0.join("bundle-fsync-fail")), &opts)
    })
    .unwrap_err();
    assert_eq!(err.status.as_str(), "INCOMPLETE");
    assert_eq!(err.reason, "custody_fsync_failed");

    let cargo_dir = f.src.join(".cargo");
    fs::create_dir_all(&cargo_dir).unwrap();
    fs::write(cargo_dir.join("config.toml"), "[net]\noffline=false\n").unwrap();
    assert_eq!(
        pkg_err(&f, &ws.0, "bundle-cargo", &opts),
        "candidate_cargo_config_present"
    );
    fs::remove_dir_all(&cargo_dir).unwrap();

    let bin_path = f.art.join("duskweave");
    let real_bin = ws.0.join("real-bin");
    fs::rename(&bin_path, &real_bin).unwrap();
    symlink(&real_bin, &bin_path).unwrap();
    assert!(pkg_err(&f, &ws.0, "bundle-sym", &opts).starts_with("protected_open_failed:"));
}

fn verify_bad_elf_and_links(f: &RepoFixture, ws: &Path, opts: &PackageOptions<'_>) {
    let mut bad_elf = synthetic_elf_aarch64(b"x");
    bad_elf[18] = 62;
    let dpath = f.art.join("duskweave");
    fs::set_permissions(&dpath, fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(&dpath, &bad_elf).unwrap();
    fs::set_permissions(&dpath, fs::Permissions::from_mode(0o555)).unwrap();
    assert!(pkg_err(f, ws, "b-arch", opts).starts_with("elf_arch_not_aarch64:"));

    let link_target = ws.join("hl-src");
    fs::write(&link_target, synthetic_elf_aarch64(b"hl")).unwrap();
    fs::remove_file(&dpath).unwrap();
    fs::hard_link(&link_target, &dpath).unwrap();
    assert!(pkg_err(f, ws, "b-hl", opts).starts_with("unsafe_regular_file:"));

    fs::remove_file(&dpath).unwrap();
    fs::write(&dpath, synthetic_elf_aarch64(b"ok")).unwrap();
    fs::set_permissions(&dpath, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(pkg_err(f, ws, "b-mode", opts).starts_with("unprotected_file_owner_or_mode:"));
}

#[test]
fn custody_short_write_dir_fsync_wrong_uid_mode_hardlink_elf_and_inventory_refusals() {
    let ws = TempWorkspace::new("custody2");
    let f = setup_repo_and_artifacts(&ws.0);
    let opts = base_opts(&f, &ws.0);

    let p_short = ws.0.join("b-short");
    let e = with_fault(FaultStage::ShortWrite, "duskweave", || {
        package_release(&make_req(&f, &p_short), &opts)
    })
    .unwrap_err();
    assert_eq!(e.status.as_str(), "INCOMPLETE");
    assert!(!p_short.join("release-descriptor.json").exists());

    let p_dirsync = ws.0.join("b-dirsync");
    let e = with_fault(FaultStage::DirFsync, "release-descriptor.json", || {
        package_release(&make_req(&f, &p_dirsync), &opts)
    })
    .unwrap_err();
    assert_eq!(e.status.as_str(), "INCOMPLETE");

    let p_ok = ws.0.join("b-ok");
    let prep = package_release(&make_req(&f, &p_ok), &opts).unwrap();
    assert_eq!(pkg_err(&f, &ws.0, "b-ok", &opts), "package_dir_collision");

    let pins = ExpectedVerifyPins {
        expected_descriptor_sha256: &prep.descriptor_sha256,
        expected_commit: &f.head_commit,
        expected_tree: &f.head_tree,
        expected_driver_commit: &f.head_commit,
        expected_driver_tree: &f.head_tree,
        expected_image_digest: "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    };
    let bad_uid = PackageOptions {
        expected_uids: Some(&[u32::MAX]),
        ..opts
    };
    assert_eq!(
        pkg_err(&f, &ws.0, "b-uid", &bad_uid),
        "unprotected_directory"
    );
    assert!(ver_err(&p_ok, &pins, Some(&[u32::MAX]), &ws.0).starts_with("unprotected_"));
    let bad_pin = ExpectedVerifyPins {
        expected_driver_commit: &f.base_commit,
        ..pins
    };
    assert_eq!(
        ver_err(&p_ok, &bad_pin, None, &ws.0),
        "descriptor_pin_mismatch:driver_commit"
    );

    fs::write(p_ok.join(".hidden"), b"x").unwrap();
    assert!(ver_err(&p_ok, &pins, None, &ws.0).starts_with("hidden_package_entry:"));
    fs::remove_file(p_ok.join(".hidden")).unwrap();

    fs::write(p_ok.join("extra"), b"x").unwrap();
    fs::set_permissions(p_ok.join("extra"), fs::Permissions::from_mode(0o444)).unwrap();
    assert_eq!(
        ver_err(&p_ok, &pins, None, &ws.0),
        "package_inventory_mismatch"
    );
    fs::remove_file(p_ok.join("extra")).unwrap();

    verify_bad_elf_and_links(&f, &ws.0, &opts);
}

#[test]
fn cli_helpers_and_uid_checks() {
    assert!(!allowed_uids().is_empty());
    assert!(is_forbidden_env_key("DEEPSEEK_API_KEY") && is_forbidden_env_key("DW_FOO"));
    assert!(is_forbidden_env_key("KEY_FILE") && !is_forbidden_env_key("LLVM_PROFILE_FILE"));
    assert!(
        parse_flags(&["--a", "1"], &["--a"]).is_ok() && parse_flags(&["--a"], &["--a"]).is_err()
    );
    assert!(validate_abs_path("rel/path", "--x").is_err());
    assert!(validate_abs_path("/abs/../norm", "--x").is_err());
    let (s, a, p) = (
        Path::new("/a/src"),
        Path::new("/a/src/art"),
        Path::new("/a/pkg"),
    );
    assert!(check_non_overlapping(s, a, p).is_err());
}
