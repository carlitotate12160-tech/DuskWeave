//! Preparation document loading, operation-directory custody, host snapshots, and transient files.

use super::super::super::custody::{
    CustodyCtx, open_dir_nofollow, open_protected_file_in, stream_hash_file, validate_dir_stat,
};
use super::super::super::descriptor::{
    BINARY_MEMBERS, DESCRIPTOR_FILENAME, ErrorStatus, MAX_DESCRIPTOR_BYTES, MAX_MEMBER_BYTES,
    sha256_hex,
};
use super::super::binding::{PreparationReceipt, QualificationManifest};
use super::super::files::{
    create_exclusive_owned_stage, read_strict_json_in, remove_owned_leaf_confirmed,
    write_exclusive_owned_bytes_in,
};
use super::super::host::{CoreAccount, observe_boot_id};
use super::super::input::{
    DRes, DeployEnv, DeployError as E, DeployStatus, MAX_INTENT_BYTES, MAX_MANIFEST_BYTES,
    PreparationIntent,
};
use super::probe::SYNTHETIC_STOP_DSN;
use rustix::fd::{AsFd, OwnedFd};
use rustix::fs::{
    CWD, Gid, Mode, OFlags, ResolveFlags, Uid, fchmod, fchown, fstat, fsync, mkdirat, openat2,
};
use rustix::io::Errno;
use rustix::process::{getegid, geteuid};
use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

pub(super) const PROD_BRIDGE_REPORT_ROOT: &str =
    "/srv/duskweave/reports/public-https-candidate-bridge-r1";
