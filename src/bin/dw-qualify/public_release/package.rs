//! Exclusive public release packaging, streaming verification, and ELF/root checks.

use super::custody::{
    CustodyCtx, FileSnapshot, ProtectedFile, ReadSeamStage, WriteTarget, confirm_unchanged,
    create_exclusive_dir_in, fsync_dirs, list_dir_entries, open_dir_nofollow,
    open_protected_file_in, open_sub_dir_in, read_protected_file_bytes, read_seam_hit,
    require_snapshot_match, stream_hash_file, validate_dir_stat, validate_file_stat,
    write_exclusive_bytes_in, write_exclusive_stream_in,
};
use super::descriptor::{
    BINARY_MEMBERS, DESCRIPTOR_FILENAME, ErrorStatus, ExpectedVerifyPins, FIXED_MEMBERS,
    MAX_DESCRIPTOR_BYTES, MAX_MEMBER_BYTES, MemberEntry, PUBLIC_ROOT_MEMBER, PUBLIC_ROOT_SHA256,
    PUBLIC_ROOT_SIZE, PUBLIC_ROOT_SOURCE_REL, PublicReleaseDescriptor, ReleaseError, Res,
    parse_and_validate, sha256_hex, validate_expected_verify_pins, validate_image_digest,
    validate_image_ref, verify_external_pins,
};
use super::source::verify_public_release_source;
use super::{
    PackageOptions, PackageRequest, ReleaseSummary, allowed_uids, build_descriptor, build_summary,
    resolve_stop_at, verify_elf64_aarch64,
};
use rustix::fd::OwnedFd;
use rustix::fs::{AtFlags, Stat, statat};
use rustix::io::Errno;
use std::collections::BTreeSet;
use std::path::Path;

const MODE_BIN: u32 = 0o555;
const MODE_READONLY: u32 = 0o444;
const ALLOWED_BIN_MODES: [u32; 2] = [0o555, 0o500];
const ALLOWED_RO_MODES: [u32; 2] = [0o444, 0o400];
const WRITE_BIN_MODES: [u32; 1] = [MODE_BIN];
const WRITE_RO_MODES: [u32; 1] = [MODE_READONLY];

fn tag_ref(p: &str, m: &str) -> ReleaseError {
    ReleaseError::refused(format!("{p}:{m}"))
}

fn verify_public_root_member(rel: &str, size: u64, digest: &str, status: ErrorStatus) -> Res<()> {
    if rel == PUBLIC_ROOT_MEMBER && (size != PUBLIC_ROOT_SIZE || digest != PUBLIC_ROOT_SHA256) {
        return Err(ReleaseError::at(status, "public_root_pem_mismatch"));
    }
    Ok(())
}

fn stage_input_open(
    src_fd: &OwnedFd,
    art_fd: &OwnedFd,
    rel: &str,
    ctx: CustodyCtx<'_>,
) -> Res<(ProtectedFile, u32, bool)> {
    let is_bin = BINARY_MEMBERS.contains(&rel);
    let (base, source_rel, mode) = if is_bin {
        (art_fd, rel, MODE_BIN)
    } else if rel == PUBLIC_ROOT_MEMBER {
        (src_fd, PUBLIC_ROOT_SOURCE_REL, MODE_READONLY)
    } else {
        (src_fd, rel, MODE_READONLY)
    };
    let mut pf = open_protected_file_in(base, source_rel, ctx, None, MAX_MEMBER_BYTES)?;
    if pf.len == 0 {
        return Err(ReleaseError::at(
            ctx.status,
            format!("empty_input_member:{rel}"),
        ));
    }
    if is_bin {
        verify_elf64_aarch64(&mut pf.file, rel, ctx.status)?;
        read_seam_hit(ReadSeamStage::ElfChecked, rel);
    }
    Ok((pf, mode, is_bin))
}

fn preflight_one_input(
    src_fd: &OwnedFd,
    art_fd: &OwnedFd,
    rel: &str,
    ctx: CustodyCtx<'_>,
) -> Res<FileSnapshot> {
    let (mut pf, _, is_bin) = stage_input_open(src_fd, art_fd, rel, ctx)?;
    if rel == PUBLIC_ROOT_MEMBER {
        let digest = stream_hash_file(&mut pf, rel, ctx, false)?;
        verify_public_root_member(rel, pf.len, &digest, ErrorStatus::Refused)?;
    } else if is_bin {
        confirm_unchanged(&pf, rel, ctx)?;
    }
    Ok(pf.snap)
}

