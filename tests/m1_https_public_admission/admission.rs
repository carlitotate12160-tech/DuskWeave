//! Public HTTPS tuple admission, negative controls, and zero-effect closure checks.
use crate::native;
use crate::pub_fixture::{
    PUBLIC_RESOLVER, SPECIAL_RESOLVERS, broker, db_now_ms, ensure_0039_then_0040,
    public_context_pack_json, public_registration_json, public_run_request_json, register_campaign,
    sample_release, seed_public_qual, seed_qual, uid,
};
use duskweave::input::parse_register;
use duskweave::m1_https::VERSION_HTTPS_LOOP;
use duskweave::m1_inference_permission::LiveBinding;
use duskweave::m1_inference_profile::{
    FIXTURE_PRO_V2_PROFILE, HTTPS_LAB_RESOLVER, HTTPS_LAB_RUN_PROFILE, HTTPS_PUBLIC_RUN_PROFILE,
    LIVE_RUN_PROFILE, PRO_V2_PROFILE, live_binding, resolver_binding, sdk_versions,
};
use duskweave::m1_reasoning::inference_intent;
use duskweave::m1_run::{RunPhase, RunRequest};
use duskweave::postgres_m1_run::PgRunStore;
use postgres::Client;
use serde_json::{Value, json};
use uuid::Uuid;

