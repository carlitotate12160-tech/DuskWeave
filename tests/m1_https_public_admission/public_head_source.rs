//! Focused source-eligibility controls called inline by the `public_head` cases.
#![allow(dead_code)]

use crate::https_support;
use crate::lab_support;
use crate::native;
use crate::pub_fixture::{
    PUBLIC_RESOLVER, broker, db_now_ms, public_registration_json, register_campaign,
    sample_release, seed_public_qual, seed_qual,
};
use crate::public_head_fixture::{
    PUBLIC_TARGET_IPV4, PublicCampaign, admit_operator_reviewed_dns, drive_d1_select_head,
    load_mission, mission_for, setup_public_run, setup_public_run_with_dns,
};
use duskweave::Fail;
use duskweave::m1_context::https_loop::PreparedHttpsLoop;
use duskweave::m1_effect_control::authority::RestrictedWithdrawal;
use duskweave::m1_inference_profile::{
    FIXTURE_PRO_V2_PROFILE, HTTPS_LAB_RESOLVER, HTTPS_LAB_RUN_PROFILE, HTTPS_PUBLIC_RUN_PROFILE,
    LAB_RUN_PROFILE, LIVE_RUN_PROFILE, PRO_V2_PROFILE,
};
use duskweave::m1_terrain::TerrainSourceKind;
use duskweave::m1_terrain_input::{TerrainDnsRequest, parse_terrain_dns_request};
use duskweave::m1_terrain_issued::IssuedDnsReference;
use duskweave::mission::{AssetRef, CampaignId, EngagementId, OperationId, OperatorRef};
use duskweave::postgres_m1_effect::PgStopWriter;
use duskweave::postgres_m1_run::PgRunStore;
use duskweave::postgres_m1_terrain::PgTerrainStore;
use duskweave::postgres_mission::PgMissionStore;
use duskweave::postgres_terrain_view;
use duskweave::withdrawal::{WithdrawalReason, WithdrawalRequest};
use postgres::Client;
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) fn assert_positive_source_controls(
    prep: &PreparedHttpsLoop,
    pack_val: &Value,
    a: &mut Client,
    camp: &PublicCampaign,
) {
    let refs = pack_val["references"].as_array().unwrap();
    let terrain_0 = refs
        .iter()
        .find(|r| r["id"] == "terrain_0")
        .expect("terrain_0 ref");
    assert_eq!(terrain_0["source"], "operator_reviewed_dns");
    let endpoint_0 = refs
        .iter()
        .find(|r| r["id"] == "endpoint_0")
        .expect("endpoint_0 ref");
    assert_eq!(endpoint_0["source"], "issued_endpoint_binding");
    assert_eq!(endpoint_0["entity"], terrain_0["entity"]);
    assert!(!prep.prepared.terrain_dependencies().is_empty());
    assert!(
        prep.prepared
            .terrain_dependencies()
            .iter()
            .all(|d| d.source_kind == TerrainSourceKind::OperatorReviewedDns)
    );

    let mut ms = PgMissionStore::new(native::client("DW_TEST_DATABASE_URL"));
    let mission = load_mission(&mut ms, camp.e, camp.c);
    let asset = camp.req.context.candidates[0].asset_ref;
    let typed = postgres_terrain_view::read(&mut broker(), &mission, &[asset], None)
        .expect("typed read accepts operator_reviewed_dns under public tuple");
    assert_eq!(typed.claims.len(), 1);
    assert_eq!(
        typed.claims[0].source_kind,
        TerrainSourceKind::OperatorReviewedDns
    );
    let row = a
        .query_one(
            "SELECT (SELECT source_kind FROM terrain.observations WHERE engagement_id=$1 AND campaign_id=$2), \
                    (SELECT count(*) FROM execution.live_dns_results WHERE run_id=$3), \
                    (SELECT count(*) FROM execution.fixture_dns_results WHERE run_id=$3)",
            &[&camp.e, &camp.c, &camp.run_id],
        )
        .unwrap();
    assert_eq!(
        (
            row.get::<_, String>(0).as_str(),
            row.get::<_, i64>(1),
            row.get::<_, i64>(2)
        ),
        ("operator_reviewed_dns", 0, 0)
    );
}

