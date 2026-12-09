//! Owner-local publication, serialization and custody cases of local control.
use super::{assert_unqualified, private_root, sample_request, scope};
use crate::control_domain::Fail;
use crate::control_domain::mission::{CampaignId, EngagementId};
use crate::m1_run_control::premise::{
    BASELINE_VERSION, PremiseState, RunBaseline, STATE_VERSION, baseline_path, encode_record,
    load_state, premise_dir, request_sha256, run_dir, state_path,
};
use crate::m1_run_control::storage::{Publication, fault};
use crate::m1_run_control::{Binding, TerrainGuard};
use serde_json::json;
use uuid::Uuid;

const DURABILITY: Fail = Fail::Unresolved("run_control_durability_unconfirmed");

fn no_temporary_files(dir: &std::path::Path) -> bool {
    std::fs::read_dir(dir).unwrap().all(|f| {
        !f.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".tmp-")
    })
}

#[test]
fn failure_or_expiry_before_rename_keeps_prior_bytes_and_removes_only_the_temporary() {
    for (seed, injected) in [
        (21, fault::Fault::BeforeRename),
        (22, fault::Fault::DeadlinePassed),
    ] {
        let root = private_root("prerename");
        let (e, c, r1, _) = scope(seed);
        let q1 = sample_request(e, c, r1);
        let binding = Binding::initialize_with_root(&root.0, &q1).unwrap();
        let before = std::fs::read(state_path(&root.0, e, c)).unwrap();

        fault::arm(injected);
        assert_unqualified(
            TerrainGuard::begin_with_root(&root.0, e, c),
            "pre-rename begin",
        );
        assert_eq!(std::fs::read(state_path(&root.0, e, c)).unwrap(), before);
        assert!(no_temporary_files(&premise_dir(&root.0, e, c)));
        binding.current().unwrap();

        // A known pending publication is not cleared by a failed resolution.
        let mut guard = TerrainGuard::begin_with_root(&root.0, e, c).unwrap();
        fault::arm(injected);
        assert_unqualified(guard.resolve(), "pre-rename resolve");
        drop(guard);
        assert!(load_state(&root.0, e, c).unwrap().pending);
        assert!(no_temporary_files(&premise_dir(&root.0, e, c)));
    }
}

#[test]
fn visible_rename_without_directory_acknowledgment_is_never_treated_as_rollback() {
    let root = private_root("unconfirmed");
    let (e, c, r1, r2) = scope(23);
    let q1 = sample_request(e, c, r1);
    let b1 = Binding::initialize_with_root(&root.0, &q1).unwrap();

    // BEGIN: refused, but the advanced pending state is already visible.
    fault::arm(fault::Fault::DirectorySync);
    assert_eq!(
        TerrainGuard::begin_with_root(&root.0, e, c).err(),
        Some(DURABILITY)
    );
    let state = load_state(&root.0, e, c).unwrap();
    assert_eq!((state.generation, state.pending), (1, true));
    assert_eq!(b1.current().err(), Some(Fail::State("run_control_stopped")));

    // RESOLVE: the advanced resolved state is visible and a later run can bind it.
    let (e2, c2, _, _) = scope(24);
    let mut guard = TerrainGuard::begin_with_root(&root.0, e2, c2).unwrap();
    fault::arm(fault::Fault::DirectorySync);
    assert_eq!(guard.resolve(), Ok(Publication::DurabilityUnconfirmed));
    drop(guard);
    let state = load_state(&root.0, e2, c2).unwrap();
    assert_eq!((state.generation, state.pending), (1, false));
    let q2 = sample_request(e2, c2, r2);
    Binding::initialize_with_root(&root.0, &q2)
        .unwrap()
        .current()
        .unwrap();
}

#[test]
fn unacknowledged_baseline_publication_refuses_and_is_retained() {
    let root = private_root("baseline-ack");
    let (e, c, r1, _) = scope(25);
    let mut guard = TerrainGuard::begin_with_root(&root.0, e, c).unwrap();
    assert_eq!(guard.resolve(), Ok(Publication::Confirmed));
    drop(guard);
    let q1 = sample_request(e, c, r1);
    fault::arm(fault::Fault::DirectorySync);
    assert_eq!(
        Binding::initialize_with_root(&root.0, &q1).err(),
        Some(DURABILITY)
    );
    assert!(baseline_path(&root.0, r1).exists());
    assert_unqualified(
        Binding::initialize_with_root(&root.0, &q1),
        "retained run sentinel refuses a second baseline",
    );
}