fn preflight_package_inputs(
    src_fd: &OwnedFd,
    art_fd: &OwnedFd,
    uids: &[u32],
) -> Res<Vec<FileSnapshot>> {
    let ctx = CustodyCtx::new(uids, ErrorStatus::Refused);
    let mut snaps = Vec::with_capacity(FIXED_MEMBERS.len());
    for rel in FIXED_MEMBERS {
        snaps.push(preflight_one_input(src_fd, art_fd, rel, ctx)?);
    }
    Ok(snaps)
}

struct BundleInputs<'a> {
    src: &'a OwnedFd,
    art: &'a OwnedFd,
    snaps: &'a [FileSnapshot],
    uids: &'a [u32],
}

fn write_one_member(
    pkg_fd: &OwnedFd,
    genai_fd: &OwnedFd,
    inputs: &BundleInputs<'_>,
    rel: &str,
    expected_snap: FileSnapshot,
) -> Res<MemberEntry> {
    let ctx = CustodyCtx::new(inputs.uids, ErrorStatus::Incomplete);
    let (mut pf, mode, is_bin) = stage_input_open(inputs.src, inputs.art, rel, ctx)?;
    require_snapshot_match(&pf, expected_snap, rel, ctx)?;
    let (dir, leaf) = rel
        .rsplit_once('/')
        .map_or((pkg_fd, rel), |(_, n)| (genai_fd, n));
    let rb_modes = if is_bin {
        &WRITE_BIN_MODES
    } else {
        &WRITE_RO_MODES
    };
    let tgt = WriteTarget {
        dir,
        leaf,
        mode,
        uids: inputs.uids,
    };
    let digest = write_exclusive_stream_in(tgt, &mut pf, rb_modes, is_bin)?;
    verify_public_root_member(rel, pf.len, &digest, ErrorStatus::Incomplete)?;
    Ok(MemberEntry {
        path: rel.to_owned(),
        size: pf.len,
        sha256: digest,
    })
}

fn open_exclusive_package_parent<'a>(
    package_dir: &'a Path,
    uids: &[u32],
    stop_at: Option<&Path>,
) -> Res<(OwnedFd, &'a str)> {
    let pkg_parent = package_dir
        .parent()
        .ok_or_else(|| ReleaseError::refused("package_dir_missing_parent"))?;
    let pkg_leaf = package_dir
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| ReleaseError::refused("package_dir_name_invalid"))?;
    let parent_fd = open_dir_nofollow(pkg_parent, uids, resolve_stop_at(stop_at))?;
    match statat(&parent_fd, pkg_leaf, AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => Ok((parent_fd, pkg_leaf)),
        _ => Err(ReleaseError::refused("package_dir_collision")),
    }
}

fn open_validated_inputs(
    req: &PackageRequest<'_>,
    opts: &PackageOptions<'_>,
    uids: &[u32],
) -> Res<(OwnedFd, OwnedFd, Vec<FileSnapshot>)> {
    let stop = resolve_stop_at(opts.stop_at);
    let src_fd =
        verify_public_release_source(req.source_root, &req.pins, uids, stop, opts.baseline)?;
    let art_fd = open_dir_nofollow(req.artifact_dir, uids, stop)?;
    let snaps = preflight_package_inputs(&src_fd, &art_fd, uids)?;
    Ok((src_fd, art_fd, snaps))
}

fn write_descriptor(
    pkg_fd: &OwnedFd,
    descriptor: &PublicReleaseDescriptor,
    uids: &[u32],
) -> Res<(String, usize)> {
    let mut raw = serde_json::to_vec_pretty(descriptor)
        .map_err(|_| ReleaseError::incomplete("descriptor_serialize_failed"))?;
    raw.push(b'\n');
    if raw.len() > MAX_DESCRIPTOR_BYTES {
        return Err(ReleaseError::incomplete("descriptor_exceeds_size_limit"));
    }
    let tgt = WriteTarget {
        dir: pkg_fd,
        leaf: DESCRIPTOR_FILENAME,
        mode: MODE_READONLY,
        uids,
    };
    let sha = write_exclusive_bytes_in(tgt, &raw, &WRITE_RO_MODES)?;
    Ok((sha, raw.len()))
}

