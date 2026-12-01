//! Focused source-eligibility controls called inline by the `public_head` cases.
#![allow(dead_code)]

use crate::lab_support;
use crate::native;
use crate::pub_fixture::{
    PUBLIC_RESOLVER, broker, db_now_ms, public_registration_json, register_campaign,
    sample_release, seed_public_qual, seed_qual,
};
use crate::public_head_fixture::{
    PUBLIC_TARGET_IPV4, PublicCampaign, admit_operator_reviewed_dns, bind_public_step_input,
    drive_d1_select_head, setup_public_run,
};
use duskweave::Fail;
use duskweave::m1_context::https_loop::PreparedHttpsLoop;
use duskweave::m1_effect_control::authority::RestrictedWithdrawal;
use duskweave::m1_inference_profile::{
    FIXTURE_PRO_V2_PROFILE, HTTPS_LAB_RESOLVER, HTTPS_LAB_RUN_PROFILE, HTTPS_PUBLIC_RUN_PROFILE,
    LAB_RUN_PROFILE, LIVE_RUN_PROFILE, PRO_V2_PROFILE,
};
use duskweave::m1_run::{RunPhase, RunRequest};
use duskweave::m1_terrain::TerrainSourceKind;
use duskweave::m1_terrain_input::parse_terrain_dns_request;
use duskweave::mission::{AssetRef, CampaignId, EngagementId, OperationId, OperatorRef};
use duskweave::postgres_m1_effect::PgStopWriter;
use duskweave::postgres_m1_run::PgRunStore;
use duskweave::postgres_m1_terrain::PgTerrainStore;
use duskweave::postgres_mission::PgMissionStore;
use duskweave::postgres_terrain_view;
use duskweave::registration::MissionStore;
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
    let view = ms
        .mission_view(EngagementId(camp.e), CampaignId(camp.c))
        .unwrap()
        .unwrap();
    let mission = ms
        .outbox_event(EngagementId(camp.e), CampaignId(camp.c), view.operation_id)
        .unwrap()
        .unwrap();
    let asset = camp.req.context.candidates[0].asset_ref;
    let typed = postgres_terrain_view::read(&mut broker(), &mission, &[asset], None)
        .expect("typed read accepts operator_reviewed_dns under public tuple");
    assert_eq!(typed.claims.len(), 1);
    assert_eq!(
        typed.claims[0].source_kind,
        TerrainSourceKind::OperatorReviewedDns
    );

    let obs_src: String = a
        .query_one(
            "SELECT source_kind FROM terrain.observations WHERE engagement_id=$1 AND campaign_id=$2",
            &[&camp.e, &camp.c],
        )
        .unwrap()
        .get(0);
    assert_eq!(obs_src, "operator_reviewed_dns");
    let dns_res_count: i64 = a
        .query_one(
            "SELECT count(*) FROM execution.live_dns_results WHERE run_id=$1",
            &[&camp.run_id],
        )
        .unwrap()
        .get(0);
    let fx_dns_count: i64 = a
        .query_one(
            "SELECT count(*) FROM execution.fixture_dns_results WHERE run_id=$1",
            &[&camp.run_id],
        )
        .unwrap()
        .get(0);
    assert_eq!((dns_res_count, fx_dns_count), (0, 0));
}

fn mission_for(a: &mut Client, reg: &Value) -> (Uuid, Uuid, duskweave::mission::MissionRegistered) {
    let e = Uuid::parse_str(reg["engagement_id"].as_str().unwrap()).unwrap();
    let c = Uuid::parse_str(reg["campaign_id"].as_str().unwrap()).unwrap();
    register_campaign(reg).unwrap();
    let _ = a;
    let mut ms = PgMissionStore::new(native::client("DW_TEST_DATABASE_URL"));
    let mv = ms
        .mission_view(EngagementId(e), CampaignId(c))
        .unwrap()
        .unwrap();
    let m = ms
        .outbox_event(EngagementId(e), CampaignId(c), mv.operation_id)
        .unwrap()
        .unwrap();
    (e, c, m)
}