type MutCase = (&'static str, fn(&mut Value));

fn reg_ok(v: &Value) -> bool {
    parse_register(&serde_json::to_vec(v).unwrap()).is_ok()
}

fn run_ok(v: &Value) -> bool {
    RunRequest::parse(&serde_json::to_vec(v).unwrap()).is_ok()
}

fn pack_ok(v: &Value) -> bool {
    inference_intent::preflight(&serde_json::to_vec(v).unwrap(), 8192, 16384).is_ok()
}

fn sql_matches(c: &mut Client, p: &Value) -> bool {
    c.query_one("SELECT execution.inference_profile_matches($1)", &[p])
        .unwrap()
        .get(0)
}

#[test]
fn public_https_exact_tuple_admitted_at_rust_boundaries() {
    let versions = sdk_versions(HTTPS_PUBLIC_RUN_PROFILE).expect("public sdk_versions");
    assert_eq!(versions.permission, VERSION_HTTPS_LOOP);
    assert_eq!(versions.run, VERSION_HTTPS_LOOP);
    assert_eq!(versions.pack, VERSION_HTTPS_LOOP);
    assert_eq!(versions.qualification_purpose, Some("LIVE"));
    assert!(resolver_binding(HTTPS_PUBLIC_RUN_PROFILE, PUBLIC_RESOLVER));
    assert!(live_binding(
        HTTPS_PUBLIC_RUN_PROFILE,
        "live",
        PRO_V2_PROFILE
    ));
    assert!(!live_binding(
        HTTPS_PUBLIC_RUN_PROFILE,
        "live",
        FIXTURE_PRO_V2_PROFILE
    ));
    assert!(!live_binding(
        HTTPS_PUBLIC_RUN_PROFILE,
        "controlled_fixture",
        PRO_V2_PROFILE
    ));

    let (eng, cmp, qref, rel) = (uid(0xa101), uid(0xa102), uid(0xa103), sample_release());
    LiveBinding {
        qualification_ref: qref,
        release_sha256: rel.clone(),
        resolver_ipv4: PUBLIC_RESOLVER.into(),
    }
    .validate_for(HTTPS_PUBLIC_RUN_PROFILE)
    .unwrap();

    let reg = public_registration_json(eng, cmp, qref, &rel, 1_700_000_060);
    assert!(reg_ok(&reg));
    let run_req = public_run_request_json(&reg, uid(0xa104), qref, &rel, 1_700_000_600_000);
    let parsed_run = RunRequest::parse(&serde_json::to_vec(&run_req).unwrap()).unwrap();
    assert!(parsed_run.live() && parsed_run.https_loop());

    let perm_id = Uuid::parse_str(
        reg["m1_inference_permission"]["permission_id"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    let pack = public_context_pack_json(eng, cmp, uid(0xa105), perm_id, qref, &rel);
    assert!(pack_ok(&pack));

    // Preserved HTTPS LAB and DNS LIVE controls remain valid.
    let lab_reg = crate::lab_support::lab_registration_json(eng, cmp, qref, &rel, 1_700_000_060);
    assert!(reg_ok(&lab_reg));
    let lab_run = crate::lab_support::lab_run_request_json(
        &lab_reg,
        uid(0xa106),
        qref,
        &rel,
        1_700_000_600_000,
    );
    assert!(run_ok(&lab_run));
    assert!(live_binding(LIVE_RUN_PROFILE, "live", PRO_V2_PROFILE));
}

#[test]
fn public_https_rust_rejects_legacy_aliases_substitutions_and_invalid_inputs() {
    let (eng, cmp, qref, rel) = (uid(0xa201), uid(0xa202), uid(0xa203), sample_release());
    let base_reg = public_registration_json(eng, cmp, qref, &rel, 1_700_000_060);
    let base_run = public_run_request_json(&base_reg, uid(0xa204), qref, &rel, 1_700_000_600_000);
    let perm_id = Uuid::parse_str(
        base_reg["m1_inference_permission"]["permission_id"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    let base_pack = public_context_pack_json(eng, cmp, uid(0xa205), perm_id, qref, &rel);

    // 1. Old v6 permission / v4 run / v4 pack aliases rejected.
    for mut reg in [
        base_reg.clone(),
        crate::lab_support::lab_registration_json(eng, cmp, qref, &rel, 1_700_000_060),
    ] {
        reg["m1_inference_permission"]["version"] = json!("m1_inference_permission_v6");
        assert!(!reg_ok(&reg));
    }
    let lab_reg = crate::lab_support::lab_registration_json(eng, cmp, qref, &rel, 1_700_000_060);
    for mut req in [
        base_run.clone(),
        crate::lab_support::lab_run_request_json(
            &lab_reg,
            uid(0xa206),
            qref,
            &rel,
            1_700_000_600_000,
        ),
    ] {
        req["version"] = json!("m1_autonomous_run_request_v4");
        assert!(!run_ok(&req));
    }
    let mut pack_v4 = base_pack.clone();
    pack_v4["version"] = json!("m1_context_pack_autonomous_v4");
    assert!(!pack_ok(&pack_v4));

    // 2. Fixture/LAB substitution, omitted consent, nil IDs, wrong limits.
    let reg_mutations: [fn(&mut Value); 11] = [
        |r| r["m1_inference_permission"]["profile"] = json!(FIXTURE_PRO_V2_PROFILE),
        |r| r["m1_inference_permission"]["recipient"] = json!("http://127.0.0.1:18083/responses"),
        |r| r["m1_inference_permission"]["execution_mode"] = json!("controlled_fixture"),
        |r| {
            r["m1_inference_permission"]
                .as_object_mut()
                .unwrap()
                .remove("live_binding");
        },
        |r| r["m1_inference_permission"]["provider_terms_approved"] = json!(false),
        |r| r["m1_inference_permission"]["permission_id"] = json!(Uuid::nil()),
        |r| r["m1_inference_permission"]["provider_terms_ref"] = json!(Uuid::nil()),
        |r| r["m1_inference_permission"]["live_binding"]["qualification_ref"] = json!(Uuid::nil()),
        |r| r["m1_inference_permission"]["live_binding"]["release_sha256"] = json!("not-hex"),
        |r| {
            r["m1_inference_permission"]["operation_limits"]["output_tokens_per_call"] = json!(4096)
        },
        |r| {
            r["m1_inference_permission"]["field_classes"] = json!([
                "mission_question_constraints",
                "scoped_opaque_references",
                "owner_qualified_summaries",
                "admitted_operator_premises",
                "manifest_availability",
                "omissions_unknown",
                "capacity"
            ]);
        },
    ];
    for mutate in reg_mutations {
        let mut bad = base_reg.clone();
        mutate(&mut bad);
        assert!(!reg_ok(&bad));
    }
    assert_resolver_seed_and_purpose_rejections(&base_reg, &base_run, &base_pack);
}

fn assert_resolver_seed_and_purpose_rejections(
    base_reg: &Value,
    base_run: &Value,
    base_pack: &Value,
) {
    // 3. Special-use & non-canonical resolvers rejected across bindings, reg, run, pack.
    for ip in SPECIAL_RESOLVERS {
        assert!(!resolver_binding(HTTPS_PUBLIC_RUN_PROFILE, ip), "{ip}");
        let mut r = base_reg.clone();
        r["m1_inference_permission"]["live_binding"]["resolver_ipv4"] = json!(ip);
        assert!(!reg_ok(&r), "reg resolver {ip}");
        let mut q = base_run.clone();
        q["live_binding"]["resolver_ipv4"] = json!(ip);
        assert!(!run_ok(&q), "run resolver {ip}");
        let mut p = base_pack.clone();
        p["live_binding"]["resolver_ipv4"] = json!(ip);
        assert!(!pack_ok(&p), "pack resolver {ip}");
    }

    // 4. Bad run requests: bad hostnames, 2 seeds, fixture profile, nil run_id.
    for bad_host in [
        "localhost",
        "1.1.1.1",
        "UPPER.example.invalid",
        "xn--a.example.invalid",
    ] {
        let mut q = base_run.clone();
        q["seed_names"][0]["name"] = json!(bad_host);
        assert!(!run_ok(&q), "host {bad_host}");
    }
    let mut two_seeds = base_run.clone();
    let extra = Uuid::new_v4();
    two_seeds["seed_names"]
        .as_array_mut()
        .unwrap()
        .push(json!({"asset_ref": extra, "name": "two.example.invalid"}));
    two_seeds["context"]["candidates"]
        .as_array_mut()
        .unwrap()
        .push(json!({"asset_ref": extra, "priority": "low"}));
    assert!(!run_ok(&two_seeds));
    let mut bad_profile = base_run.clone();
    bad_profile["inference_profile"] = json!(FIXTURE_PRO_V2_PROFILE);
    assert!(!run_ok(&bad_profile));
    let mut nil_run = base_run.clone();
    nil_run["run_id"] = json!(Uuid::nil());
    assert!(!run_ok(&nil_run));

    // 5. Wrong/missing qualification_purpose on pack rejected.
    for bad_purp in [json!("HTTPS_LOOP_LAB"), json!("LAB"), Value::Null] {
        let mut p = base_pack.clone();
        p["qualification_purpose"] = bad_purp;
        assert!(!pack_ok(&p));
    }
    let mut missing = base_pack.clone();
    missing
        .as_object_mut()
        .unwrap()
        .remove("qualification_purpose");
    assert!(!pack_ok(&missing));
}

fn assert_qual_table_constraints(a: &mut Client, rel: &str, now: i64) {
    let win = (now - 10_000, now + 60_000);
    for (purpose, ip) in [
        ("HTTPS_LOOP_LAB", PUBLIC_RESOLVER),
        ("LAB", PUBLIC_RESOLVER),
    ] {
        assert!(
            seed_qual(
                a,
                Uuid::new_v4(),
                HTTPS_PUBLIC_RUN_PROFILE,
                purpose,
                ip,
                rel,
                win
            )
            .is_err(),
            "reject purpose {purpose}"
        );
    }
    for &bad_ip in &SPECIAL_RESOLVERS[..14] {
        assert!(
            seed_qual(
                a,
                Uuid::new_v4(),
                HTTPS_PUBLIC_RUN_PROFILE,
                "LIVE",
                bad_ip,
                rel,
                win
            )
            .is_err(),
            "reject special-use LIVE resolver {bad_ip}"
        );
    }
}

fn assert_sql_profile_matches_matrix(brk: &mut Client, qref: Uuid, rel: &str) {
    let reg = public_registration_json(Uuid::new_v4(), Uuid::new_v4(), qref, rel, 1_700_000_060);
    let ok_perm = &reg["m1_inference_permission"];
    assert!(sql_matches(brk, ok_perm));

    let cases: [MutCase; 9] = [
        ("v6_alias", |p| {
            p["version"] = json!("m1_inference_permission_v6")
        }),
        ("fixture_profile", |p| {
            p["profile"] = json!(FIXTURE_PRO_V2_PROFILE)
        }),
        ("loopback_recipient", |p| {
            p["recipient"] = json!("http://127.0.0.1:18083/responses")
        }),
        ("lab_resolver", |p| {
            p["live_binding"]["resolver_ipv4"] = json!(HTTPS_LAB_RESOLVER)
        }),
        ("rfc1918_resolver", |p| {
            p["live_binding"]["resolver_ipv4"] = json!("10.0.0.1")
        }),
        ("noncanonical_resolver", |p| {
            p["live_binding"]["resolver_ipv4"] = json!("01.1.1.1")
        }),
        ("nil_qref", |p| {
            p["live_binding"]["qualification_ref"] = json!(Uuid::nil())
        }),
        ("extra_purpose_key", |p| {
            p["qualification_purpose"] = json!("LIVE")
        }),
        ("wrong_tokens", |p| {
            p["operation_limits"]["output_tokens_per_call"] = json!(4096)
        }),
    ];
    for (label, mutate) in cases {
        let mut bad = ok_perm.clone();
        mutate(&mut bad);
        assert!(!sql_matches(brk, &bad), "SQL must reject {label}");
    }
}

fn assert_zero_effect_closure(a: &mut Client, brk: &mut Client, run_id: Uuid, e: Uuid, c: Uuid) {
    for (label, sql) in [
        (
            "live_dns",
            "SELECT execution.live_https_loop_dns_reserve($1, 1, 'dns')",
        ),
        (
            "live_head",
            "SELECT execution.live_https_loop_head_reserve($1, 1)",
        ),
        ("legacy_live", "SELECT execution.live_effect_reserve($1)"),
    ] {
        let err = brk.query_one(sql, &[&run_id]).unwrap_err();
        assert_eq!(
            err.as_db_error().unwrap().message(),
            "live_effect_refused",
            "{label} must remain refused for public runs"
        );
    }
    for tbl in [
        "execution.live_effect_sessions",
        "execution.live_dns_results",
        "execution.live_https_results",
    ] {
        let count: i64 = a
            .query_one(
                &format!("SELECT count(*) FROM {tbl} WHERE run_id=$1"),
                &[&run_id],
            )
            .unwrap()
            .get(0);
        assert_eq!(count, 0, "zero rows in {tbl}");
    }
    let sess_ec: i64 = a
        .query_one(
            "SELECT count(*) FROM execution.live_effect_sessions WHERE e=$1 AND c=$2",
            &[&e, &c],
        )
        .unwrap()
        .get(0);
    assert_eq!(sess_ec, 0);
}

fn assert_run_start_err(brk: &mut Client, req: &Value, rel: &str, label: &str) {
    assert!(
        brk.query_one("SELECT execution.run_start($1,$2)", &[req, &rel])
            .is_err(),
        "run_start must reject {label}"
    );
}

#[ignore]
#[test]
fn native_public_tuple_and_qualification_rejections() {
    let _guard = native::qualified_existing_db();
    let mut a = native::admin();
    ensure_0039_then_0040(&mut a);
    let mut brk = broker();
    let rel = sample_release();
    let now = db_now_ms(&mut a);

    assert_qual_table_constraints(&mut a, &rel, now);
    let qref_ok = Uuid::new_v4();
    seed_public_qual(&mut a, qref_ok, &rel);
    assert_sql_profile_matches_matrix(&mut brk, qref_ok, &rel);

    // Positive public run_start + zero-effect closure.
    let (e, c, run_id) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let reg = public_registration_json(e, c, qref_ok, &rel, now / 1000);
    register_campaign(&reg).unwrap();
    let req_v = public_run_request_json(&reg, run_id, qref_ok, &rel, now + 600_000);
    let req = RunRequest::parse(&serde_json::to_vec(&req_v).unwrap()).unwrap();
    let mut runs = PgRunStore::new(broker());
    assert!(runs.start(&req, &rel).unwrap());
    let summary = runs.summary(run_id).unwrap();
    assert_eq!(summary["live_qualified"], json!(true));
    assert_eq!(summary["run_profile"], json!(HTTPS_PUBLIC_RUN_PROFILE));
    assert_eq!(summary["execution_mode"], json!("live"));
    assert_zero_effect_closure(&mut a, &mut brk, run_id, e, c);

    // Negative run_start matrix: missing qual, LAB qual, expired qual, wrong release/resolver/fields.
    let qref_missing = Uuid::new_v4();
    let qref_lab = Uuid::new_v4();
    seed_qual(
        &mut a,
        qref_lab,
        HTTPS_LAB_RUN_PROFILE,
        "HTTPS_LOOP_LAB",
        HTTPS_LAB_RESOLVER,
        &rel,
        (now - 10_000, now + 600_000),
    )
    .unwrap();
    let qref_exp = Uuid::new_v4();
    seed_qual(
        &mut a,
        qref_exp,
        HTTPS_PUBLIC_RUN_PROFILE,
        "LIVE",
        PUBLIC_RESOLVER,
        &rel,
        (10, 20),
    )
    .unwrap();
    for (label, qref) in [
        ("missing_qual", qref_missing),
        ("lab_qual", qref_lab),
        ("expired_qual", qref_exp),
    ] {
        let r = public_registration_json(Uuid::new_v4(), Uuid::new_v4(), qref, &rel, now / 1000);
        register_campaign(&r).unwrap();
        let q = public_run_request_json(&r, Uuid::new_v4(), qref, &rel, now + 600_000);
        assert_run_start_err(&mut brk, &q, &rel, label);
    }

    let mut reg_bad_mp =
        public_registration_json(Uuid::new_v4(), Uuid::new_v4(), qref_ok, &rel, now / 1000);
    reg_bad_mp["m1_permission"]["resolver_ipv4"] = json!("8.8.8.8");
    register_campaign(&reg_bad_mp).unwrap();
    let req_bad_mp =
        public_run_request_json(&reg_bad_mp, Uuid::new_v4(), qref_ok, &rel, now + 600_000);
    assert_run_start_err(&mut brk, &req_bad_mp, &rel, "mismatched_m1_perm_resolver");

    // Mutate requests against a valid registered campaign using qref_ok.
    let reg_neg =
        public_registration_json(Uuid::new_v4(), Uuid::new_v4(), qref_ok, &rel, now / 1000);
    register_campaign(&reg_neg).unwrap();
    let base_neg = public_run_request_json(&reg_neg, Uuid::new_v4(), qref_ok, &rel, now + 600_000);
    assert_run_start_err(&mut brk, &base_neg, &"c".repeat(64), "wrong_release");
    let bad_reqs: [MutCase; 4] = [
        ("v4_alias", |q| {
            q["version"] = json!("m1_autonomous_run_request_v4")
        }),
        ("fixture_profile", |q| {
            q["inference_profile"] = json!(FIXTURE_PRO_V2_PROFILE)
        }),
        ("localhost_seed", |q| {
            q["seed_names"][0]["name"] = json!("localhost")
        }),
        ("loopback_resolver", |q| {
            q["live_binding"]["resolver_ipv4"] = json!("127.0.0.1")
        }),
    ];
    for (label, mutate) in bad_reqs {
        let mut q = base_neg.clone();
        q["run_id"] = json!(Uuid::new_v4());
        mutate(&mut q);
        assert_run_start_err(&mut brk, &q, &rel, label);
    }

    // Expiring active run's qualification blocks run_current and inference_window_ms.
    let d1 = runs.https_step(run_id, 1).unwrap().decision_id;
    runs.start_phase(run_id, RunPhase::DecisionOne).unwrap();
    runs.claim_phase(run_id, RunPhase::DecisionOne, &rel)
        .unwrap();
    a.execute(
        "UPDATE execution.live_qualifications SET valid_until_ms = valid_from_ms + 1 WHERE qualification_ref = $1",
        &[&qref_ok],
    )
    .unwrap();
    assert!(
        brk.query_one("SELECT execution.run_current($1)", &[&run_id])
            .is_err()
    );
    assert!(
        brk.query_one(
            "SELECT execution.inference_window_ms($1,$2,$3)",
            &[&e, &c, &d1]
        )
        .is_err()
    );
    let _ = runs.stop(run_id);
}
