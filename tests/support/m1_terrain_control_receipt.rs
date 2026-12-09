//! Real guard resolution through finalize to the emitted JSON disposition.
use super::*;
use crate::m1_control_lifecycle_tests::{private_root, scope};
use crate::m1_run_control::TerrainGuard;
use crate::m1_run_control::premise::load_state;
use crate::m1_run_control::storage::fault;

fn committed_receipt() -> TerrainReceipt {
    let mut receipt = TerrainReceipt::failure("unavailable", "unused", None, None);
    receipt.result = "accepted".into();
    receipt.publication = "committed".into();
    receipt.history = "completed".into();
    receipt
}

#[test]
fn unacknowledged_resolution_keeps_sql_fields_and_exits_unresolved() {
    let root = private_root("receipt-unconfirmed");
    let (e, c, _, _) = scope(31);
    let guard = TerrainGuard::begin_with_root(&root.0, e, c).unwrap();
    let receipt = committed_receipt();
    let plain = serde_json::to_value(&receipt).unwrap();

    fault::arm(fault::Fault::DirectorySync);
    let local = finalize_guard(Some(guard), &receipt);
    let mut json = render_receipt(&receipt, local).unwrap();

    assert_eq!(json["local_control"], "published_durability_unconfirmed");
    assert_eq!(
        local.failure(),
        Some(Fail::Unresolved("run_control_durability_unconfirmed"))
    );
    json.as_object_mut().unwrap().remove("local_control");
    assert_eq!(
        json, plain,
        "SQL publication and history claims are preserved"
    );
    let state = load_state(&root.0, e, c).unwrap();
    assert_eq!((state.generation, state.pending), (1, false));
}

#[test]
fn confirmed_resolution_is_silent_and_failure_before_publication_stays_pending() {
    let root = private_root("receipt-disposition");
    let (e, c, _, _) = scope(32);
    let guard = TerrainGuard::begin_with_root(&root.0, e, c).unwrap();
    let receipt = committed_receipt();
    let local = finalize_guard(Some(guard), &receipt);
    assert_eq!(local.failure(), None);
    assert!(
        render_receipt(&receipt, local)
            .unwrap()
            .get("local_control")
            .is_none()
    );

    let guard = TerrainGuard::begin_with_root(&root.0, e, c).unwrap();
    fault::arm(fault::Fault::BeforeRename);
    let local = finalize_guard(Some(guard), &receipt);
    let json = render_receipt(&receipt, local).unwrap();
    assert_eq!(json["local_control"], "unresolved");
    assert_eq!(
        local.failure(),
        Some(Fail::Config("run_control_unqualified"))
    );
    assert!(load_state(&root.0, e, c).unwrap().pending);
}

#[test]
fn unacknowledged_begin_refuses_before_sql_and_reports_unresolved_local_control() {
    let failure = Fail::Unresolved("run_control_durability_unconfirmed");
    let (receipt, error) = build_failure_outcome("m1-terrain-record", None, None, failure);
    assert_eq!(error, Some(failure));
    let json = render_receipt(&receipt, LocalControl::Unresolved(failure)).unwrap();
    assert_eq!(json["result"], "refused");
    assert_eq!(json["reason"], "run_control_durability_unconfirmed");
    assert_eq!(json["publication"], "not_committed");
    assert_eq!(json["local_control"], "unresolved");
}

#[test]
fn unacknowledged_resolution_outranks_the_sql_refusal_in_the_exit_error() {
    let refusal = Some(Fail::State("mission_permission_refused"));
    let unconfirmed = LocalControl::PublishedDurabilityUnconfirmed;
    assert_eq!(
        unconfirmed.exit_failure(refusal),
        Some(DURABILITY_UNCONFIRMED)
    );
    let unresolved = LocalControl::Unresolved(Fail::State("run_control_unresolved"));
    assert_eq!(unresolved.exit_failure(refusal), refusal);
    assert_eq!(LocalControl::Settled.exit_failure(refusal), refusal);
}
