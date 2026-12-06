//! Candidate qualification bridge: private unapplied candidate view without host activation.

mod context;
mod custody;
mod evidence;
mod namespace;
mod probe;
mod protocol;
mod verify;

use super::super::custody::open_dir_nofollow;
use super::super::descriptor::is_hex_lower;
use super::super::{emit_json, parse_flags, sanitize_process_env};
use super::binding::{PreparationReceipt, QualificationManifest};
use super::emit_deploy_error;
use super::files::{OperationLock, acquire_prepare_lock};
use super::host::{CoreAccount, resolve_core_account};
use super::host_pg::check_quiescence;
use super::input::{
    DRes, DeployEnv, DeployError as E, PreparationIntent, check_root_euid, validate_window_bounds,
};
use super::process::OperationBudget;
use super::reconcile::ReconcileSummary;
use context::run_private_context;
use custody::{
    HostSnapshot, OperationLayout, PROD_BRIDGE_REPORT_ROOT, REQ_POSITIVE_LEAF, STOP_DSN_LEAF,
    capture_host_snapshot, create_operation_layout, load_preparation_docs,
    remove_transient_context_files, write_context_files,
};
use evidence::{
    BridgePins, BridgeReceipt, ProbeCaseEvidence, prod_quarantine, publish_bridge_receipt,
    sync_layout_dirs,
};
use namespace::read_mnt_ns_id;
use probe::{BridgePayloads, classify_negative_exit, prepare_payloads, run_core_probe};
use protocol::{BridgeCase, ControlFrame, ControlPayload};
use rustix::fd::OwnedFd;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};
use uuid::Uuid;
use verify::{run_orig_reconcile, verify_bridge_identity};

const PROD_BRIDGE_SOURCE: &str = "/srv/duskweave/src/public-https-candidate-bridge-r1";
const PROD_BRIDGE_LOCK: &str = "/run/duskweave/public-https-candidate-bridge.lock";
const PROD_ORIG_OP: &str =
    "/srv/duskweave/reports/public-https-prepare-reconcile-r1/operator/dw-qualify";

#[derive(Debug, Clone, PartialEq, Eq)]
struct BridgeInput {
    prep_sha: String,
    pins: BridgePins,
    operation_id: String,
}

impl BridgeInput {
    fn parse(args: &[&str]) -> DRes<Self> {
        const FLAGS: [&str; 5] = [
            "--expected-preparation-sha256",
            "--bridge-commit",
            "--bridge-tree",
            "--bridge-sha256",
            "--operation-id",
        ];
        let mut v = parse_flags(args, &FLAGS)?.into_iter();
        let mut nx = || v.next().unwrap_or_default();
        let (prep_sha, commit, tree, sha256, operation_id) = (nx(), nx(), nx(), nx(), nx());
        let op_ok = Uuid::parse_str(&operation_id)
            .ok()
            .is_some_and(|u| !u.is_nil() && u.to_string() == operation_id);
        for (ok, r) in [
            (
                is_hex_lower(&prep_sha, 64),
                "expected_preparation_sha256_invalid",
            ),
            (is_hex_lower(&commit, 40), "bridge_commit_invalid"),
            (is_hex_lower(&tree, 40), "bridge_tree_invalid"),
            (is_hex_lower(&sha256, 64), "bridge_sha256_invalid"),
            (commit != tree, "bridge_commit_tree_swap"),
            (op_ok, "operation_id_invalid"),
        ] {
            if !ok {
                return Err(E::refused(r));
            }
        }
        Ok(Self {
            prep_sha,
            pins: BridgePins {
                commit,
                tree,
                sha256,
            },
            operation_id,
        })
    }
}

#[derive(Debug, Clone)]
struct BridgeEnv {
    source_root: PathBuf,
    report_root: PathBuf,
    lock_path: PathBuf,
    orig_op_bin: PathBuf,
}

impl BridgeEnv {
    fn production() -> Self {
        Self {
            source_root: PROD_BRIDGE_SOURCE.into(),
            report_root: PROD_BRIDGE_REPORT_ROOT.into(),
            lock_path: PROD_BRIDGE_LOCK.into(),
            orig_op_bin: PROD_ORIG_OP.into(),
        }
    }
}

#[derive(Clone, Copy)]
struct BridgeCx<'a> {
    inp: &'a BridgeInput,
    env: &'a DeployEnv,
    be: &'a BridgeEnv,
    b: OperationBudget,
}

type HostArgs<'a> = (
    &'a CoreAccount,
    &'a OperationLayout,
    &'a HostSnapshot,
    usize,
);
type PrivArgs<'a> = (&'a HostSnapshot, &'a ControlFrame, &'a str, usize);

