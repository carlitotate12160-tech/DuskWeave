//! Real end-to-end CLI coverage for `duskweave m1-inference-budget` on the
//! owned disposable database: reserve/recover/cancel written through a
//! broker-only login while reserve reads Mission publication through a
//! core-only login, the bounded pre-send receipt, missing-outcome reporting,
//! refused categories and bounded input handling without credential or
//! request echo. Admin access is fixture setup only; cluster-role fixtures
//! serialize under db().
//!
//! Requires the packet's authorized disposable PostgreSQL service.

use duskweave::m1_inference_budget::{ReservationAction, ReservationRequest};
use serde_json::{Value, json};
use std::process::{Command, Output};
use uuid::Uuid;

#[path = "support/m1_inference_budget.rs"]
mod budget;
#[path = "support/m1_inference_permission.rs"]
mod consent;
#[path = "support/registration_db.rs"]
mod db_support;
#[path = "support/m1_inference_budget_cli_roles.rs"]
mod roles;
#[path = "support/database_wait_db.rs"]
mod wait_db;
use db_support::*;
#[path = "support/m1_session.rs"]
mod session_support;

fn invoke(args: &[String]) -> Output {
    roles::env_local().separated(args).output().unwrap()
}

fn stdout_text(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn real_cli_reserve_recover_cancel_emit_only_pre_send_receipts() {
    let _g = db();
    let (q, _source) = budget::fixture(0xf004);
    let input = wait_db::InputFile::new(&serde_json::to_value(&q).unwrap(), "budget-lifecycle");
    let id = budget::op();

    for (action, outcome, kind) in [
        ("reserve", "durable", "reserved_not_sent"),
        ("recover", "durable", "reserved_not_sent"),
        ("cancel", "durable", "cancelled_never_sent"),
        ("recover", "durable", "cancelled_never_sent"),
    ] {
        let out = invoke(&budget::args(action, id, input.path()));
        assert!(
            out.status.success(),
            "{action} failed: {}",
            stdout_text(&out)
        );
        let receipt = budget::receipt(&out);
        assert_eq!(receipt["kind"], "m1_inference_reservation_receipt_v1");
        assert_eq!(receipt["outcome"], outcome);
        assert_eq!(receipt["operation_id"], id.0.to_string());
        assert_eq!(receipt["record"]["kind"], kind);
        budget::assert_flags_off(&receipt);
    }
    // Replay of reserve under a new operation allocates the next generation.
    let out = invoke(&budget::args("reserve", budget::op(), input.path()));
    assert!(out.status.success());
    let receipt = budget::receipt(&out);
    assert_eq!(receipt["record"]["generation"], 2);
    budget::assert_flags_off(&receipt);
}

#[test]
fn cli_missing_recover_reports_missing_and_cancel_of_missing_is_refused() {
    let _g = db();
    let (q, _source) = budget::fixture(0xf005);
    let input = wait_db::InputFile::new(&serde_json::to_value(&q).unwrap(), "budget-missing");
    // Recover on a never-reserved operation is a clean negative answer.
    let out = invoke(&budget::args("recover", budget::op(), input.path()));
    assert!(out.status.success(), "{}", stdout_text(&out));
    let receipt = budget::receipt(&out);
    assert_eq!(receipt["outcome"], "missing");
    assert_eq!(receipt["record"], Value::Null);
    budget::assert_flags_off(&receipt);
    // Cancel of a missing record refuses: it must not claim absence, and the
    // guarded function raises the missing-reservation refusal.
    let out = invoke(&budget::args("cancel", budget::op(), input.path()));
    assert!(!out.status.success());
    let receipt = budget::receipt(&out);
    assert_eq!(receipt["outcome"], "refused");
    assert_eq!(receipt["record"], Value::Null);
    budget::assert_flags_off(&receipt);
}

#[test]
fn cli_refused_and_invalid_inputs_never_touch_or_echo_state() {
    let _g = db();
    let (q, _source) = budget::fixture(0xf006);
    let before = budget::state(&q);
    let good = wait_db::InputFile::new(&serde_json::to_value(&q).unwrap(), "budget-ok");
    // Unknown action / malformed operation flag / missing flags.
    for args in [
        budget::args("hold", budget::op(), good.path()),
        vec![
            "m1-inference-budget".into(),
            "--action".into(),
            "reserve".into(),
            "--operation".into(),
            "not-a-uuid".into(),
            "--input".into(),
            good.path().into(),
        ],
        vec!["m1-inference-budget".into()],
    ] {
        let out = invoke(&args);
        assert!(!out.status.success());
    }
    // Unreadable and malformed input files.
    let malformed = wait_db::InputFile::new(&json!({"broken": true}), "budget-bad");
    for args in [
        budget::args("reserve", budget::op(), "missing-SYNTHETIC_SENTINEL.json"),
        budget::args("reserve", budget::op(), malformed.path()),
    ] {
        let out = invoke(&args);
        assert!(!out.status.success());
        assert!(
            !stdout_text(&out).contains("SYNTHETIC"),
            "input content or path must not echo: {}",
            stdout_text(&out)
        );
    }
    // Oversize input is refused by the same bound as every other ingress.
    let oversized = std::env::temp_dir().join(format!("dw-budget-big-{}.json", std::process::id()));
    std::fs::write(&oversized, " ".repeat(16385)).unwrap();
    let out = invoke(&budget::args(
        "reserve",
        budget::op(),
        oversized.to_str().unwrap(),
    ));
    assert!(!out.status.success());
    std::fs::remove_file(&oversized).unwrap();
    // A consent-less scope refuses through the receipt.
    session_support::ensure_broker_logins();
    let (e, c) = scope(0xf007);
    let mut raw = budget::registration_value(e, c, session_support::now());
    raw.as_object_mut()
        .unwrap()
        .remove("m1_inference_permission");
    budget::register(e, c, &raw);
    let mut qc = budget::request(
        e,
        c,
        &budget::registration_value(e, c, session_support::now()),
    );
    qc.permission_id = Uuid::from_u128(0xf007);
    let consentless =
        wait_db::InputFile::new(&serde_json::to_value(&qc).unwrap(), "budget-noconsent");
    let out = invoke(&budget::args("reserve", budget::op(), consentless.path()));
    assert!(!out.status.success());
    let receipt = budget::receipt(&out);
    assert_eq!(receipt["outcome"], "refused");
    assert_eq!(receipt["record"], Value::Null);
    budget::assert_flags_off(&receipt);
    assert_eq!(budget::state(&q), before);
}

#[test]
fn cli_receipt_is_bounded_and_never_echoes_credentials() {
    let _g = db();
    let (q, _source) = budget::fixture(0xf008);
    let mut value = serde_json::to_value(&q).unwrap();
    value["goal_ref"] = json!("SYNTHETIC_SECRET_SENTINEL");
    let input = wait_db::InputFile::new(&value, "budget-sentinel");
    // Rejected input never echoes its content onto the receipt stream.
    let out = invoke(&budget::args("reserve", budget::op(), input.path()));
    let text = stdout_text(&out);
    assert!(!text.contains("SYNTHETIC_SECRET_SENTINEL"));
    // No DSN material may appear on either stream.
    roles::safe_text(&out);
    // A well-formed run's receipt fields stay within the declared catalog.
    let good = wait_db::InputFile::new(&serde_json::to_value(&q).unwrap(), "budget-good");
    let out = invoke(&budget::args("reserve", budget::op(), good.path()));
    assert!(out.status.success());
    let receipt = budget::receipt(&out);
    let keys: Vec<&str> = receipt
        .as_object()
        .unwrap()
        .keys()
        .map(|k| k.as_str())
        .collect();
    for key in &keys {
        assert!(
            [
                "kind",
                "request",
                "operation_id",
                "record",
                "outcome",
                "current_permission",
                "dispatch_granted",
                "provider_qualified",
                "send_qualified",
                "acquisition_qualified",
            ]
            .contains(key),
            "unexpected receipt field {key}"
        );
    }
}

/// Reserve, fresh-process recover, cancel and recover again. Every step is
/// read back from the ledger, not inferred from the receipt alone.
fn lifecycle(q: &ReservationRequest, config: &roles::Configuration) {
    let tag = format!("budget-split-{}", config.label);
    let input = wait_db::InputFile::new(&serde_json::to_value(q).unwrap(), &tag);
    let id = budget::op();
    let fence = budget::state(q)["fence"].clone();
    let writer = roles::writer_oid();
    let mut reserved = Value::Null;
    for (action, revision, kind) in [
        ("reserve", 1, "reserved_not_sent"),
        ("recover", 1, "reserved_not_sent"),
        ("cancel", 2, "cancelled_never_sent"),
        ("recover", 2, "cancelled_never_sent"),
    ] {
        let args = budget::args(action, id, input.path());
        let out = config.separated(&args).output().unwrap();
        let text = roles::safe_text(&out);
        assert!(
            out.status.success(),
            "{} {action} failed: {text}",
            config.label
        );
        let receipt = budget::receipt(&out);
        assert_eq!(receipt["outcome"], "durable");
        budget::assert_flags_off(&receipt);
        let state = budget::state(q);
        let rows: Vec<&Value> = state["ledger"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["operation_id"] == json!(id.0))
            .collect();
        assert_eq!(rows.len(), revision as usize, "{action}");
        let row = rows[rows.len() - 1];
        if reserved.is_null() {
            reserved = row.clone();
        }
        assert_eq!(row["writer_oid"], json!(writer), "broker writer identity");
        assert_eq!(row["record_revision"], json!(revision));
        assert_eq!(row["kind"], json!(kind));
        for key in ["generation", "capacity", "request", "writer_oid"] {
            assert_eq!(row[key], reserved[key], "{action} changed {key}");
        }
        for key in ["generation", "capacity", "writer_oid", "kind"] {
            assert_eq!(receipt["record"][key], row[key], "receipt {key}");
        }
        assert_eq!(state["fence"], budget::fence_after(&fence, revision));
    }
}

#[test]
fn separated_core_and_broker_logins_carry_the_reservation_lifecycle() {
    let _g = db();
    let (q, _source) = budget::fixture(0xf009);
    roles::assert_separated(&q);
    for config in roles::configurations() {
        lifecycle(&q, &config);
    }
}

#[test]
fn recover_and_cancel_need_no_core_configuration_but_reserve_does() {
    let _g = db();
    let (q, _source) = budget::fixture(0xf00a);
    for config in roles::configurations() {
        let tag = format!("budget-nocore-{}", config.label);
        let input = wait_db::InputFile::new(&serde_json::to_value(&q).unwrap(), &tag);
        let id = budget::op();
        let args = budget::args("reserve", id, input.path());
        let out = config.separated(&args).output().unwrap();
        let text = roles::safe_text(&out);
        assert!(out.status.success(), "{} reserve: {text}", config.label);
        for (action, kind) in [
            ("recover", "reserved_not_sent"),
            ("cancel", "cancelled_never_sent"),
            ("recover", "cancelled_never_sent"),
        ] {
            let args = budget::args(action, id, input.path());
            let out = config.command(&args, &[&config.broker]).output().unwrap();
            let text = roles::safe_text(&out);
            assert!(out.status.success(), "{} {action}: {text}", config.label);
            let receipt = budget::receipt(&out);
            assert_eq!(receipt["record"]["kind"], kind);
            budget::assert_flags_off(&receipt);
        }
        let args = budget::args("reserve", budget::op(), input.path());
        assert_refused_unchanged(&q, config.command(&args, &[&config.broker]));
    }
}

#[test]
fn broker_configuration_is_required_with_no_fallback_to_core() {
    let _g = db();
    let (q, _source) = budget::fixture(0xf00b);
    for config in roles::configurations() {
        let tag = format!("budget-nobroker-{}", config.label);
        let input = wait_db::InputFile::new(&serde_json::to_value(&q).unwrap(), &tag);
        let held = budget::op();
        let args = budget::args("reserve", held, input.path());
        let out = config.separated(&args).output().unwrap();
        let text = roles::safe_text(&out);
        assert!(out.status.success(), "{} reserve: {text}", config.label);
        let core_as_broker = (config.broker.0, config.core.1.clone());
        for (action, op) in [
            ("reserve", budget::op()),
            ("recover", held),
            ("cancel", held),
        ] {
            let args = budget::args(action, op, input.path());
            for selectors in [
                vec![&config.core],
                vec![&config.core, &core_as_broker],
                vec![&config.core, &config.broker, &config.conflicting],
            ] {
                assert_refused_unchanged(&q, config.command(&args, &selectors));
            }
        }
        // Release the held capacity before the next configuration source.
        let args = budget::args("cancel", held, input.path());
        let out = config.separated(&args).output().unwrap();
        let text = roles::safe_text(&out);
        assert!(out.status.success(), "{} cancel: {text}", config.label);
    }
}

/// Neither a different qualified Broker nor the shared combined-role login
/// may claim, cancel or rewrite a hold written by another login.
#[test]
fn a_hold_stays_with_its_original_writer_login() {
    let _g = db();
    let (historical, _source) = budget::fixture(0xf00c);
    let (current, _source) = budget::fixture(0xf00d);
    let config = roles::env_local();
    let port = session_support::db_port();
    let combined = (config.broker.0, session_support::broker_dsn(port));
    let other = (config.broker.0, roles::other_broker_dsn());
    // Synthetic historical hold written by the shared combined-role login.
    let old = budget::run(&historical, budget::op(), ReservationAction::Reserve)
        .unwrap()
        .unwrap();
    assert_ne!(old.writer_oid, roles::writer_oid());
    let value = serde_json::to_value(&current).unwrap();
    let input = wait_db::InputFile::new(&value, "budget-writer-current");
    let held = budget::op();
    let args = budget::args("reserve", held, input.path());
    let out = config.separated(&args).output().unwrap();
    let text = roles::safe_text(&out);
    assert!(out.status.success(), "reserve: {text}");

    let value = serde_json::to_value(&historical).unwrap();
    let old_input = wait_db::InputFile::new(&value, "budget-writer-historical");
    for (q, path, op, strangers) in [
        (
            &historical,
            old_input.path(),
            old.operation_id,
            vec![&combined, &other, &config.broker],
        ),
        (&current, input.path(), held, vec![&combined, &other]),
    ] {
        for action in ["reserve", "recover", "cancel"] {
            for stranger in &strangers {
                let args = budget::args(action, op, path);
                assert_refused_unchanged(q, config.command(&args, &[&config.core, stranger]));
            }
        }
    }
    // The original writer still settles its own hold.
    let args = budget::args("cancel", held, input.path());
    let out = config.separated(&args).output().unwrap();
    let text = roles::safe_text(&out);
    assert!(out.status.success(), "cancel: {text}");
}

/// A bounded refusal receipt, no credential echo and no scoped mutation.
fn assert_refused_unchanged(q: &ReservationRequest, mut command: Command) {
    let before = budget::state(q);
    let out = command.output().unwrap();
    let text = roles::safe_text(&out);
    assert!(!out.status.success(), "must refuse: {text}");
    let receipt = budget::receipt(&out);
    assert_eq!(receipt["outcome"], "refused", "{text}");
    assert_eq!(receipt["record"], Value::Null);
    budget::assert_flags_off(&receipt);
    assert_eq!(budget::state(q), before, "refusal mutated scoped state");
}
