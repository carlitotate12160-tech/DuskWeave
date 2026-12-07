//! Typed synthetic RunRequest producer, negative manifest copy, and exact output classifiers.

use super::super::super::descriptor::{is_hex_lower, sha256_hex};
use super::super::binding::QualificationManifest;
use super::super::host::CoreAccount;
use super::super::input::{DRes, DeployError as E, MAX_MANIFEST_BYTES, new_random_uuid_v4};
use super::super::process::run_command_window;
use super::super::process_io::{CommandWindow, SubprocessOut};
use super::custody::HostSnapshot;
use super::evidence::ProbeCaseEvidence;
use duskweave::m1_context_input::{Candidate, ContextRequest, Priority};
use duskweave::m1_https::VERSION_HTTPS_LOOP;
use duskweave::m1_inference_budget::ReservationRequest;
use duskweave::m1_inference_permission::LiveBinding;
use duskweave::m1_inference_profile::{
    HTTPS_PUBLIC_RUN_PROFILE, PRO_V2_PROFILE, PRO_V2_TIMING_PROFILE,
};
use duskweave::m1_run::{RunRequest, RunSeed};
use duskweave::mission::{AssetRef, CampaignId, EngagementId, ExerciseMode, GoalRef, OperatorRef};
use std::path::Path;
use std::process::{Command, Stdio};
use uuid::Uuid;

const SETPRIV_BIN: &str = "/usr/bin/setpriv";
const CHILD_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

pub(super) const BRIDGE_SEED_HOST: &str = "bridge-probe.invalid";
pub(super) const MAX_PROBE_REQUEST_BYTES: usize = 16_384;
pub(super) const POSITIVE_SENTINEL_DISPOSITION: &str = "positive_missing_database_url_file";
pub(super) const SYNTHETIC_STOP_DSN: &str = "host=127.0.0.1 port=5432 \
    dbname=dw_bridge_probe_invalid user=dw_bridge_probe_invalid password=dw_bridge_probe_unused\n";
const POS_OUT: &[u8] = b"config_owner=core\nerror=missing_database_url_file\n";
const NEG_CODES: [&str; 3] = [
    "live_host_unavailable",
    "live_host_unqualified",
    "live_host_protocol_refused",
];

pub(super) fn gen_synthetic_ids() -> DRes<[Uuid; 7]> {
    let mut out = [Uuid::nil(); 7];
    for slot in &mut out {
        *slot = new_random_uuid_v4()?;
    }
    Ok(out)
}

pub(super) fn binding_from_manifest(m: &QualificationManifest) -> DRes<LiveBinding> {
    let qref = Uuid::parse_str(&m.qualification_ref)
        .ok()
        .filter(|u| !u.is_nil())
        .ok_or_else(|| E::refused("candidate_qualification_ref_invalid"))?;
    let binding = LiveBinding {
        qualification_ref: qref,
        release_sha256: m.release_sha256.clone(),
        resolver_ipv4: m.resolver_ipv4.clone(),
    };
    binding
        .validate_for(HTTPS_PUBLIC_RUN_PROFILE)
        .map_err(|_| E::refused("candidate_live_binding_invalid"))?;
    Ok(binding)
}

pub(super) fn build_probe_request(b: LiveBinding, until: i64, ids: &[Uuid; 7]) -> RunRequest {
    let [run_id, eng, camp, op, perm, goal, asset] = *ids;
    let mission = ReservationRequest {
        version: "m1_inference_reservation_request_v1".into(),
        engagement_id: EngagementId(eng),
        campaign_id: CampaignId(camp),
        operator_ref: OperatorRef(op),
        expected_mission_revision: 1,
        permission_id: perm,
        goal_ref: GoalRef(goal),
        exercise_mode: ExerciseMode::Blind,
    };
    let context = ContextRequest {
        version: "m1_context_prepare_request_v1".into(),
        mission,
        candidates: vec![Candidate {
            asset_ref: AssetRef(asset),
            priority: Priority::High,
        }],
    };
    let seed = RunSeed {
        asset_ref: AssetRef(asset),
        name: BRIDGE_SEED_HOST.into(),
    };
    RunRequest {
        version: VERSION_HTTPS_LOOP.into(),
        run_id,
        run_profile: HTTPS_PUBLIC_RUN_PROFILE.into(),
        execution_mode: "live".into(),
        inference_profile: Some(PRO_V2_PROFILE.into()),
        live_binding: Some(b),
        deadline_at_ms: until,
        context,
        seed_names: vec![seed],
    }
}