#[test]
fn serializer_bounds_and_invalid_record_rejection() {
    let min_state = PremiseState {
        version: STATE_VERSION.to_owned(),
        engagement_id: EngagementId(Uuid::nil()),
        campaign_id: CampaignId(Uuid::nil()),
        generation: 0,
        pending: false,
    };
    let max_state = PremiseState {
        generation: u64::MAX,
        ..min_state.clone()
    };
    let max_base = RunBaseline {
        version: BASELINE_VERSION.to_owned(),
        engagement_id: EngagementId(Uuid::nil()),
        campaign_id: CampaignId(Uuid::nil()),
        run_id: Uuid::nil(),
        generation: u64::MAX,
        request_sha256: "f".repeat(64),
    };
    assert_eq!(encode_record(&min_state).unwrap().len(), 172);
    assert_eq!(encode_record(&max_state).unwrap().len(), 191);
    assert_eq!(encode_record(&max_base).unwrap().len(), 313);
    let oversized_struct = PremiseState {
        version: "v".repeat(400),
        ..min_state
    };
    assert_unqualified(encode_record(&oversized_struct), "oversized struct");

    let root = private_root("corrupt");
    let (e, c, r1, r2) = scope(1);
    let q1 = sample_request(e, c, r1);
    let q2 = sample_request(e, c, r2);
    let sha1 = request_sha256(&q1).unwrap();
    let sha2 = request_sha256(&q2).unwrap();
    let b1 = Binding::initialize_with_root(&root.0, &q1).unwrap();
    let good_state = std::fs::read(state_path(&root.0, e, c)).unwrap();
    let good_base = std::fs::read(baseline_path(&root.0, r1)).unwrap();
    // Valid records padded with JSON whitespace isolate the reader's byte cap.
    let padded = |record: &[u8], len: usize| {
        let mut bytes = record.to_vec();
        bytes.resize(len, b' ');
        bytes
    };
    std::fs::write(state_path(&root.0, e, c), padded(&good_state, 512)).unwrap();
    std::fs::write(baseline_path(&root.0, r1), padded(&good_base, 512)).unwrap();
    load_state(&root.0, e, c).unwrap();
    b1.current().unwrap();
    std::fs::write(baseline_path(&root.0, r1), &good_base).unwrap();

    for bad in [
        b"{}".to_vec(),
        b"{\"version\":\"m1_premise_state_v1\"}".to_vec(),
        vec![0xff, 0xfe],
        serde_json::to_vec(&json!({"version":"wrong","engagement_id":e,"campaign_id":c,"generation":0,"pending":false})).unwrap(),
        serde_json::to_vec(&json!({"version":STATE_VERSION,"engagement_id":EngagementId(Uuid::from_u128(9)),"campaign_id":c,"generation":0,"pending":false})).unwrap(),
        serde_json::to_vec(&json!({"version":STATE_VERSION,"engagement_id":e,"campaign_id":c,"generation":0,"pending":false,"extra":1})).unwrap(),
        padded(&good_state, 513),
    ] {
        std::fs::write(state_path(&root.0, e, c), &bad).unwrap();
        assert_unqualified(load_state(&root.0, e, c), "bad state load");
        assert_unqualified(b1.current(), "bad state current");
        assert_unqualified(Binding::initialize_with_root(&root.0, &q2), "bad state init");
        assert_unqualified(TerrainGuard::begin_with_root(&root.0, e, c), "bad state begin");
    }
    std::fs::write(state_path(&root.0, e, c), &good_state).unwrap();

    for bad_base in [
        b"{".to_vec(),
        vec![0xff],
        serde_json::to_vec(&json!({"version":"wrong","engagement_id":e,"campaign_id":c,"run_id":r1,"generation":0,"request_sha256":sha1})).unwrap(),
        serde_json::to_vec(&json!({"version":BASELINE_VERSION,"engagement_id":e,"campaign_id":c,"run_id":r2,"generation":0,"request_sha256":sha1})).unwrap(),
        serde_json::to_vec(&json!({"version":BASELINE_VERSION,"engagement_id":e,"campaign_id":c,"run_id":r1,"generation":0,"request_sha256":sha2})).unwrap(),
        serde_json::to_vec(&json!({"version":BASELINE_VERSION,"engagement_id":e,"campaign_id":c,"run_id":r1,"generation":0,"request_sha256":"F".repeat(64)})).unwrap(),
        serde_json::to_vec(&json!({"version":BASELINE_VERSION,"engagement_id":e,"campaign_id":c,"run_id":r1,"generation":0,"request_sha256":sha1,"extra":true})).unwrap(),
        padded(&good_base, 513),
    ] {
        std::fs::write(baseline_path(&root.0, r1), &bad_base).unwrap();
        assert_unqualified(b1.current(), "bad baseline current");
        assert_unqualified(Binding::qualify_with_root(&root.0, &q1), "bad baseline qualify");
    }
    let mismatched_gen = serde_json::to_vec(&json!({"version":BASELINE_VERSION,"engagement_id":e,"campaign_id":c,"run_id":r1,"generation":1,"request_sha256":sha1})).unwrap();
    std::fs::write(baseline_path(&root.0, r1), &mismatched_gen).unwrap();
    assert_unqualified(b1.current(), "tampered baseline generation vs bound");
    assert_eq!(
        Binding::qualify_with_root(&root.0, &q1).err(),
        Some(Fail::State("run_control_stopped"))
    );
}