fn assert_sql_view_rejects_operator_dns(a: &mut Client, reg: &Value, label: &str) {
    let now_s = db_now_ms(a) / 1000;
    let (_, _, mission) = mission_for(reg);
    let _ = admit_operator_reviewed_dns(reg, "198.51.100.10", 120, now_s - 5, 0, true);
    let asset = AssetRef(Uuid::parse_str(reg["included_assets"][0].as_str().unwrap()).unwrap());
    let err = postgres_terrain_view::read(&mut broker(), &mission, &[asset], None)
        .expect_err(&format!("{label}: operator_reviewed_dns must be rejected"));
    assert_eq!(err, Fail::State("incompatible_lineage"), "{label}");
}

fn assert_fixture_sub_integrity_rejected_in_public(a: &mut Client) {
    let now = db_now_ms(a);
    let (e, c, qref, rel) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        sample_release(),
    );
    seed_public_qual(a, qref, &rel);
    let reg = public_registration_json(e, c, qref, &rel, now / 1000);
    let (_, _, mission) = mission_for(&reg);
    let (_, dns_req) =
        admit_operator_reviewed_dns(&reg, PUBLIC_TARGET_IPV4, 120, now / 1000 - 5, 0, true);
    a.execute(
        "UPDATE terrain.observations SET source_kind='fixture_dns_acquisition', \
         payload=jsonb_set(payload,'{source_kind}','\"fixture_dns_acquisition\"'::jsonb) \
         WHERE engagement_id=$1 AND campaign_id=$2",
        &[&e, &c],
    )
    .unwrap();
    let asset = AssetRef(Uuid::parse_str(dns_req["asset_ref"].as_str().unwrap()).unwrap());
    let err = postgres_terrain_view::read(&mut broker(), &mission, &[asset], None).expect_err(
        "integrity check: public mode must reject tampered fixture_dns_acquisition row",
    );
    assert_eq!(err, Fail::State("incompatible_lineage"));
}

fn assert_controlled_fixture_intake_and_public_rejection(a: &mut Client) {
    // Positive path: genuine controlled-fixture result -> owner intake -> SQL/typed-view.
    let (_srv, reqs) = https_support::start_server(https_support::principal_witness_proposal);
    let q = https_support::registered_with(0xf403, |_| {});
    let (ok, receipt) = https_support::run_cli(&q);
    assert!(ok, "controlled-fixture CLI failed: {receipt}");
    assert_eq!(
        (&receipt["status"], reqs.lock().unwrap().len()),
        (&json!("completed"), 4)
    );
    let m = &q["context"]["mission"];
    let fe = Uuid::parse_str(m["engagement_id"].as_str().unwrap()).unwrap();
    let fc = Uuid::parse_str(m["campaign_id"].as_str().unwrap()).unwrap();
    let row = a
        .query_one(
            "SELECT o.source_kind, fr.result FROM terrain.observations o \
             JOIN execution.fixture_dns_results fr ON fr.result=o.correlation_id \
             WHERE o.engagement_id=$1 AND o.campaign_id=$2",
            &[&fe, &fc],
        )
        .unwrap();
    assert_eq!(row.get::<_, String>(0), "fixture_dns_acquisition");
    let iref = IssuedDnsReference::controlled_fixture(
        EngagementId(fe),
        CampaignId(fc),
        row.get(1),
        https_support::RUN_PROFILE,
    )
    .unwrap();
    let mut ms = PgMissionStore::new(native::client("DW_TEST_DATABASE_URL"));
    let mut ts = PgTerrainStore::new(native::client("DW_TERRAIN_DATABASE_URL"));
    assert!(ts.record_issued(&mut ms, &iref).unwrap().is_ok());
    let fm = load_mission(&mut ms, fe, fc);
    let fa = AssetRef(Uuid::parse_str(q["seed_names"][0]["asset_ref"].as_str().unwrap()).unwrap());
    let typed = postgres_terrain_view::read(&mut broker(), &fm, &[fa], None).unwrap();
    assert_eq!(
        typed.claims[0].source_kind,
        TerrainSourceKind::FixtureDnsAcquisition
    );

    // Negative path: public campaign rejects fixture_dns_acquisition intake with 0 owner rows.
    let (now, rel) = (db_now_ms(a), sample_release());
    let [pe, pc, pq] = [(); 3].map(|_| Uuid::new_v4());
    seed_public_qual(a, pq, &rel);
    let reg = public_registration_json(pe, pc, pq, &rel, now / 1000);
    register_campaign(&reg).unwrap();
    let pub_fx = json!({
        "version": "m1_terrain_dns_issued_observation_v1", "engagement_id": pe, "campaign_id": pc,
        "operator_ref": reg["operator_ref"], "expected_mission_revision": 1, "goal_ref": reg["goal_ref"],
        "exercise_mode": "blind", "correlation_id": Uuid::new_v4(), "source_kind": "fixture_dns_acquisition",
        "vantage_ref": reg["m1_permission"]["vantage_ref"], "resolver_ipv4": reg["m1_permission"]["resolver_ipv4"],
        "subject_name": reg["m1_permission"]["contact_rules"][0]["rule"]["exact"],
        "asset_ref": reg["included_assets"][0], "expected_claim_revision": 0, "perceived_at": now / 1000 - 5,
        "uncertainty_seconds": 0, "transport": "udp", "qtype": "A", "qclass": "IN", "rcode": "noerror",
        "truncated": false, "completeness": "complete", "limitations": ["single_vantage_only"],
        "answers": [{"ipv4": PUBLIC_TARGET_IPV4, "ttl_seconds": 120}]
    });
    assert_eq!(
        parse_terrain_dns_request(&serde_json::to_vec(&pub_fx).unwrap()).unwrap_err(),
        Fail::Input("issued_source_requires_owner_reference")
    );
    let raw_fx: TerrainDnsRequest = serde_json::from_value(pub_fx).unwrap();
    assert_eq!(
        ts.record_dns(&mut ms, &raw_fx, OperationId(Uuid::new_v4()))
            .unwrap_err(),
        Fail::State("terrain_accept_refused")
    );
    let (e_pub, c_pub) = (EngagementId(pe), CampaignId(pc));
    let fx_res: Uuid = row.get(1);
    let r_pub =
        IssuedDnsReference::controlled_fixture(e_pub, c_pub, fx_res, HTTPS_PUBLIC_RUN_PROFILE);
    assert_eq!(
        r_pub.err(),
        Some(Fail::Input("invalid_issued_source_reference"))
    );
    let bad =
        IssuedDnsReference::controlled_fixture(e_pub, c_pub, fx_res, https_support::RUN_PROFILE)
            .unwrap();
    assert_eq!(
        ts.record_issued(&mut ms, &bad).unwrap_err(),
        Fail::State("issued_result_unavailable")
    );
    let owner_rows: i64 = a
        .query_one(
            "SELECT (SELECT count(*) FROM terrain.observations WHERE engagement_id=$1 AND campaign_id=$2) \
                  + (SELECT count(*) FROM terrain.current_claims WHERE engagement_id=$1 AND campaign_id=$2) \
                  + (SELECT count(*) FROM terrain.outbox WHERE engagement_id=$1 AND campaign_id=$2)",
            &[&pe, &pc],
        )
        .unwrap()
        .get(0);
    assert_eq!(owner_rows, 0);
}

