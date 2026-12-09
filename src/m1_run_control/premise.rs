//! Campaign premise generation/pending state and immutable run baseline records.
use super::super::control_domain::m1_run::RunRequest;
use super::super::control_domain::mission::{CampaignId, EngagementId};
use super::super::control_domain::{Fail, Res};
use super::custody_probe::PreparationScope;
use super::storage::{
    CampaignLock, MAX_RECORD_BYTES, Publication, create_private_dir, dir_exists, lock_campaign,
    publish_atomic, read_bounded_file, sync_dir,
};
use super::{CONTROL_BOUND, UNAVAILABLE, qualify_root, root_until, safe_root};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Instant;
use uuid::Uuid;

pub(crate) const STATE_VERSION: &str = "m1_premise_state_v1";
pub(crate) const BASELINE_VERSION: &str = "m1_run_premise_binding_v1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PremiseState {
    pub version: String,
    pub engagement_id: EngagementId,
    pub campaign_id: CampaignId,
    pub generation: u64,
    pub pending: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RunBaseline {
    pub version: String,
    pub engagement_id: EngagementId,
    pub campaign_id: CampaignId,
    pub run_id: Uuid,
    pub generation: u64,
    pub request_sha256: String,
}

#[allow(dead_code)]
pub(crate) fn lock_path(root: &Path, e: EngagementId, c: CampaignId) -> PathBuf {
    root.join(format!("{e}.{c}.premise.lock"))
}

pub(crate) fn premise_dir(root: &Path, e: EngagementId, c: CampaignId) -> PathBuf {
    root.join(format!("{e}.{c}.premise"))
}

pub(crate) fn state_path(root: &Path, e: EngagementId, c: CampaignId) -> PathBuf {
    premise_dir(root, e, c).join("state.json")
}

pub(crate) fn run_dir(root: &Path, run: Uuid) -> PathBuf {
    root.join(format!("{run}.premise-binding"))
}

pub(crate) fn baseline_path(root: &Path, run: Uuid) -> PathBuf {
    run_dir(root, run).join("binding.json")
}