#[test]
fn typed_scope_keeps_the_wire_form_and_refuses_a_swapped_or_foreign_scope() {
    let root = private_root("typed");
    let (e, c, r1, _) = scope(26);
    let q1 = sample_request(e, c, r1);
    Binding::initialize_with_root(&root.0, &q1).unwrap();
    let state = format!(
        "{{\"version\":\"{STATE_VERSION}\",\"engagement_id\":\"{}\",\"campaign_id\":\"{}\",\"generation\":0,\"pending\":false}}",
        e.0, c.0
    );
    assert_eq!(
        std::fs::read_to_string(state_path(&root.0, e, c)).unwrap(),
        state
    );
    assert!(run_dir(&root.0, r1).is_dir());
    let swapped = sample_request(EngagementId(c.0), CampaignId(e.0), r1);
    assert_unqualified(
        Binding::qualify_with_root(&root.0, &swapped),
        "swapped scope",
    );
    let (e2, c2, _, _) = scope(27);
    assert_unqualified(load_state(&root.0, e2, c2), "foreign scope");
}

#[cfg(unix)]
#[test]
fn unix_symlinks_and_group_world_modes_refuse() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = private_root("unix");
    let (e, c, r1, r2) = scope(10);
    let q1 = sample_request(e, c, r1);
    let q2 = sample_request(e, c, r2);
    let b1 = Binding::initialize_with_root(&root.0, &q1).unwrap();

    let sym_root = std::env::temp_dir().join(format!("dw-ctrl-sym-{}", std::process::id()));
    let _ = std::fs::remove_file(&sym_root);
    symlink(&root.0, &sym_root).unwrap();
    assert_unqualified(
        Binding::initialize_with_root(&sym_root, &q2),
        "symlink root",
    );
    let _ = std::fs::remove_file(&sym_root);

    let decoy = root.0.join("decoy.json");
    std::fs::copy(state_path(&root.0, e, c), &decoy).unwrap();
    std::fs::remove_file(state_path(&root.0, e, c)).unwrap();
    symlink(&decoy, state_path(&root.0, e, c)).unwrap();
    assert_unqualified(b1.current(), "symlink state.json");
    std::fs::remove_file(state_path(&root.0, e, c)).unwrap();
    std::fs::rename(&decoy, state_path(&root.0, e, c)).unwrap();

    std::fs::set_permissions(
        state_path(&root.0, e, c),
        std::fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    assert_unqualified(b1.current(), "world-readable state.json");
    std::fs::set_permissions(
        state_path(&root.0, e, c),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();

    let bad_dir = root.0.join("bad-perms");
    std::fs::create_dir(&bad_dir).unwrap();
    std::fs::set_permissions(&bad_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_unqualified(Binding::initialize_with_root(&bad_dir, &q2), "0755 root");
    let _ = std::fs::remove_dir(&bad_dir);
}

/// A real fault: the root can be written and searched but not opened to sync it.
#[cfg(unix)]
#[test]
fn unsynced_new_premise_directory_refuses_before_any_record_is_written() {
    use std::os::unix::fs::PermissionsExt;
    let root = private_root("new-dir-sync");
    let (e, c, _, _) = scope(27);
    let mode = |bits| std::fs::set_permissions(&root.0, std::fs::Permissions::from_mode(bits));
    mode(0o300).unwrap();
    let readable = std::fs::File::open(&root.0).is_ok();
    let begun = TerrainGuard::begin_with_root(&root.0, e, c).err();
    mode(0o700).unwrap();
    assert!(!readable, "this fault needs an unprivileged test user");
    assert_eq!(
        begun,
        Some(Fail::Unresolved("run_control_durability_unconfirmed"))
    );
    assert!(!state_path(&root.0, e, c).exists());
}