fn create_bundle_dirs(
    parent: &OwnedFd,
    leaf: &str,
    uids: &[u32],
) -> Res<(OwnedFd, OwnedFd, OwnedFd)> {
    let pkg = create_exclusive_dir_in(
        parent,
        leaf,
        0o755,
        CustodyCtx::new(uids, ErrorStatus::Refused),
    )?;
    let inc = CustodyCtx::new(uids, ErrorStatus::Incomplete);
    let tp = create_exclusive_dir_in(&pkg, "third_party", 0o755, inc)?;
    let genai = create_exclusive_dir_in(&tp, "genai", 0o755, inc)?;
    Ok((pkg, tp, genai))
}

fn write_bundle_tree(
    parent: &OwnedFd,
    leaf: &str,
    inputs: BundleInputs<'_>,
    req: &PackageRequest<'_>,
    syn: bool,
) -> Res<ReleaseSummary> {
    let (pkg, tp, genai) = create_bundle_dirs(parent, leaf, inputs.uids)?;
    read_seam_hit(ReadSeamStage::OutputDirsCreated, leaf);
    let mut members = Vec::with_capacity(FIXED_MEMBERS.len());
    for (rel, &snap) in FIXED_MEMBERS.iter().zip(inputs.snaps.iter()) {
        members.push(write_one_member(&pkg, &genai, &inputs, rel, snap)?);
    }
    let desc = build_descriptor(req, syn, members);
    let (sha, len) = write_descriptor(&pkg, &desc, inputs.uids)?;
    fsync_dirs(&[&genai, &tp, &pkg])?;
    Ok(build_summary(
        "BUNDLE_PREPARED",
        req.package_dir,
        sha,
        len,
        &desc,
    ))
}

pub(super) fn package_release(
    req: &PackageRequest<'_>,
    opts: &PackageOptions<'_>,
) -> Res<ReleaseSummary> {
    validate_image_ref(req.image_ref)?;
    validate_image_digest(req.image_digest)?;
    let def_uids = allowed_uids();
    let uids = opts.expected_uids.unwrap_or(&def_uids);
    let (parent, leaf) = open_exclusive_package_parent(req.package_dir, uids, opts.stop_at)?;
    let (src, art, snaps) = open_validated_inputs(req, opts, uids)?;
    write_bundle_tree(
        &parent,
        leaf,
        BundleInputs {
            src: &src,
            art: &art,
            snaps: &snaps,
            uids,
        },
        req,
        opts.synthetic_fixture,
    )
}

fn open_single_genai_dir(tp_fd: &OwnedFd, ctx: CustodyCtx<'_>) -> Res<OwnedFd> {
    let entries = list_dir_entries(tp_fd)?;
    let [(name, st)] = entries.as_slice() else {
        return Err(ReleaseError::refused("package_inventory_mismatch"));
    };
    if name != "genai" {
        return Err(ReleaseError::refused("package_inventory_mismatch"));
    }
    validate_dir_stat(st, ctx)?;
    open_sub_dir_in(tp_fd, b"genai", ctx)
}

fn collect_third_party_entries(
    pkg_fd: &OwnedFd,
    ctx: CustodyCtx<'_>,
    files: &mut BTreeSet<String>,
) -> Res<()> {
    let tp_fd = open_sub_dir_in(pkg_fd, b"third_party", ctx)?;
    let genai_fd = open_single_genai_dir(&tp_fd, ctx)?;
    for (g_name, g_st) in list_dir_entries(&genai_fd)? {
        validate_file_stat(&g_st, &g_name, ctx, None, MAX_MEMBER_BYTES)?;
        files.insert(format!("third_party/genai/{g_name}"));
    }
    Ok(())
}

fn record_root_entry(
    name: String,
    st: &Stat,
    ctx: CustodyCtx<'_>,
    files: &mut BTreeSet<String>,
) -> Res<bool> {
    if name == "third_party" {
        validate_dir_stat(st, ctx)?;
        return Ok(true);
    }
    validate_file_stat(st, &name, ctx, None, MAX_MEMBER_BYTES)?;
    files.insert(name);
    Ok(false)
}