pub(crate) fn request_sha256(q: &RunRequest) -> Res<String> {
    q.validate()?;
    let bytes = serde_json::to_vec(q).map_err(|_| UNAVAILABLE)?;
    let digest = Sha256::digest(&bytes);
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

pub(crate) fn encode_record<T: Serialize>(value: &T) -> Res<Vec<u8>> {
    let bytes = serde_json::to_vec(value).map_err(|_| UNAVAILABLE)?;
    let utf8_ok = std::str::from_utf8(&bytes).is_ok();
    let bounded = !bytes.is_empty() && bytes.len() <= MAX_RECORD_BYTES;
    (utf8_ok && bounded).then_some(bytes).ok_or(UNAVAILABLE)
}

fn parse_state(bytes: &[u8], e: EngagementId, c: CampaignId) -> Res<PremiseState> {
    let text = std::str::from_utf8(bytes).map_err(|_| UNAVAILABLE)?;
    let state: PremiseState = serde_json::from_str(text).map_err(|_| UNAVAILABLE)?;
    let valid = [
        state.version == STATE_VERSION,
        !e.0.is_nil(),
        !c.0.is_nil(),
        state.engagement_id == e,
        state.campaign_id == c,
    ];
    valid
        .into_iter()
        .all(|v| v)
        .then_some(state)
        .ok_or(UNAVAILABLE)
}

fn valid_sha256_hex(raw: &str, expected: &str) -> bool {
    raw.len() == 64
        && raw == expected
        && raw.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn parse_baseline(
    bytes: &[u8],
    e: EngagementId,
    c: CampaignId,
    run: Uuid,
    expected_sha: &str,
) -> Res<RunBaseline> {
    let text = std::str::from_utf8(bytes).map_err(|_| UNAVAILABLE)?;
    let baseline: RunBaseline = serde_json::from_str(text).map_err(|_| UNAVAILABLE)?;
    let valid = [
        baseline.version == BASELINE_VERSION,
        !e.0.is_nil(),
        !c.0.is_nil(),
        !run.is_nil(),
        baseline.engagement_id == e,
        baseline.campaign_id == c,
        baseline.run_id == run,
        valid_sha256_hex(&baseline.request_sha256, expected_sha),
    ];
    valid
        .into_iter()
        .all(|v| v)
        .then_some(baseline)
        .ok_or(UNAVAILABLE)
}

pub(crate) fn load_state(root: &Path, e: EngagementId, c: CampaignId) -> Res<PremiseState> {
    let dir = premise_dir(root, e, c);
    let bytes = read_bounded_file(root, &dir, &state_path(root, e, c))?;
    parse_state(&bytes, e, c)
}

pub(crate) fn load_baseline(
    root: &Path,
    e: EngagementId,
    c: CampaignId,
    run: Uuid,
    expected_sha: &str,
) -> Res<RunBaseline> {
    let dir = run_dir(root, run);
    let bytes = read_bounded_file(root, &dir, &baseline_path(root, run))?;
    parse_baseline(&bytes, e, c, run, expected_sha)
}

fn publish_state(root: &Path, state: &PremiseState, deadline: Instant) -> Res<Publication> {
    let bytes = encode_record(state)?;
    let dir = premise_dir(root, state.engagement_id, state.campaign_id);
    let target = state_path(root, state.engagement_id, state.campaign_id);
    publish_atomic(root, &dir, &target, &bytes, deadline)
}

/// A new record directory is durable only once the root that names it is synced,
/// so nothing is written into it before that is acknowledged.
fn create_record_dir(root: &Path, dir: &Path) -> Res<()> {
    create_private_dir(root, dir)?;
    sync_dir(root).or_else(|_| Publication::DurabilityUnconfirmed.require_confirmed())
}

fn require_scope(e: EngagementId, c: CampaignId) -> Res<()> {
    let named = !e.0.is_nil() && !c.0.is_nil();
    named.then_some(()).ok_or(UNAVAILABLE)
}

#[allow(dead_code)]
pub(super) fn init_or_load_state(
    root: &Path,
    e: EngagementId,
    c: CampaignId,
    deadline: Instant,
) -> Res<PremiseState> {
    require_scope(e, c)?;
    let dir = premise_dir(root, e, c);
    if dir_exists(&dir)? {
        return load_state(root, e, c);
    }
    create_record_dir(root, &dir)?;
    let initial = PremiseState {
        version: STATE_VERSION.to_owned(),
        engagement_id: e,
        campaign_id: c,
        generation: 0,
        pending: false,
    };
    publish_state(root, &initial, deadline)?.require_confirmed()?;
    Ok(initial)
}

#[allow(dead_code)]
pub(super) fn create_baseline(
    root: &Path,
    e: EngagementId,
    c: CampaignId,
    run: Uuid,
    generation: u64,
    request_sha256: String,
    deadline: Instant,
) -> Res<RunBaseline> {
    require_scope(e, c)?;
    if run.is_nil() {
        return Err(UNAVAILABLE);
    }
    let dir = run_dir(root, run);
    create_record_dir(root, &dir)?;
    let baseline = RunBaseline {
        version: BASELINE_VERSION.to_owned(),
        engagement_id: e,
        campaign_id: c,
        run_id: run,
        generation,
        request_sha256,
    };
    let bytes = encode_record(&baseline)?;
    publish_atomic(root, &dir, &baseline_path(root, run), &bytes, deadline)?.require_confirmed()?;
    Ok(baseline)
}

#[allow(dead_code)]
fn next_generation(root: &Path, dir: &Path, e: EngagementId, c: CampaignId) -> Res<u64> {
    if !dir_exists(dir)? {
        create_record_dir(root, dir)?;
        return Ok(1);
    }
    let current = load_state(root, e, c)?;
    if current.pending {
        return Err(Fail::State("run_control_unresolved"));
    }
    current.generation.checked_add(1).ok_or(UNAVAILABLE)
}

#[allow(dead_code)]
pub(super) fn begin_mutation(
    root: &Path,
    e: EngagementId,
    c: CampaignId,
    deadline: Instant,
) -> Res<u64> {
    require_scope(e, c)?;
    let dir = premise_dir(root, e, c);
    let next = next_generation(root, &dir, e, c)?;
    let next_state = PremiseState {
        version: STATE_VERSION.to_owned(),
        engagement_id: e,
        campaign_id: c,
        generation: next,
        pending: true,
    };
    // SQL may follow only a confirmed pending publication.
    publish_state(root, &next_state, deadline)?.require_confirmed()?;
    Ok(next)
}

#[allow(dead_code)]
pub(super) fn resolve_mutation(
    root: &Path,
    e: EngagementId,
    c: CampaignId,
    expected_generation: u64,
    deadline: Instant,
) -> Res<Publication> {
    let current = load_state(root, e, c)?;
    let valid = current.pending && current.generation == expected_generation;
    if !valid {
        return Err(UNAVAILABLE);
    }
    let resolved = PremiseState {
        version: STATE_VERSION.to_owned(),
        engagement_id: e,
        campaign_id: c,
        generation: expected_generation,
        pending: false,
    };
    publish_state(root, &resolved, deadline)
}

#[allow(dead_code)]
pub(super) fn bind_new_run(
    root: &Path,
    e: EngagementId,
    c: CampaignId,
    run: Uuid,
    request_sha256: &str,
    deadline: Instant,
) -> Res<u64> {
    let state = init_or_load_state(root, e, c, deadline)?;
    if state.pending {
        return Err(Fail::State("run_control_stopped"));
    }
    create_baseline(
        root,
        e,
        c,
        run,
        state.generation,
        request_sha256.to_owned(),
        deadline,
    )?;
    Ok(state.generation)
}

pub(super) fn verify_current(
    root: &Path,
    e: EngagementId,
    c: CampaignId,
    run: Uuid,
    generation: u64,
    request_sha256: &str,
) -> Res<()> {
    let baseline = load_baseline(root, e, c, run, request_sha256)?;
    if baseline.generation != generation {
        return Err(UNAVAILABLE);
    }
    let state = load_state(root, e, c)?;
    let active = !state.pending && state.generation == generation;
    active
        .then_some(())
        .ok_or(Fail::State("run_control_stopped"))
}

#[allow(dead_code)]
pub(crate) struct TerrainGuard {
    root: PathBuf,
    engagement: EngagementId,
    campaign: CampaignId,
    generation: u64,
    _lock: CampaignLock,
}

impl TerrainGuard {
    #[allow(dead_code)]
    pub(crate) fn begin(e: EngagementId, c: CampaignId) -> Res<Option<Self>> {
        if std::env::var_os("DW_M1_RUN_CONTROL_ROOT").is_none() {
            return Ok(None);
        }
        let deadline = Instant::now() + CONTROL_BOUND;
        let root = root_until(deadline)?;
        Self::begin_in_root(root, e, c, deadline).map(Some)
    }

    #[allow(dead_code)]
    pub(crate) fn begin_with_root(root: &Path, e: EngagementId, c: CampaignId) -> Res<Self> {
        let deadline = Instant::now() + CONTROL_BOUND;
        qualify_root(root, &PreparationScope::until(deadline))?;
        Self::begin_in_root(root.to_path_buf(), e, c, deadline)
    }

    #[allow(dead_code)]
    fn begin_in_root(
        root: PathBuf,
        e: EngagementId,
        c: CampaignId,
        deadline: Instant,
    ) -> Res<Self> {
        require_scope(e, c)?;
        let lock = lock_campaign(&root, &lock_path(&root, e, c), deadline)?;
        let generation = begin_mutation(&root, e, c, deadline)?;
        if Instant::now() >= deadline {
            return Err(UNAVAILABLE);
        }
        Ok(Self {
            root,
            engagement: e,
            campaign: c,
            generation,
            _lock: lock,
        })
    }

    #[allow(dead_code)]
    pub(crate) fn resolve(&mut self) -> Res<Publication> {
        let deadline = Instant::now() + CONTROL_BOUND;
        safe_root(&self.root)?;
        resolve_mutation(
            &self.root,
            self.engagement,
            self.campaign,
            self.generation,
            deadline,
        )
    }
}