pub(super) const REQ_POSITIVE_LEAF: &str = "request-positive.json";
pub(super) const REQ_NEGATIVE_LEAF: &str = "request-negative.json";
pub(super) const STOP_DSN_LEAF: &str = "synthetic-stop.dsn";
pub(super) const NEG_MANIFEST_LEAF: &str = "negative-candidate-manifest.json";
pub(super) const BRIDGE_RECEIPT_LEAF: &str = "bridge-receipt.json";
pub(super) const BRIDGE_UNSEALED_LEAF: &str = "bridge-receipt.unsealed.json";
pub(super) const BRIDGE_FAILURE_LEAF: &str = "bridge-publication-failure.json";
const PREP_FILES: [&str; 5] = [
    "preparation-intent.json",
    "preparation-receipt.json",
    "phase-journal.json",
    "candidate-manifest.json",
    "candidate-sql-row.json",
];
const NO_SYM: ResolveFlags = ResolveFlags::BENEATH.union(ResolveFlags::NO_SYMLINKS);
const DIR_FL: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::CLOEXEC);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HostFileIdentity {
    pub sha256: String,
    pub meta: (u64, u64, u64, u32, u32, u32, u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HostSnapshot {
    pub boot_id: Uuid,
    pub parent_mnt_ns: String,
    pub active_manifest: HostFileIdentity,
    pub preparation_hashes: BTreeMap<String, String>,
    pub installed_hashes: BTreeMap<String, String>,
    pub descriptor_sha256: String,
}

pub(super) struct OperationLayout {
    pub operations_dir: OwnedFd,
    pub op_dir: OwnedFd,
    pub context_dir: OwnedFd,
    pub evidence_dir: OwnedFd,
    pub context_dir_path: PathBuf,
}

fn read_400<T: serde::de::DeserializeOwned>(
    d: &OwnedFd,
    leaf: &str,
    u: &[u32],
    max: usize,
) -> DRes<(T, String)> {
    let (v, _, sha) = read_strict_json_in(d, leaf, u, &[0o400], max, DeployStatus::Refused)?;
    Ok((v, sha))
}

pub(super) fn load_preparation_docs(
    dir: &OwnedFd,
    exp: &str,
    env: &DeployEnv,
) -> DRes<(
    PreparationIntent,
    PreparationReceipt,
    QualificationManifest,
    String,
)> {
    let u = &env.expected_uids;
    let (i, isha): (PreparationIntent, _) =
        read_400(dir, "preparation-intent.json", u, MAX_INTENT_BYTES)?;
    if isha != exp {
        return Err(E::refused("preparation_sha256_mismatch"));
    }
    let (r, _): (PreparationReceipt, _) =
        read_400(dir, "preparation-receipt.json", u, MAX_INTENT_BYTES)?;
    let (c, csha): (QualificationManifest, _) =
        read_400(dir, "candidate-manifest.json", u, MAX_MANIFEST_BYTES)?;
    let ok = [
        r.status == "PREPARED_UNAPPLIED",
        r.intent_sha256 == isha,
        csha == r.candidate_manifest_sha256,
        c.qualification_ref == i.qualification_ref,
        (c.valid_from_ms, c.valid_until_ms) == (i.valid_from_ms, i.valid_until_ms),
    ]
    .into_iter()
    .all(|v| v);
    ok.then_some((i, r, c, csha))
        .ok_or_else(|| E::refused("preparation_candidate_mismatch"))
}

pub(super) fn observe_active_manifest_identity(env: &DeployEnv) -> DRes<HostFileIdentity> {
    let path = &env.active_manifest_path;
    let (Some(parent), Some(leaf)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
    else {
        return Err(E::refused("active_manifest_path_invalid"));
    };
    let dir = open_dir_nofollow(parent, &env.expected_uids, &env.stop_at)?;
    let ctx = CustodyCtx::new(&env.expected_uids, ErrorStatus::Refused);
    let lim = MAX_MANIFEST_BYTES as u64;
    let mut pf = open_protected_file_in(&dir, leaf, ctx, Some(&[0o400, 0o444]), lim)?;
    let md = pf
        .file
        .metadata()
        .map_err(|_| E::refused("active_manifest_stat_failed"))?;
    let sha256 = stream_hash_file(&mut pf, leaf, ctx, false)?;
    let meta = (
        md.dev(),
        md.ino(),
        pf.len,
        md.mode() & 0o7777,
        md.uid(),
        md.gid(),
        md.nlink(),
    );
    Ok(HostFileIdentity { sha256, meta })
}

fn hash_many(
    d: &OwnedFd,
    ns: &[&str],
    u: &[u32],
    m: &'static [u32],
    max: u64,
) -> DRes<BTreeMap<String, String>> {
    let ctx = CustodyCtx::new(u, ErrorStatus::Refused);
    let mut out = BTreeMap::new();
    for n in ns {
        let mut pf = open_protected_file_in(d, n, ctx, Some(m), max)?;
        out.insert((*n).to_owned(), stream_hash_file(&mut pf, n, ctx, false)?);
    }
    Ok(out)
}

fn hash_package_descriptor(env: &DeployEnv, i: &PreparationIntent) -> DRes<String> {
    let u = &env.expected_uids;
    let pdir = open_dir_nofollow(Path::new(&i.package_dir), u, &env.stop_at)?;
    let ctx = CustodyCtx::new(u, ErrorStatus::Refused);
    let lim = MAX_DESCRIPTOR_BYTES as u64;
    let mut pf =
        open_protected_file_in(&pdir, DESCRIPTOR_FILENAME, ctx, Some(&[0o400, 0o444]), lim)?;
    Ok(stream_hash_file(&mut pf, DESCRIPTOR_FILENAME, ctx, false)?)
}

fn hash_installed_binaries(env: &DeployEnv) -> DRes<BTreeMap<String, String>> {
    let u = &env.expected_uids;
    let bdir = open_dir_nofollow(&env.install_bin_dir, u, &env.stop_at)?;
    let bmodes: &[u32] = &[0o555, 0o500, 0o755, 0o700];
    hash_many(&bdir, &BINARY_MEMBERS, u, bmodes, MAX_MEMBER_BYTES)
}

pub(super) fn capture_host_snapshot(
    env: &DeployEnv,
    rdir: &OwnedFd,
    i: &PreparationIntent,
    pns: &str,
) -> DRes<HostSnapshot> {
    let u = &env.expected_uids;
    Ok(HostSnapshot {
        boot_id: observe_boot_id(env)?,
        parent_mnt_ns: pns.to_owned(),
        active_manifest: observe_active_manifest_identity(env)?,
        preparation_hashes: hash_many(rdir, &PREP_FILES, u, &[0o400], MAX_INTENT_BYTES as u64)?,
        installed_hashes: hash_installed_binaries(env)?,
        descriptor_sha256: hash_package_descriptor(env, i)?,
    })
}

fn is_traversable(st: &rustix::fs::Stat, c: &CoreAccount) -> bool {
    let m = st.st_mode;
    if st.st_uid == c.uid {
        (m & 0o100) != 0
    } else if st.st_gid == c.gid {
        (m & 0o010) != 0
    } else {
        (m & 0o001) != 0
    }
}

fn step_traversable_ancestor(
    cur: &OwnedFd,
    comp: Component<'_>,
    ctx: CustodyCtx<'_>,
    c: &CoreAccount,
) -> DRes<OwnedFd> {
    let Component::Normal(seg) = comp else {
        return Err(E::refused("context_path_unnormalized"));
    };
    let next = openat2(cur, seg.as_encoded_bytes(), DIR_FL, Mode::empty(), NO_SYM)
        .map_err(|_| E::refused("context_ancestor_open_failed"))?;
    let st = fstat(&next).map_err(|_| E::refused("context_ancestor_stat_failed"))?;
    validate_dir_stat(&st, ctx)?;
    if !is_traversable(&st, c) {
        return Err(E::refused("context_ancestor_not_core_traversable"));
    }
    Ok(next)
}

pub(super) fn verify_core_traversable_ancestors(
    path: &Path,
    stop: &Path,
    u: &[u32],
    c: &CoreAccount,
) -> DRes<()> {
    let rel = path
        .strip_prefix(stop)
        .map_err(|_| E::refused("context_path_outside_root"))?;
    let ctx = CustodyCtx::new(u, ErrorStatus::Refused);
    let mut cur = openat2(CWD, stop, DIR_FL, Mode::empty(), ResolveFlags::NO_SYMLINKS)
        .map_err(|_| E::refused("context_ancestor_open_failed"))?;
    for comp in rel.components() {
        cur = step_traversable_ancestor(&cur, comp, ctx, c)?;
    }
    Ok(())
}

fn create_dir_entry(p: &OwnedFd, name: &str, mode: Mode, excl: bool) -> DRes<()> {
    match mkdirat(p, name, mode) {
        Ok(()) => Ok(()),
        Err(Errno::EXIST) if !excl => Ok(()),
        Err(Errno::EXIST) => Err(E::refused(format!("operation_dir_collision:{name}"))),
        Err(_) => Err(E::incomplete("operation_dir_create_failed")),
    }
}

fn apply_and_verify_dir_ownership(fd: &OwnedFd, own: (u32, u32), perm: u32, u: &[u32]) -> DRes<()> {
    let mode = Mode::from_bits_truncate(perm);
    fchown(fd, Some(Uid::from_raw(own.0)), Some(Gid::from_raw(own.1)))
        .and_then(|()| fchmod(fd, mode))
        .map_err(|_| E::incomplete("operation_dir_perm_failed"))?;
    let st = fstat(fd).map_err(|_| E::incomplete("operation_dir_stat_failed"))?;
    validate_dir_stat(&st, CustodyCtx::new(u, ErrorStatus::Incomplete))?;
    if (st.st_uid, st.st_gid, st.st_mode & 0o7777) != (own.0, own.1, perm) {
        return Err(E::incomplete("operation_dir_owner_or_mode_mismatch"));
    }
    Ok(())
}

fn setup_owned_dir(
    p: &OwnedFd,
    name: &str,
    own: (u32, u32),
    perm: u32,
    u: &[u32],
    excl: bool,
) -> DRes<OwnedFd> {
    create_dir_entry(p, name, Mode::from_bits_truncate(perm), excl)?;
    let fd = openat2(p, name.as_bytes(), DIR_FL, Mode::empty(), NO_SYM)
        .map_err(|_| E::incomplete("operation_dir_open_failed"))?;
    apply_and_verify_dir_ownership(&fd, own, perm, u)?;
    fsync(p).map_err(|_| E::incomplete("operation_parent_fsync_failed"))?;
    Ok(fd)
}

pub(super) fn create_operation_layout(
    root: &Path,
    op_id: &str,
    c: &CoreAccount,
    env: &DeployEnv,
) -> DRes<OperationLayout> {
    let u = &env.expected_uids;
    let rfd = open_dir_nofollow(root, u, &env.stop_at)?;
    let (uid, gid) = (geteuid().as_raw(), getegid().as_raw());
    let operations_dir = setup_owned_dir(&rfd, "operations", (uid, c.gid), 0o750, u, false)?;
    let op_dir = setup_owned_dir(&operations_dir, op_id, (uid, c.gid), 0o750, u, true)?;
    let context_dir = setup_owned_dir(&op_dir, "context", (uid, c.gid), 0o750, u, true)?;
    let evidence_dir = setup_owned_dir(&op_dir, "evidence", (uid, gid), 0o700, u, true)?;
    let context_dir_path = root.join("operations").join(op_id).join("context");
    verify_core_traversable_ancestors(&context_dir_path, &env.stop_at, u, c)?;
    Ok(OperationLayout {
        operations_dir,
        op_dir,
        context_dir,
        evidence_dir,
        context_dir_path,
    })
}

fn stage_request_0440(dir: &OwnedFd, leaf: &str, bytes: &[u8], own: (u32, u32)) -> DRes<()> {
    let mut file = create_exclusive_owned_stage(dir, leaf)?;
    file.write_all(bytes)
        .map_err(|_| E::incomplete(format!("custody_write_failed:{leaf}")))?;
    fchown(
        file.as_fd(),
        Some(Uid::from_raw(own.0)),
        Some(Gid::from_raw(own.1)),
    )
    .and_then(|()| fchmod(file.as_fd(), Mode::from_bits_truncate(0o440)))
    .and_then(|()| fsync(file.as_fd()))
    .map_err(|_| E::incomplete(format!("custody_perm_or_fsync_failed:{leaf}")))
}

fn verify_request_0440(
    dir: &OwnedFd,
    leaf: &str,
    bytes: &[u8],
    own: (u32, u32),
    uids: &[u32],
) -> DRes<()> {
    let ctx = CustodyCtx::new(uids, ErrorStatus::Incomplete);
    let mut pf = open_protected_file_in(dir, leaf, ctx, Some(&[0o440]), bytes.len() as u64)?;
    let st = fstat(pf.file.as_fd())
        .map_err(|_| E::incomplete(format!("protected_stat_failed:{leaf}")))?;
    let meta_ok =
        (st.st_uid, st.st_gid, st.st_nlink, pf.len) == (own.0, own.1, 1, bytes.len() as u64);
    if !meta_ok || stream_hash_file(&mut pf, leaf, ctx, false)? != sha256_hex(bytes) {
        return Err(E::incomplete(format!("written_custody_mismatch:{leaf}")));
    }
    fsync(dir).map_err(|_| E::incomplete("custody_dir_fsync_failed"))
}

fn write_request_file_0440(
    dir: &OwnedFd,
    leaf: &str,
    bytes: &[u8],
    own: (u32, u32),
    uids: &[u32],
) -> DRes<()> {
    stage_request_0440(dir, leaf, bytes, own)?;
    verify_request_0440(dir, leaf, bytes, own, uids)
}

pub(super) fn write_context_files(
    l: &OperationLayout,
    c: &CoreAccount,
    env: &DeployEnv,
    p: (&[u8], &[u8], &[u8]),
) -> DRes<()> {
    let (uid, gid) = (geteuid().as_raw(), getegid().as_raw());
    let (req_own, stop_uids) = ((uid, c.gid), [c.uid]);
    for (leaf, bytes) in [(REQ_POSITIVE_LEAF, p.0), (REQ_NEGATIVE_LEAF, p.1)] {
        write_request_file_0440(&l.context_dir, leaf, bytes, req_own, &env.expected_uids)?;
    }
    let stop = SYNTHETIC_STOP_DSN.as_bytes();
    write_exclusive_owned_bytes_in(
        &l.context_dir,
        STOP_DSN_LEAF,
        stop,
        0o400,
        (c.uid, c.gid),
        &stop_uids,
    )?;
    write_exclusive_owned_bytes_in(
        &l.context_dir,
        NEG_MANIFEST_LEAF,
        p.2,
        0o400,
        (uid, gid),
        &env.expected_uids,
    )?;
    Ok(())
}

pub(super) fn remove_transient_context_files(l: &OperationLayout) -> DRes<()> {
    for leaf in [
        REQ_POSITIVE_LEAF,
        REQ_NEGATIVE_LEAF,
        STOP_DSN_LEAF,
        NEG_MANIFEST_LEAF,
    ] {
        remove_owned_leaf_confirmed(&l.context_dir, leaf)?;
    }
    fsync(&l.context_dir).map_err(|_| E::unknown("context_dir_disposal_fsync_unresolved"))
}