trait BridgeOps {
    fn verify(&mut self, cx: BridgeCx<'_>, i: &PreparationIntent) -> DRes<()>;
    fn reconcile(
        &mut self,
        cx: BridgeCx<'_>,
        i: &PreparationIntent,
        r: &PreparationReceipt,
    ) -> DRes<ReconcileSummary>;
    fn host_probe(&mut self, cx: BridgeCx<'_>, a: HostArgs<'_>) -> DRes<ProbeCaseEvidence>;
    fn priv_probe(&mut self, cx: BridgeCx<'_>, a: PrivArgs<'_>) -> DRes<ProbeCaseEvidence>;
    fn sync_dirs(&mut self, l: &OperationLayout) -> DRes<()> {
        sync_layout_dirs(l)
    }
}

struct ProdBridgeOps;

fn poll_host_probe_quiescence(env: &DeployEnv, b: OperationBudget, end: Instant) -> DRes<bool> {
    let Err(e) = check_quiescence(env, true, b) else {
        return Ok(true);
    };
    if e.reason != "active_runtime_processes_present" {
        return Err(e);
    }
    let left = end.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(E::unknown("host_probe_disposal_unresolved"));
    }
    std::thread::sleep(left.min(Duration::from_millis(50)));
    Ok(false)
}

fn wait_host_probe_quiescence(env: &DeployEnv, b: OperationBudget) -> DRes<()> {
    let settle = b
        .command_window()?
        .remaining_work()
        .min(Duration::from_secs(5));
    let end = Instant::now() + settle;
    while !poll_host_probe_quiescence(env, b, end)? {}
    Ok(())
}

impl BridgeOps for ProdBridgeOps {
    fn verify(&mut self, cx: BridgeCx<'_>, i: &PreparationIntent) -> DRes<()> {
        verify_bridge_identity(&cx.be.source_root, cx.env, &cx.inp.pins, i, cx.b)
    }

    fn reconcile(
        &mut self,
        cx: BridgeCx<'_>,
        i: &PreparationIntent,
        r: &PreparationReceipt,
    ) -> DRes<ReconcileSummary> {
        run_orig_reconcile(&cx.be.orig_op_bin, cx.env, i, r, &cx.inp.prep_sha, cx.b)
    }

    fn host_probe(
        &mut self,
        cx: BridgeCx<'_>,
        (core, l, s, rb): HostArgs<'_>,
    ) -> DRes<ProbeCaseEvidence> {
        let bin = cx.env.install_bin_dir.join("duskweave");
        let req = l.context_dir_path.join(REQ_POSITIVE_LEAF);
        let dsn = l.context_dir_path.join(STOP_DSN_LEAF);
        let out = run_core_probe(&bin, core, &req, &dsn, cx.b)?;
        wait_host_probe_quiescence(cx.env, cx.b)?;
        Ok(ProbeCaseEvidence {
            disposition: classify_negative_exit(&out)?,
            exit_code: out.code.unwrap_or(-1),
            child_mnt_ns: None,
            viewed_manifest_sha256: s.active_manifest.sha256.clone(),
            request_bytes: rb,
            isolated_private_ro_verified: false,
        })
    }

    fn priv_probe(
        &mut self,
        cx: BridgeCx<'_>,
        (s, run, sha, rb): PrivArgs<'_>,
    ) -> DRes<ProbeCaseEvidence> {
        run_private_context(cx.env, s, run, sha, rb, cx.b)
    }
}

struct LoadedPreparation {
    rdir: OwnedFd,
    intent: PreparationIntent,
    prep_rec: PreparationReceipt,
    cand: QualificationManifest,
    csha: String,
}

fn acquire_bridge_lock(cx: BridgeCx<'_>) -> DRes<OperationLock> {
    check_root_euid(cx.env)?;
    let mut lock_env = cx.env.clone();
    lock_env.lock_path = cx.be.lock_path.clone();
    acquire_prepare_lock(&lock_env)
}

fn load_and_verify_preparation(
    cx: BridgeCx<'_>,
    ops: &mut impl BridgeOps,
) -> DRes<LoadedPreparation> {
    let rdir = open_dir_nofollow(&cx.env.report_root, &cx.env.expected_uids, &cx.env.stop_at)?;
    let (intent, prep_rec, cand, csha) = load_preparation_docs(&rdir, &cx.inp.prep_sha, cx.env)?;
    ops.verify(cx, &intent)?;
    validate_window_bounds(
        intent.valid_from_ms,
        intent.valid_until_ms,
        cx.env.now_ms()?,
    )?;
    Ok(LoadedPreparation {
        rdir,
        intent,
        prep_rec,
        cand,
        csha,
    })
}

fn capture_and_verify_initial_host(
    cx: BridgeCx<'_>,
    ops: &mut impl BridgeOps,
    prep: &LoadedPreparation,
) -> DRes<(ReconcileSummary, CoreAccount, String, HostSnapshot)> {
    let pre = ops.reconcile(cx, &prep.intent, &prep.prep_rec)?;
    let core = resolve_core_account(cx.env)?;
    let pns = read_mnt_ns_id(&cx.env.proc_root, None)?;
    let snap = capture_host_snapshot(cx.env, &prep.rdir, &prep.intent, &pns)?;
    let ok = [
        prep.cand.core_uid == core.uid,
        prep.cand.boot_id == snap.boot_id.to_string(),
        snap.descriptor_sha256 == prep.intent.descriptor_sha256,
        snap.installed_hashes == prep.prep_rec.installed_hashes,
    ]
    .into_iter()
    .all(|v| v);
    if !ok {
        return Err(E::refused("bridge_initial_host_binding_mismatch"));
    }
    Ok((pre, core, pns, snap))
}