fn assert_legacy_and_lab_lanes_reject_operator_dns(a: &mut Client) {
    let now = db_now_ms(a);
    let rel = sample_release();
    let mut seed = |profile, kind, resolver| {
        let q = Uuid::new_v4();
        seed_qual(
            a,
            q,
            profile,
            kind,
            resolver,
            &rel,
            (now - 60_000, now + 3_600_000),
        )
        .unwrap();
        q
    };
    let lab_reg =
        |q| lab_support::lab_registration_json(Uuid::new_v4(), Uuid::new_v4(), q, &rel, now / 1000);
    // 1. HTTPS LAB rejects operator_reviewed_dns.
    let q_hlab = seed(HTTPS_LAB_RUN_PROFILE, "HTTPS_LOOP_LAB", HTTPS_LAB_RESOLVER);
    let q_dns_live = seed(LIVE_RUN_PROFILE, "LIVE", PUBLIC_RESOLVER);
    let q_dns_lab = seed(LAB_RUN_PROFILE, "LAB", HTTPS_LAB_RESOLVER);
    assert_sql_view_rejects_operator_dns(a, &lab_reg(q_hlab), "https_lab");

    // 2. HTTPS controlled fixture rejects operator_reviewed_dns.
    let mut reg_fx = lab_reg(q_hlab);
    let ip_fx = reg_fx["m1_inference_permission"].as_object_mut().unwrap();
    ip_fx.insert("version".into(), json!("m1_https_loop_v1"));
    ip_fx.insert("run_profile".into(), json!("m1_https_loop_v1"));
    ip_fx.insert("execution_mode".into(), json!("controlled_fixture"));
    ip_fx.insert("profile".into(), json!(FIXTURE_PRO_V2_PROFILE));
    ip_fx.insert(
        "recipient".into(),
        json!("http://127.0.0.1:18083/responses"),
    );
    ip_fx.remove("live_binding");
    assert_sql_view_rejects_operator_dns(a, &reg_fx, "https_fixture");

    // 3. Legacy live DNS and legacy LAB DNS reject operator_reviewed_dns.
    let mut reg_dns_live =
        public_registration_json(Uuid::new_v4(), Uuid::new_v4(), q_dns_live, &rel, now / 1000);
    reg_dns_live["m1_inference_permission"]["version"] = json!("m1_inference_permission_v6");
    reg_dns_live["m1_inference_permission"]["run_profile"] = json!(LIVE_RUN_PROFILE);
    assert_sql_view_rejects_operator_dns(a, &reg_dns_live, "legacy_live_dns");

    let mut reg_dns_lab = lab_reg(q_dns_lab);
    let ip = &mut reg_dns_lab["m1_inference_permission"];
    ip["version"] = json!("m1_inference_permission_v6");
    ip["run_profile"] = json!(LAB_RUN_PROFILE);
    ip["profile"] = json!("fixture-genai-responses-v1");
    ip["recipient"] = json!("http://127.0.0.1:18083/responses");
    ip["operation_limits"]["output_tokens_per_call"] = json!(4096);
    ip["operation_limits"]["decision_wall_time_ms"] = json!(129000);
    ip["operation_limits"]["per_call_wall_time_ms"] = json!(62000);
    ip["operation_limits"]["soft_completion_ms"] = json!(60000);
    ip["operation_limits"]["shared_wall_time_ms"] = json!(124000);
    ip["operation_limits"]["phase_wall_time_ms"] = json!(134000);
    assert_sql_view_rejects_operator_dns(a, &reg_dns_lab, "legacy_lab_dns");
    assert_ne!(FIXTURE_PRO_V2_PROFILE, PRO_V2_PROFILE);
}