pub(super) fn verify_probe_request_bytes(raw: &[u8], exp: &LiveBinding) -> DRes<RunRequest> {
    let bad =
        raw.is_empty() || raw.len() > MAX_PROBE_REQUEST_BYTES || std::str::from_utf8(raw).is_err();
    if bad {
        return Err(E::refused("probe_request_size_or_utf8_invalid"));
    }
    let q = RunRequest::parse(raw).map_err(|_| E::refused("probe_request_parse_failed"))?;
    let timing = q.timing_profile().ok().flatten().map(|t| t.name);
    let seed = q.seed_names.first().map(|s| s.name.as_str());
    let ok = [
        q.live(),
        q.version == VERSION_HTTPS_LOOP,
        q.run_profile == HTTPS_PUBLIC_RUN_PROFILE,
        q.execution_mode == "live",
        q.inference_profile.as_deref() == Some(PRO_V2_PROFILE),
        timing == Some(PRO_V2_TIMING_PROFILE),
        q.live_binding.as_ref() == Some(exp),
        (q.seed_names.len(), seed) == (1, Some(BRIDGE_SEED_HOST)),
    ]
    .into_iter()
    .all(|v| v);
    ok.then_some(q)
        .ok_or_else(|| E::refused("probe_request_tuple_mismatch"))
}

pub(super) fn serialize_and_verify_probe_request(
    req: &RunRequest,
    exp: &LiveBinding,
) -> DRes<Vec<u8>> {
    let raw =
        serde_json::to_vec(req).map_err(|_| E::incomplete("probe_request_serialize_failed"))?;
    verify_probe_request_bytes(&raw, exp)?;
    Ok(raw)
}

pub(super) fn wrong_release_sha256(orig: &str) -> DRes<String> {
    if !is_hex_lower(orig, 64) {
        return Err(E::refused("candidate_release_sha256_invalid"));
    }
    let ch = if orig.starts_with('0') { '1' } else { '0' };
    Ok(format!("{ch}{}", &orig[1..]))
}

pub(super) fn build_negative_manifest_copy(
    orig: &QualificationManifest,
) -> DRes<(QualificationManifest, Vec<u8>, String)> {
    let mut copy = orig.clone();
    copy.release_sha256 = wrong_release_sha256(&orig.release_sha256)?;
    let mut raw = serde_json::to_vec_pretty(&copy)
        .map_err(|_| E::incomplete("negative_manifest_serialize_failed"))?;
    raw.push(b'\n');
    if raw.len() > MAX_MANIFEST_BYTES || std::str::from_utf8(&raw).is_err() {
        return Err(E::incomplete("negative_manifest_exceeds_limit"));
    }
    let sha = sha256_hex(&raw);
    Ok((copy, raw, sha))
}

pub(super) fn verify_negative_manifest_copy(
    orig: &QualificationManifest,
    raw: &[u8],
) -> DRes<QualificationManifest> {
    if raw.len() > MAX_MANIFEST_BYTES {
        return Err(E::refused("negative_manifest_exceeds_limit"));
    }
    let text = std::str::from_utf8(raw).map_err(|_| E::refused("negative_manifest_non_utf8"))?;
    let copy: QualificationManifest =
        serde_json::from_str(text).map_err(|_| E::refused("negative_manifest_malformed"))?;
    if !is_hex_lower(&copy.release_sha256, 64) || copy.release_sha256 == orig.release_sha256 {
        return Err(E::refused("negative_manifest_release_sha_invalid"));
    }
    let mut restored = copy.clone();
    restored.release_sha256 = orig.release_sha256.clone();
    (restored == *orig)
        .then_some(copy)
        .ok_or_else(|| E::refused("negative_manifest_extra_mutation"))
}