fn verify_expected_inventory(files: &BTreeSet<String>) -> Res<()> {
    let mut expected: BTreeSet<String> = FIXED_MEMBERS.iter().map(|s| (*s).to_owned()).collect();
    expected.insert(DESCRIPTOR_FILENAME.to_owned());
    if files != &expected {
        return Err(ReleaseError::refused("package_inventory_mismatch"));
    }
    Ok(())
}

fn verify_package_inventory(pkg_fd: &OwnedFd, expected_uids: &[u32]) -> Res<()> {
    let ctx = CustodyCtx::new(expected_uids, ErrorStatus::Refused);
    let mut files = BTreeSet::new();
    let mut saw_third_party = false;
    for (name, st) in list_dir_entries(pkg_fd)? {
        saw_third_party |= record_root_entry(name, &st, ctx, &mut files)?;
    }
    if !saw_third_party {
        return Err(ReleaseError::refused("package_inventory_mismatch"));
    }
    collect_third_party_entries(pkg_fd, ctx, &mut files)?;
    verify_expected_inventory(&files)
}

fn verify_member_content(
    mut pf: ProtectedFile,
    m: &MemberEntry,
    is_bin: bool,
    ctx: CustodyCtx<'_>,
) -> Res<()> {
    if is_bin {
        verify_elf64_aarch64(&mut pf.file, &m.path, ErrorStatus::Refused)?;
        read_seam_hit(ReadSeamStage::ElfChecked, &m.path);
    }
    let sha = stream_hash_file(&mut pf, &m.path, ctx, is_bin)?;
    if sha != m.sha256 {
        return Err(tag_ref("member_digest_mismatch", &m.path));
    }
    verify_public_root_member(&m.path, m.size, &sha, ErrorStatus::Refused)
}

fn verify_one_member(pkg_fd: &OwnedFd, m: &MemberEntry, uids: &[u32]) -> Res<()> {
    let is_bin = BINARY_MEMBERS.contains(&m.path.as_str());
    let modes: &'static [u32] = if is_bin {
        &ALLOWED_BIN_MODES
    } else {
        &ALLOWED_RO_MODES
    };
    let ctx = CustodyCtx::new(uids, ErrorStatus::Refused);
    let pf = open_protected_file_in(pkg_fd, &m.path, ctx, Some(modes), MAX_MEMBER_BYTES)?;
    if pf.len != m.size {
        return Err(tag_ref("member_size_mismatch", &m.path));
    }
    verify_member_content(pf, m, is_bin, ctx)
}

fn read_and_check_descriptor(
    pkg_fd: &OwnedFd,
    pins: &ExpectedVerifyPins<'_>,
    uids: &[u32],
    allow_syn: bool,
) -> Res<(PublicReleaseDescriptor, String, usize)> {
    let ctx = CustodyCtx::new(uids, ErrorStatus::Refused);
    let raw = read_protected_file_bytes(
        pkg_fd,
        DESCRIPTOR_FILENAME,
        ctx,
        Some(&ALLOWED_RO_MODES),
        MAX_DESCRIPTOR_BYTES,
    )?;
    let sha = sha256_hex(&raw);
    if sha != pins.expected_descriptor_sha256 {
        return Err(ReleaseError::refused("descriptor_sha256_mismatch"));
    }
    let desc = parse_and_validate(&raw, allow_syn)?;
    verify_external_pins(&desc, pins)?;
    Ok((desc, sha, raw.len()))
}

pub(super) fn verify_release(
    pkg: &Path,
    pins: &ExpectedVerifyPins<'_>,
    uids: Option<&[u32]>,
    stop_at: Option<&Path>,
    allow_syn: bool,
) -> Res<ReleaseSummary> {
    validate_expected_verify_pins(pins)?;
    let def_uids = allowed_uids();
    let uids = uids.unwrap_or(&def_uids);
    let pkg_fd = open_dir_nofollow(pkg, uids, resolve_stop_at(stop_at))?;
    verify_package_inventory(&pkg_fd, uids)?;
    let (desc, sha, len) = read_and_check_descriptor(&pkg_fd, pins, uids, allow_syn)?;
    for m in &desc.members {
        verify_one_member(&pkg_fd, m, uids)?;
    }
    Ok(build_summary("BUNDLE_VERIFIED", pkg, sha, len, &desc))
}