fn assert_reserve_refused_without_session(
    a: &mut Client,
    run_id: Uuid,
    allowed_errs: &[&str],
) -> String {
    let err = broker()
        .query_one(
            "SELECT execution.live_https_loop_head_reserve($1,1)",
            &[&run_id],
        )
        .expect_err("expected reserve refusal");
    let msg = err
        .as_db_error()
        .expect("PostgreSQL error")
        .message()
        .to_string();
    assert!(
        allowed_errs.contains(&msg.as_str()),
        "expected {allowed_errs:?}, got {msg}"
    );
    let count: i64 = a
        .query_one(
            "SELECT count(*) FROM execution.live_effect_sessions WHERE run_id=$1",
            &[&run_id],
        )
        .unwrap()
        .get(0);
    assert_eq!(count, 0);
    msg
}

fn setup_reserve_premise_case(
    a: &mut Client,
    ttl_seconds: i64,
    commit_history: bool,
    mutate_after_d1: impl FnOnce(&mut Client, &mut PgRunStore, &PublicCampaign, OperationId, Value),
) -> String {
    let (camp, mut runs, dns_op, dns_json) =
        setup_public_run_with_dns(a, ttl_seconds, commit_history);
    let _ = drive_d1_select_head(a, &camp, &mut runs);
    mutate_after_d1(a, &mut runs, &camp, dns_op, dns_json);
    let msg = assert_reserve_refused_without_session(a, camp.run_id, &["live_premise_ineligible"]);
    let _ = runs.stop(camp.run_id);
    msg
}

pub(crate) fn assert_negative_source_controls(a: &mut Client) {
    assert_fixture_sub_integrity_rejected_in_public(a);
    assert_controlled_fixture_intake_and_public_rejection(a);
    assert_legacy_and_lab_lanes_reject_operator_dns(a);

    // History-pending operator premise (no trajectory.terrain_history accepted row).
    assert_eq!(
        setup_reserve_premise_case(a, 120, false, |_, _, _, _, _| {}),
        "live_premise_ineligible"
    );
    // Revised operator premise superseding rev 1 -> rev 2.
    assert_eq!(
        setup_reserve_premise_case(a, 120, true, |adm, _, camp, _, _| {
            let now_s = db_now_ms(adm) / 1000;
            let _ =
                admit_operator_reviewed_dns(&camp.reg, PUBLIC_TARGET_IPV4, 120, now_s - 2, 1, true);
        }),
        "live_premise_ineligible"
    );
    // Integrity conflict injected through real owner mismatch replay on the admitted op.
    assert_eq!(
        setup_reserve_premise_case(a, 120, true, |_, _, _, dns_op, mut dns_json| {
            dns_json["answers"] = json!([{"ipv4": "93.184.216.35", "ttl_seconds": 120}]);
            let req = parse_terrain_dns_request(&serde_json::to_vec(&dns_json).unwrap()).unwrap();
            let mut ms = PgMissionStore::new(native::client("DW_TEST_DATABASE_URL"));
            let mut ts = PgTerrainStore::new(native::client("DW_TERRAIN_DATABASE_URL"));
            assert!(ts.record_dns(&mut ms, &req, dns_op).is_err());
        }),
        "live_premise_ineligible"
    );
    // Expired operator premise (10s TTL, renew run lease while waiting past valid_until).
    assert_eq!(
        setup_reserve_premise_case(a, 10, true, |adm, runs, camp, _, _| {
            let until: i64 = adm
                .query_one(
                    "SELECT valid_until FROM terrain.current_claims WHERE engagement_id=$1 AND campaign_id=$2",
                    &[&camp.e, &camp.c],
                )
                .unwrap()
                .get(0);
            while (db_now_ms(adm) / 1000) <= until + 1 {
                std::thread::sleep(std::time::Duration::from_millis(400));
                runs.renew(camp.run_id).unwrap();
            }
        }),
        "live_premise_ineligible"
    );
}