fn stage_bridge_context(
    cx: BridgeCx<'_>,
    prep: &LoadedPreparation,
    core: &CoreAccount,
) -> DRes<(OperationLayout, BridgePayloads)> {
    let pl = prepare_payloads(&prep.cand, prep.intent.valid_until_ms)?;
    let layout = create_operation_layout(&cx.be.report_root, &cx.inp.operation_id, core, cx.env)?;
    write_context_files(
        &layout,
        core,
        cx.env,
        (&pl.pos_req, &pl.neg_req, &pl.neg_manifest),
    )?;
    Ok((layout, pl))
}

fn run_bridge_probes(
    cx: BridgeCx<'_>,
    ops: &mut impl BridgeOps,
    core: &CoreAccount,
    layout: &OperationLayout,
    snap: &HostSnapshot,
    ctx: (&str, &str, &BridgePayloads),
) -> DRes<(ProbeCaseEvidence, ProbeCaseEvidence, ProbeCaseEvidence)> {
    let (pns, csha, pl) = ctx;
    let mk = |c| {
        let p = ControlPayload::Run {
            prep_sha: cx.inp.prep_sha.clone(),
            bridge_pins: cx.inp.pins.clone(),
            parent_ns: pns.to_owned(),
        };
        ControlFrame::new(&cx.inp.operation_id, c, p)
    };
    let o_ev = ops.host_probe(cx, (core, layout, snap, pl.pos_req.len()))?;
    let p_ev = ops.priv_probe(
        cx,
        (snap, &mk(BridgeCase::Positive), csha, pl.pos_req.len()),
    )?;
    let n_ev = ops.priv_probe(
        cx,
        (
            snap,
            &mk(BridgeCase::Negative),
            &pl.neg_manifest_sha,
            pl.neg_req.len(),
        ),
    )?;
    remove_transient_context_files(layout)?;
    Ok((o_ev, p_ev, n_ev))
}

fn verify_post_and_publish(
    cx: BridgeCx<'_>,
    ops: &mut impl BridgeOps,
    prep: LoadedPreparation,
    layout: &OperationLayout,
    host: (&CoreAccount, &str, HostSnapshot, &ReconcileSummary),
    probes: (ProbeCaseEvidence, ProbeCaseEvidence, ProbeCaseEvidence),
) -> DRes<BridgeReceipt> {
    let (core, pns, snap, pre) = host;
    if capture_host_snapshot(cx.env, &prep.rdir, &prep.intent, pns)? != snap {
        return Err(E::unknown("host_state_drift_detected"));
    }
    let post = ops.reconcile(cx, &prep.intent, &prep.prep_rec)?;
    let receipt = BridgeReceipt::verified(
        (&cx.inp.operation_id, &cx.inp.prep_sha, cx.inp.pins.clone()),
        (&prep.intent, &prep.cand, prep.csha),
        core,
        snap,
        (pre, &post),
        probes,
    );
    publish_bridge_receipt(
        layout,
        &receipt,
        cx.env,
        cx.b,
        &prep.intent,
        |l| ops.sync_dirs(l),
        prod_quarantine,
    )?;
    Ok(receipt)
}

fn orchestrate_bridge(cx: BridgeCx<'_>, ops: &mut impl BridgeOps) -> DRes<BridgeReceipt> {
    let _lock = acquire_bridge_lock(cx)?;
    let prep = load_and_verify_preparation(cx, ops)?;
    let (pre, core, pns, snap) = capture_and_verify_initial_host(cx, ops, &prep)?;
    let (layout, pl) = stage_bridge_context(cx, &prep, &core)?;
    let probes = run_bridge_probes(cx, ops, &core, &layout, &snap, (&pns, &prep.csha, &pl))?;
    verify_post_and_publish(cx, ops, prep, &layout, (&core, &pns, snap, &pre), probes)
}

fn run_bridge_public(args: &[&str]) -> DRes<BridgeReceipt> {
    sanitize_process_env()?;
    let inp = BridgeInput::parse(args)?;
    let (env, be) = (DeployEnv::production(), BridgeEnv::production());
    let cx = BridgeCx {
        inp: &inp,
        env: &env,
        be: &be,
        b: OperationBudget::new(),
    };
    orchestrate_bridge(cx, &mut ProdBridgeOps)
}

pub(super) fn run_cli(args: &[&str]) -> ExitCode {
    if let Some((&"__context", rest)) = args.split_first() {
        return context::run_internal_context_cli(rest);
    }
    match run_bridge_public(args) {
        Ok(receipt) => {
            emit_json(&receipt);
            ExitCode::SUCCESS
        }
        Err(err) => emit_deploy_error(&err),
    }
}

#[cfg(test)]
#[path = "../../../../../tests/dw_qualify/candidate_bridge.rs"]
mod tests;