fn assert_sql_view_rejects_operator_dns(a: &mut Client, reg: &Value, label: &str) {
    let now_s = db_now_ms(a) / 1000;
    let (e, c, mission) = mission_for(a, reg);
    let _ = admit_operator_reviewed_dns(reg, "198.51.100.10", 120, now_s - 5, 0, true);
    let asset = AssetRef(Uuid::parse_str(reg["included_assets"][0].as_str().unwrap()).unwrap());
    let err = postgres_terrain_view::read(&mut broker(), &mission, &[asset], None)
        .expect_err(&format!("{label}: operator_reviewed_dns must be rejected"));
    assert_eq!(err, Fail::State("incompatible_lineage"), "{label}");
    let _ = (e, c);
}

fn assert_fixture_sub_rejected_in_public(a: &mut Client) {
    let now = db_now_ms(a);
    let (e, c, qref, rel) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        sample_release(),
    );
    seed_public_qual(a, qref, &rel);
    let reg = public_registration_json(e, c, qref, &rel, now / 1000);
    let (_, _, mission) = mission_for(a, &reg);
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
    let err = postgres_terrain_view::read(&mut broker(), &mission, &[asset], None)
        .expect_err("public mode must reject fixture_dns_acquisition");
    assert_eq!(err, Fail::State("incompatible_lineage"));
}