fn reserve_should_refuse_any(
    a: &mut Client,
    mutate_sql: impl FnOnce(&mut Client, &PublicCampaign),
    allowed_errs: &[&str],
) {
    let (mut camp, mut runs) = setup_public_run(a, 120);
    let _ = drive_d1_select_head(a, &camp, &mut runs);
    camp.finish_lease();
    mutate_sql(a, &camp);
    assert_reserve_refused_without_session(a, camp.run_id, allowed_errs);
    let _ = runs.stop(camp.run_id);
}

pub(crate) fn assert_reserve_negative_matrix(a: &mut Client) {
    let bad_quals: [(&str, &str, &str, Option<&str>); 2] = [
        (
            HTTPS_PUBLIC_RUN_PROFILE,
            "LIVE",
            PUBLIC_RESOLVER,
            Some(&"f".repeat(64)),
        ),
        (
            "autonomous-https-genai-lab-v1",
            "HTTPS_LOOP_LAB",
            "192.0.2.53",
            None,
        ),
    ];
    for (rp, lane, resv, rel_override) in bad_quals {
        reserve_should_refuse_any(
            a,
            |adm, camp| {
                let (now, q_id) = (db_now_ms(adm), Uuid::new_v4());
                let rel = rel_override.unwrap_or(&camp.rel);
                seed_qual(
                    adm,
                    q_id,
                    rp,
                    lane,
                    resv,
                    rel,
                    (now - 60_000, now + 3_600_000),
                )
                .unwrap();
                adm.execute(
                    "UPDATE execution.autonomous_runs SET qualification_ref=$1 WHERE run_id=$2",
                    &[&q_id, &camp.run_id],
                )
                .unwrap();
            },
            &[
                "run_authority_unavailable",
                "live_qualification_unavailable",
            ],
        );
    }
    for (set_sql, expected) in [
        ("resolved_ipv4='198.51.100.10'", "live_policy_denied"),
        ("resolved_ipv4='127.0.0.1'", "live_policy_denied"),
        ("resolved_ipv4='10.0.0.1'", "live_policy_denied"),
        ("protection_state='none'", "live_effect_refused"),
    ] {
        let sql = format!(
            "UPDATE execution.https_loop_steps SET {set_sql} WHERE run_id=$1 AND step_index=1"
        );
        reserve_should_refuse_any(
            a,
            |adm, camp| {
                adm.execute(&sql, &[&camp.run_id]).unwrap();
            },
            &[expected],
        );
    }
    reserve_should_refuse_any(
        a,
        |_, camp| {
            let op_ref =
                OperatorRef(Uuid::parse_str(camp.reg["operator_ref"].as_str().unwrap()).unwrap());
            let wreq = WithdrawalRequest {
                engagement_id: EngagementId(camp.e),
                campaign_id: CampaignId(camp.c),
                operator_ref: op_ref,
                expected_mission_revision: 1,
                reason: WithdrawalReason::OperatorRequested,
            };
            let mut sw = PgStopWriter::scoped(native::client("DW_STOP_WRITER_DATABASE_URL"));
            RestrictedWithdrawal::withdraw(&mut sw, &wreq, OperationId(Uuid::new_v4()), false)
                .unwrap();
        },
        &[
            "run_not_current",
            "run_authority_unavailable",
            "live_authority_withdrawn",
        ],
    );
}