fn check_clean_exit_one(out: &SubprocessOut, tag: &str) -> DRes<()> {
    if out.code.is_none() {
        return Err(E::unknown(format!("{tag}_abnormal_termination")));
    }
    if out.code != Some(1) || out.stderr_bytes != 0 {
        return Err(E::incomplete(format!("{tag}_unexpected_exit_or_stderr")));
    }
    Ok(())
}

pub(super) fn classify_positive_exit(out: &SubprocessOut) -> DRes<String> {
    check_clean_exit_one(out, "positive_probe")?;
    (out.stdout == POS_OUT)
        .then(|| POSITIVE_SENTINEL_DISPOSITION.into())
        .ok_or_else(|| E::incomplete("positive_probe_sentinel_mismatch"))
}

pub(super) struct BridgePayloads {
    pub pos_req: Vec<u8>,
    pub neg_req: Vec<u8>,
    pub neg_manifest: Vec<u8>,
    pub neg_manifest_sha: String,
}

fn build_verified_probe_request(manifest: &QualificationManifest, until: i64) -> DRes<Vec<u8>> {
    let binding = binding_from_manifest(manifest)?;
    let req = build_probe_request(binding.clone(), until, &gen_synthetic_ids()?);
    serialize_and_verify_probe_request(&req, &binding)
}

pub(super) fn prepare_payloads(cand: &QualificationManifest, until: i64) -> DRes<BridgePayloads> {
    let pos_req = build_verified_probe_request(cand, until)?;
    let (nm, neg_manifest, neg_manifest_sha) = build_negative_manifest_copy(cand)?;
    let neg_req = build_verified_probe_request(&nm, until)?;
    Ok(BridgePayloads {
        pos_req,
        neg_req,
        neg_manifest,
        neg_manifest_sha,
    })
}

pub(super) fn run_core_probe(
    core_bin: &Path,
    core: &CoreAccount,
    req_path: &Path,
    stop_dsn: &Path,
    win: CommandWindow,
) -> DRes<SubprocessOut> {
    let (uid, gid) = (core.uid.to_string(), core.gid.to_string());
    let mut cmd = Command::new(SETPRIV_BIN);
    cmd.env_clear()
        .envs([
            ("PATH", CHILD_PATH),
            ("LC_ALL", "C"),
            ("DW_DATABASE_CONFIG_MODE", "file"),
        ])
        .env("DW_STOP_WRITER_DATABASE_URL_FILE", stop_dsn)
        .args(["--reuid", &uid, "--regid", &gid, "--clear-groups", "--"])
        .arg(core_bin)
        .args(["m1-run", "--input"])
        .arg(req_path)
        .args(["--timing-profile", PRO_V2_TIMING_PROFILE]);
    run_command_window(cmd, Stdio::null(), win, "core_probe")
}

pub(super) fn classify_negative_exit(out: &SubprocessOut) -> DRes<String> {
    check_clean_exit_one(out, "negative_probe")?;
    if out.stdout.windows(13).any(|w| w == b"config_owner=") {
        return Err(E::incomplete("negative_probe_reached_config_owner"));
    }
    NEG_CODES
        .iter()
        .find(|c| out.stdout == format!("error={c}\n").as_bytes())
        .map(|c| format!("negative_refused:{c}"))
        .ok_or_else(|| E::incomplete("negative_probe_unrecognized_refusal"))
}

pub(super) fn finish_host_probe(
    out: SubprocessOut,
    s: &HostSnapshot,
    rb: usize,
) -> DRes<ProbeCaseEvidence> {
    Ok(ProbeCaseEvidence {
        disposition: classify_negative_exit(&out)?,
        exit_code: out.code.unwrap_or(-1),
        child_mnt_ns: None,
        viewed_manifest_sha256: s.active_manifest.sha256.clone(),
        request_bytes: rb,
        isolated_private_ro_verified: false,
    })
}