fn assert_legacy_and_lab_lanes_reject_operator_dns(a: &mut Client) {
    let now = db_now_ms(a);
    let rel = sample_release();
    // 1. HTTPS LAB rejects operator_reviewed_dns.
    let q_hlab = Uuid::new_v4();
    seed_qual(
        a,
        q_hlab,
        HTTPS_LAB_RUN_PROFILE,
        "HTTPS_LOOP_LAB",
        HTTPS_LAB_RESOLVER,
        &rel,
        (now - 60_000, now + 3_600_000),
    )
    .unwrap();
    let reg_hlab = lab_support::lab_registration_json(
        Uuid::new_v4(),
        Uuid::new_v4(),
        q_hlab,
        &rel,
        now / 1000,
    );
    assert_sql_view_rejects_operator_dns(a, &reg_hlab, "https_lab");

    // 2. HTTPS controlled fixture rejects operator_reviewed_dns.
    let mut reg_fx = lab_support::lab_registration_json(
        Uuid::new_v4(),
        Uuid::new_v4(),
        q_hlab,
        &rel,
        now / 1000,
    );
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
    let q_dns_live = Uuid::new_v4();
    seed_qual(
        a,
        q_dns_live,
        LIVE_RUN_PROFILE,
        "LIVE",
        PUBLIC_RESOLVER,
        &rel,
        (now - 60_000, now + 3_600_000),
    )
    .unwrap();
    let mut reg_dns_live =
        public_registration_json(Uuid::new_v4(), Uuid::new_v4(), q_dns_live, &rel, now / 1000);
    reg_dns_live["m1_inference_permission"]["version"] = json!("m1_inference_permission_v6");
    reg_dns_live["m1_inference_permission"]["run_profile"] = json!(LIVE_RUN_PROFILE);
    assert_sql_view_rejects_operator_dns(a, &reg_dns_live, "legacy_live_dns");

    let q_dns_lab = Uuid::new_v4();
    seed_qual(
        a,
        q_dns_lab,
        LAB_RUN_PROFILE,
        "LAB",
        HTTPS_LAB_RESOLVER,
        &rel,
        (now - 60_000, now + 3_600_000),
    )
    .unwrap();
    let mut reg_dns_lab = lab_support::lab_registration_json(
        Uuid::new_v4(),
        Uuid::new_v4(),
        q_dns_lab,
        &rel,
        now / 1000,
    );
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

fn setup_reserve_premise_case(
    a: &mut Client,
    ttl_seconds: i64,
    commit_history: bool,
    mutate_after_d1: impl FnOnce(&mut Client, &mut PgRunStore, &PublicCampaign, OperationId, Value),
) -> String {
    let (e, c, run_id, qref) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let rel = sample_release();
    seed_public_qual(a, qref, &rel);
    let now_ms = db_now_ms(a);
    let reg = public_registration_json(e, c, qref, &rel, now_ms / 1000);
    register_campaign(&reg).unwrap();
    let (dns_op, dns_json) = admit_operator_reviewed_dns(
        &reg,
        PUBLIC_TARGET_IPV4,
        ttl_seconds,
        (now_ms / 1000) - 5,
        0,
        commit_history,
    );
    let req_v =
        crate::pub_fixture::public_run_request_json(&reg, run_id, qref, &rel, now_ms + 600_000);
    let req = RunRequest::parse(&serde_json::to_vec(&req_v).unwrap()).unwrap();
    let mut runs = PgRunStore::new(broker());
    assert!(runs.start(&req, &rel).unwrap());
    let rec = runs.inspect(run_id).unwrap();
    let camp = PublicCampaign {
        e,
        c,
        run_id,
        qref,
        rel,
        now_ms,
        reg,
        req,
        rec,
    };
    let _ = drive_d1_select_head(a, &camp, &mut runs);
    mutate_after_d1(a, &mut runs, &camp, dns_op, dns_json);
    let err = broker()
        .query_one(
            "SELECT execution.live_https_loop_head_reserve($1,1)",
            &[&run_id],
        )
        .expect_err("ineligible operator premise must fail reserve");
    let count: i64 = a
        .query_one(
            "SELECT count(*) FROM execution.live_effect_sessions WHERE run_id=$1",
            &[&run_id],
        )
        .unwrap()
        .get(0);
    assert_eq!(count, 0);
    let _ = runs.stop(run_id);
    let _ = RunPhase::AcquisitionOne;
    let _ = bind_public_step_input;
    err.as_db_error().unwrap().message().to_string()
}

pub(crate) fn assert_negative_source_controls(a: &mut Client) {
    assert_fixture_sub_rejected_in_public(a);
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
    let (camp, mut runs) = setup_public_run(a, 120);
    let _ = drive_d1_select_head(a, &camp, &mut runs);
    mutate_sql(a, &camp);
    let err = broker()
        .query_one(
            "SELECT execution.live_https_loop_head_reserve($1,1)",
            &[&camp.run_id],
        )
        .expect_err("expected reserve refusal");
    let db = err.as_db_error().expect("expected PostgreSQL error");
    assert!(
        allowed_errs.contains(&db.message()),
        "expected {allowed_errs:?}, got {}",
        db.message()
    );
    let count: i64 = a
        .query_one(
            "SELECT count(*) FROM execution.live_effect_sessions WHERE run_id=$1",
            &[&camp.run_id],
        )
        .unwrap()
        .get(0);
    assert_eq!(count, 0);
    let _ = runs.stop(camp.run_id);
}

pub(crate) fn assert_reserve_negative_matrix(a: &mut Client) {
    let bad_quals = [
        (
            HTTPS_PUBLIC_RUN_PROFILE,
            "LIVE",
            PUBLIC_RESOLVER,
            "f".repeat(64),
        ),
        (
            "autonomous-https-genai-lab-v1",
            "HTTPS_LOOP_LAB",
            "192.0.2.53",
            String::new(),
        ),
    ];
    for (rp, lane, resv, rel_override) in bad_quals {
        reserve_should_refuse_any(
            a,
            |adm, camp| {
                let (now, q_id) = (db_now_ms(adm), Uuid::new_v4());
                let rel = if rel_override.is_empty() {
                    &camp.rel
                } else {
                    &rel_override
                };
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
    for bad_ip in ["198.51.100.10", "127.0.0.1", "10.0.0.1"] {
        reserve_should_refuse_any(
            a,
            |adm, camp| {
                adm.execute("UPDATE execution.https_loop_steps SET resolved_ipv4=$1 WHERE run_id=$2 AND step_index=1", &[&bad_ip, &camp.run_id]).unwrap();
            },
            &["live_policy_denied"],
        );
    }
    reserve_should_refuse_any(
        a,
        |adm, camp| {
            adm.execute("UPDATE execution.https_loop_steps SET protection_state='none' WHERE run_id=$1 AND step_index=1", &[&camp.run_id]).unwrap();
        },
        &["live_effect_refused"],
    );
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
