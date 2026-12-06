//! Preparation document loading, operation-directory custody, and transient context file lifecycle.

use super::super::super::custody::{CustodyCtx, open_dir_nofollow, validate_dir_stat};
use super::super::super::descriptor::ErrorStatus;
use super::super::binding::{PreparationReceipt, QualificationManifest};
use super::super::files::{
    read_strict_json_in, remove_owned_leaf_confirmed, write_exclusive_owned_bytes_in,
};
use super::super::host::CoreAccount;
use super::super::input::{
    DRes, DeployEnv, DeployError as E, DeployStatus, MAX_INTENT_BYTES, MAX_MANIFEST_BYTES,
    PreparationIntent,
};
use super::probe::SYNTHETIC_STOP_DSN;
use rustix::fd::OwnedFd;
use rustix::fs::{
    CWD, Gid, Mode, OFlags, ResolveFlags, Uid, fchmod, fchown, fstat, fsync, mkdirat, openat2,
};
use rustix::io::Errno;
use rustix::process::{getegid, geteuid};
use std::path::{Component, Path, PathBuf};

pub(super) const PROD_BRIDGE_REPORT_ROOT: &str =
    "/srv/duskweave/reports/public-https-candidate-bridge-r1";
pub(super) const REQ_POSITIVE_LEAF: &str = "request-positive.json";
pub(super) const REQ_NEGATIVE_LEAF: &str = "request-negative.json";
pub(super) const STOP_DSN_LEAF: &str = "synthetic-stop.dsn";
pub(super) const NEG_MANIFEST_LEAF: &str = "negative-candidate-manifest.json";
pub(super) const BRIDGE_RECEIPT_LEAF: &str = "bridge-receipt.json";
pub(super) const BRIDGE_UNSEALED_LEAF: &str = "bridge-receipt.unsealed.json";
pub(super) const BRIDGE_FAILURE_LEAF: &str = "bridge-publication-failure.json";
const NO_SYM: ResolveFlags = ResolveFlags::BENEATH.union(ResolveFlags::NO_SYMLINKS);
const DIR_FL: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::CLOEXEC);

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

fn is_traversable(st: &rustix::fs::Stat, c: &CoreAccount) -> bool {
    let m = st.st_mode;
    [
        (m & 0o001) != 0,
        st.st_gid == c.gid && (m & 0o010) != 0,
        st.st_uid == c.uid && (m & 0o100) != 0,
    ]
    .into_iter()
    .any(|v| v)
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
        let Component::Normal(seg) = comp else {
            return Err(E::refused("context_path_unnormalized"));
        };
        cur = openat2(&cur, seg.as_encoded_bytes(), DIR_FL, Mode::empty(), NO_SYM)
            .map_err(|_| E::refused("context_ancestor_open_failed"))?;
        let st = fstat(&cur).map_err(|_| E::refused("context_ancestor_stat_failed"))?;
        validate_dir_stat(&st, ctx)?;
        if !is_traversable(&st, c) {
            return Err(E::refused("context_ancestor_not_core_traversable"));
        }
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
    let mode = Mode::from_bits_truncate(perm);
    match mkdirat(p, name, mode) {
        Ok(()) => {}
        Err(Errno::EXIST) if !excl => {}
        Err(Errno::EXIST) => return Err(E::refused(format!("operation_dir_collision:{name}"))),
        Err(_) => return Err(E::incomplete("operation_dir_create_failed")),
    }
    let fd = openat2(p, name.as_bytes(), DIR_FL, Mode::empty(), NO_SYM)
        .map_err(|_| E::incomplete("operation_dir_open_failed"))?;
    fchown(&fd, Some(Uid::from_raw(own.0)), Some(Gid::from_raw(own.1)))
        .and_then(|()| fchmod(&fd, mode))
        .map_err(|_| E::incomplete("operation_dir_perm_failed"))?;
    let st = fstat(&fd).map_err(|_| E::incomplete("operation_dir_stat_failed"))?;
    validate_dir_stat(&st, CustodyCtx::new(u, ErrorStatus::Incomplete))?;
    if (st.st_uid, st.st_gid, st.st_mode & 0o7777) != (own.0, own.1, perm) {
        return Err(E::incomplete("operation_dir_owner_or_mode_mismatch"));
    }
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

struct ContextFile<'a>(&'a str, &'a [u8], (u32, u32), &'a [u32]);

pub(super) fn write_context_files(
    l: &OperationLayout,
    c: &CoreAccount,
    env: &DeployEnv,
    p: (&[u8], &[u8], &[u8]),
) -> DRes<()> {
    let (co, cu, ro) = (
        (c.uid, c.gid),
        [c.uid],
        (geteuid().as_raw(), getegid().as_raw()),
    );
    let items = [
        ContextFile(REQ_POSITIVE_LEAF, p.0, co, &cu),
        ContextFile(REQ_NEGATIVE_LEAF, p.1, co, &cu),
        ContextFile(STOP_DSN_LEAF, SYNTHETIC_STOP_DSN.as_bytes(), co, &cu),
        ContextFile(NEG_MANIFEST_LEAF, p.2, ro, &env.expected_uids),
    ];
    for ContextFile(leaf, bytes, own, uids) in items {
        write_exclusive_owned_bytes_in(&l.context_dir, leaf, bytes, 0o400, own, uids)?;
    }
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
