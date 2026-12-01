//! Public HTTPS tuple admission, negative controls, and zero-effect closure checks.
use crate::lab_support::{lab_registration_json, lab_run_request_json};
use crate::native;
use crate::pub_fixture::{
    ADJACENT_GLOBAL_RESOLVERS, NONCANONICAL_RESOLVERS, PUBLIC_RESOLVER,
    SPECIAL_CANONICAL_RESOLVERS, assert_db_check, assert_db_raise, bind_public_d1_input, broker,
    db_now_ms, ensure_0039_then_0040, public_context_pack_json, public_registration_json,
    public_run_request_json, register_campaign, sample_release, seed_public_qual, seed_qual, uid,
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
const Q_START: &str = "SELECT execution.run_start($1,$2)";
const Q_CURR: &str = "SELECT execution.run_current($1)";
const Q_WIN: &str = "SELECT execution.inference_window_ms($1,$2,$3)";
const E_REQ: &str = "run_request_refused";
const E_AUTH: &str = "run_authority_unavailable";
const FIX_URL: &str = "http://127.0.0.1:18083/responses";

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

fn all_bad_resolvers() -> impl Iterator<Item = &'static str> {
    SPECIAL_CANONICAL_RESOLVERS
        .split_whitespace()
        .chain(NONCANONICAL_RESOLVERS.split_whitespace())
}

fn count_rows(a: &mut Client, tbl: &str, col: &str, id: Uuid) -> i64 {
    let sql = format!("SELECT count(*) FROM {tbl} WHERE {col}=$1");
    a.query_one(&sql, &[&id]).unwrap().get(0)
}

fn reg_and_req(qref: Uuid, rel: &str, now: i64) -> (Uuid, Uuid, Uuid, Value) {
    let [e, c, run_id] = [(); 3].map(|_| Uuid::new_v4());
    let reg = public_registration_json(e, c, qref, rel, now / 1000);
    register_campaign(&reg).unwrap();
    let req = public_run_request_json(&reg, run_id, qref, rel, now + 600_000);
    (e, c, run_id, req)
}

fn ref_start(brk: &mut Client, q: &Value, rel: &str, msg: &str, lbl: &str) {
    let err = brk.query_one(Q_START, &[q, &rel]).expect_err(lbl);
    assert_db_raise(err, msg, lbl);
}

#[test]
fn public_https_exact_tuple_admitted_at_rust_boundaries() {
    let v = sdk_versions(HTTPS_PUBLIC_RUN_PROFILE).expect("public sdk_versions");
    let exp = (
        VERSION_HTTPS_LOOP,
        VERSION_HTTPS_LOOP,
        VERSION_HTTPS_LOOP,
        Some("LIVE"),
    );
    assert_eq!((v.permission, v.run, v.pack, v.qualification_purpose), exp);
    let pub_p = HTTPS_PUBLIC_RUN_PROFILE;
    assert!(resolver_binding(pub_p, PUBLIC_RESOLVER));
    assert!(live_binding(pub_p, "live", PRO_V2_PROFILE));
    assert!(!live_binding(pub_p, "live", FIXTURE_PRO_V2_PROFILE));
    assert!(!live_binding(pub_p, "controlled_fixture", PRO_V2_PROFILE));

    let (e, c, qref, rel) = (uid(0xa101), uid(0xa102), uid(0xa103), sample_release());
    let lb = LiveBinding {
        qualification_ref: qref,
        release_sha256: rel.clone(),
        resolver_ipv4: PUBLIC_RESOLVER.into(),
    };
    lb.validate_for(HTTPS_PUBLIC_RUN_PROFILE).unwrap();

    let reg = public_registration_json(e, c, qref, &rel, 1_700_000_060);
    assert!(reg_ok(&reg));
    let req = public_run_request_json(&reg, uid(0xa104), qref, &rel, 1_700_000_600_000);
    let parsed = RunRequest::parse(&serde_json::to_vec(&req).unwrap()).unwrap();
    assert!(parsed.live() && parsed.https_loop());

    let pstr = reg["m1_inference_permission"]["permission_id"]
        .as_str()
        .unwrap();
    let pid = Uuid::parse_str(pstr).unwrap();
    let pack = public_context_pack_json(e, c, uid(0xa105), pid, qref, &rel);
    assert!(pack_ok(&pack));

    // Preserved HTTPS LAB and DNS LIVE controls remain valid.
    let lab_reg = lab_registration_json(e, c, qref, &rel, 1_700_000_060);
    assert!(reg_ok(&lab_reg));
    let lab_run = lab_run_request_json(&lab_reg, uid(0xa106), qref, &rel, 1_700_000_600_000);
    assert!(run_ok(&lab_run));
    assert!(live_binding(LIVE_RUN_PROFILE, "live", PRO_V2_PROFILE));
}

#[test]
fn public_https_rust_rejects_legacy_aliases_substitutions_and_invalid_inputs() {
    let (e, c, qref, rel) = (uid(0xa201), uid(0xa202), uid(0xa203), sample_release());
    let base_reg = public_registration_json(e, c, qref, &rel, 1_700_000_060);
    let base_run = public_run_request_json(&base_reg, uid(0xa204), qref, &rel, 1_700_000_600_000);
    let pstr = base_reg["m1_inference_permission"]["permission_id"]
        .as_str()
        .unwrap();
    let pid = Uuid::parse_str(pstr).unwrap();
    let base_pack = public_context_pack_json(e, c, uid(0xa205), pid, qref, &rel);

    // 1. Old v6 permission / v4 run / v4 pack aliases rejected.
    let lab_reg = lab_registration_json(e, c, qref, &rel, 1_700_000_060);
    for mut reg in [base_reg.clone(), lab_reg.clone()] {
        reg["m1_inference_permission"]["version"] = json!("m1_inference_permission_v6");
        assert!(!reg_ok(&reg));
    }
    let lab_run = lab_run_request_json(&lab_reg, uid(0xa206), qref, &rel, 1_700_000_600_000);
    for mut req in [base_run.clone(), lab_run] {
        req["version"] = json!("m1_autonomous_run_request_v4");
        assert!(!run_ok(&req));
    }
    let mut pack_v4 = base_pack.clone();
    pack_v4["version"] = json!("m1_context_pack_autonomous_v4");
    assert!(!pack_ok(&pack_v4));

    // 2. Fixture/LAB substitution, omitted consent, nil IDs, wrong limits.
    let perm_muts: [fn(&mut Value); 10] = [
        |p| p["profile"] = json!(FIXTURE_PRO_V2_PROFILE),
        |p| p["recipient"] = json!(FIX_URL),
        |p| p["execution_mode"] = json!("controlled_fixture"),
        |p| drop(p.as_object_mut().unwrap().remove("live_binding")),
        |p| p["provider_terms_approved"] = json!(false),
        |p| p["permission_id"] = json!(Uuid::nil()),
        |p| p["provider_terms_ref"] = json!(Uuid::nil()),
        |p| p["live_binding"]["qualification_ref"] = json!(Uuid::nil()),
        |p| p["live_binding"]["release_sha256"] = json!("not-hex"),
        |p| p["operation_limits"]["output_tokens_per_call"] = json!(4096),
    ];
    for mutate in perm_muts {
        let mut bad = base_reg.clone();
        mutate(&mut bad["m1_inference_permission"]);
        assert!(!reg_ok(&bad));
    }
    let short_fc: Vec<&str> = "\
        mission_question_constraints scoped_opaque_references owner_qualified_summaries \
        admitted_operator_premises manifest_availability omissions_unknown capacity"
        .split_whitespace()
        .collect();
    let mut bad_fc = base_reg.clone();
    bad_fc["m1_inference_permission"]["field_classes"] = json!(short_fc);
    assert!(!reg_ok(&bad_fc));
    assert_resolver_seed_and_purpose_rejections(&base_reg, &base_run, &base_pack);
}

fn assert_resolver_seed_and_purpose_rejections(
    base_reg: &Value,
    base_run: &Value,
    base_pack: &Value,
) {
    for ip in all_bad_resolvers() {
        assert!(!resolver_binding(HTTPS_PUBLIC_RUN_PROFILE, ip), "{ip}");
        assert!(!resolver_binding(LIVE_RUN_PROFILE, ip), "dns live {ip}");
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
    for ip in ADJACENT_GLOBAL_RESOLVERS.split_whitespace() {
        assert!(resolver_binding(HTTPS_PUBLIC_RUN_PROFILE, ip), "{ip}");
        assert!(resolver_binding(LIVE_RUN_PROFILE, ip), "dns live {ip}");
    }

    for h in [
        "localhost",
        "1.1.1.1",
        "UPPER.example.invalid",
        "xn--a.example.invalid",
    ] {
        let mut q = base_run.clone();
        q["seed_names"][0]["name"] = json!(h);
        assert!(!run_ok(&q), "host {h}");
    }
    let extra = Uuid::new_v4();
    let mut two = base_run.clone();
    two["seed_names"] =
        json!([base_run["seed_names"][0], {"asset_ref": extra, "name": "two.example.invalid"}]);
    two["context"]["candidates"] =
        json!([base_run["context"]["candidates"][0], {"asset_ref": extra, "priority": "low"}]);
    assert!(!run_ok(&two));
    let req_muts: [fn(&mut Value); 2] = [
        |q| q["inference_profile"] = json!(FIXTURE_PRO_V2_PROFILE),
        |q| q["run_id"] = json!(Uuid::nil()),
    ];
    for mutate in req_muts {
        let mut q = base_run.clone();
        mutate(&mut q);
        assert!(!run_ok(&q));
    }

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
    let w = (now - 10_000, now + 60_000);
    let ins = |a: &mut Client, p: &str, ip: &str| {
        let id = Uuid::new_v4();
        seed_qual(a, id, HTTPS_PUBLIC_RUN_PROFILE, p, ip, rel, w)
    };
    for p in ["HTTPS_LOOP_LAB", "LAB"] {
        let err = ins(a, p, HTTPS_LAB_RESOLVER).expect_err("purpose pair mismatch");
        assert_db_check(err, &["live_qualifications_purpose_pair_check"], p);
    }
    for bad_ip in SPECIAL_CANONICAL_RESOLVERS.split_whitespace() {
        let err = ins(a, "LIVE", bad_ip).expect_err("special-use LIVE resolver");
        assert_db_check(
            err,
            &["live_qualifications_live_resolver_global_check"],
            bad_ip,
        );
    }
    for ok_ip in ADJACENT_GLOBAL_RESOLVERS.split_whitespace() {
        ins(a, "LIVE", ok_ip).unwrap_or_else(|e| panic!("adjacent LIVE qual {ok_ip}: {e}"));
    }
}

fn assert_sql_profile_matches_matrix(brk: &mut Client, qref: Uuid, rel: &str) {
    let reg = public_registration_json(Uuid::new_v4(), Uuid::new_v4(), qref, rel, 1_700_000_060);
    let ok = &reg["m1_inference_permission"];
    assert!(sql_matches(brk, ok));

    let cases: [MutCase; 6] = [
        ("v6_alias", |p| {
            p["version"] = json!("m1_inference_permission_v6")
        }),
        ("fixture_profile", |p| {
            p["profile"] = json!(FIXTURE_PRO_V2_PROFILE)
        }),
        ("loopback_recipient", |p| p["recipient"] = json!(FIX_URL)),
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
    for (lbl, mutate) in cases {
        let mut bad = ok.clone();
        mutate(&mut bad);
        assert!(!sql_matches(brk, &bad), "SQL must reject {lbl}");
    }
    for bad_ip in all_bad_resolvers() {
        let mut bad = ok.clone();
        bad["live_binding"]["resolver_ipv4"] = json!(bad_ip);
        assert!(!sql_matches(brk, &bad), "SQL must reject resolver {bad_ip}");
    }
    for ok_ip in ADJACENT_GLOBAL_RESOLVERS.split_whitespace() {
        let mut good = ok.clone();
        good["live_binding"]["resolver_ipv4"] = json!(ok_ip);
        assert!(sql_matches(brk, &good), "SQL must admit resolver {ok_ip}");
    }
}

fn assert_zero_effect_closure(a: &mut Client, brk: &mut Client, run_id: Uuid, e: Uuid, c: Uuid) {
    let probes = [
        (
            "live_dns",
            "SELECT execution.live_https_loop_dns_reserve($1, 1, 'dns')",
        ),
        (
            "live_head",
            "SELECT execution.live_https_loop_head_reserve($1, 1)",
        ),
        ("legacy_live", "SELECT execution.live_effect_reserve($1)"),
    ];
    for (lbl, sql) in probes {
        let err = brk.query_one(sql, &[&run_id]).unwrap_err();
        assert_db_raise(err, "live_effect_refused", lbl);
    }
    for tbl in [
        "execution.live_effect_sessions",
        "execution.live_dns_results",
        "execution.live_https_results",
    ] {
        assert_eq!(
            count_rows(a, tbl, "run_id", run_id),
            0,
            "zero rows in {tbl}"
        );
    }
    let ec_sql = "SELECT count(*) FROM execution.live_effect_sessions WHERE e=$1 AND c=$2";
    let sess_ec: i64 = a.query_one(ec_sql, &[&e, &c]).unwrap().get(0);
    assert_eq!(sess_ec, 0);
}

fn assert_contiguous_active_qual_expiry(
    a: &mut Client,
    brk: &mut Client,
    runs: &mut PgRunStore,
    rel: &str,
) {
    let qref = Uuid::new_v4();
    seed_public_qual(a, qref, rel);
    let (e, c, run_id, req_v) = reg_and_req(qref, rel, db_now_ms(a));
    let req = RunRequest::parse(&serde_json::to_vec(&req_v).unwrap()).unwrap();

    assert!(runs.start(&req, rel).unwrap());
    runs.start_phase(run_id, RunPhase::DecisionOne).unwrap();
    runs.claim_phase(run_id, RunPhase::DecisionOne, rel)
        .unwrap();
    let d1 = runs.https_step(run_id, 1).unwrap().decision_id;
    let _ = bind_public_d1_input(runs, &req, d1);

    brk.query_one(Q_CURR, &[&run_id]).expect("run_current ok");
    let win: i64 = brk
        .query_one(Q_WIN, &[&e, &c, &d1])
        .expect("window ok")
        .get(0);
    assert!(win > 0 && win <= 244_000);

    let exp_sql = "UPDATE execution.live_qualifications \
                   SET valid_until_ms = valid_from_ms + 1 WHERE qualification_ref = $1";
    a.execute(exp_sql, &[&qref]).unwrap();
    assert_db_raise(
        brk.query_one(Q_CURR, &[&run_id]).unwrap_err(),
        E_AUTH,
        "exp_curr",
    );
    assert_db_raise(
        brk.query_one(Q_WIN, &[&e, &c, &d1]).unwrap_err(),
        E_AUTH,
        "exp_win",
    );
    assert_zero_effect_closure(a, brk, run_id, e, c);
    let _ = runs.stop(run_id);
}

#[ignore]
#[test]
fn native_public_tuple_and_qualification_rejections() {
    let _guard = native::qualified_existing_db();
    let mut a = native::admin();
    ensure_0039_then_0040(&mut a);
    let (mut brk, mut runs) = (broker(), PgRunStore::new(broker()));
    let (rel, now) = (sample_release(), db_now_ms(&mut a));

    assert_qual_table_constraints(&mut a, &rel, now);
    let qref_ok = Uuid::new_v4();
    seed_public_qual(&mut a, qref_ok, &rel);
    assert_sql_profile_matches_matrix(&mut brk, qref_ok, &rel);

    // Positive public run_start + zero-effect closure.
    let (e, c, run_id, req_v) = reg_and_req(qref_ok, &rel, now);
    let req = RunRequest::parse(&serde_json::to_vec(&req_v).unwrap()).unwrap();
    assert!(runs.start(&req, &rel).unwrap());
    let s = runs.summary(run_id).unwrap();
    assert_eq!(
        (
            &s["live_qualified"],
            &s["run_profile"],
            &s["execution_mode"]
        ),
        (
            &json!(true),
            &json!(HTTPS_PUBLIC_RUN_PROFILE),
            &json!("live")
        )
    );
    assert_zero_effect_closure(&mut a, &mut brk, run_id, e, c);
    let _ = runs.stop(run_id);

    // Negative run_start matrix: authority failures vs malformed requests.
    let [q_miss, q_lab, q_exp] = [(); 3].map(|_| Uuid::new_v4());
    let lw = (now - 10_000, now + 600_000);
    seed_qual(
        &mut a,
        q_lab,
        HTTPS_LAB_RUN_PROFILE,
        "HTTPS_LOOP_LAB",
        HTTPS_LAB_RESOLVER,
        &rel,
        lw,
    )
    .unwrap();
    seed_qual(
        &mut a,
        q_exp,
        HTTPS_PUBLIC_RUN_PROFILE,
        "LIVE",
        PUBLIC_RESOLVER,
        &rel,
        (10, 20),
    )
    .unwrap();
    for (lbl, qref) in [
        ("missing_qual", q_miss),
        ("lab_qual", q_lab),
        ("expired_qual", q_exp),
    ] {
        let (_, _, _, q) = reg_and_req(qref, &rel, now);
        ref_start(&mut brk, &q, &rel, E_AUTH, lbl);
    }

    let mut r_mp =
        public_registration_json(Uuid::new_v4(), Uuid::new_v4(), qref_ok, &rel, now / 1000);
    r_mp["m1_permission"]["resolver_ipv4"] = json!("8.8.8.8");
    register_campaign(&r_mp).unwrap();
    let q_mp = public_run_request_json(&r_mp, Uuid::new_v4(), qref_ok, &rel, now + 600_000);
    ref_start(&mut brk, &q_mp, &rel, E_AUTH, "mismatched_m1_perm_resolver");

    let (_, _, _, base_neg) = reg_and_req(qref_ok, &rel, now);
    ref_start(
        &mut brk,
        &base_neg,
        &"c".repeat(64),
        E_AUTH,
        "wrong_release",
    );

    let num_run = Uuid::new_v4();
    let mut q_num = base_neg.clone();
    q_num["run_id"] = json!(num_run);
    q_num["seed_names"][0]["name"] = json!(1.23);
    ref_start(&mut brk, &q_num, &rel, E_REQ, "numeric_seed_name");
    for tbl in [
        "execution.autonomous_runs",
        "execution.live_effect_sessions",
    ] {
        assert_eq!(count_rows(&mut a, tbl, "run_id", num_run), 0, "zero {tbl}");
    }

    let bad_reqs: [MutCase; 3] = [
        ("v4_alias", |q| {
            q["version"] = json!("m1_autonomous_run_request_v4")
        }),
        ("fixture_profile", |q| {
            q["inference_profile"] = json!(FIXTURE_PRO_V2_PROFILE)
        }),
        ("localhost_seed", |q| {
            q["seed_names"][0]["name"] = json!("localhost")
        }),
    ];
    for (lbl, mutate) in bad_reqs {
        let mut q = base_neg.clone();
        q["run_id"] = json!(Uuid::new_v4());
        mutate(&mut q);
        ref_start(&mut brk, &q, &rel, E_REQ, lbl);
    }
    for bad_ip in all_bad_resolvers() {
        let mut q = base_neg.clone();
        q["run_id"] = json!(Uuid::new_v4());
        q["live_binding"]["resolver_ipv4"] = json!(bad_ip);
        ref_start(&mut brk, &q, &rel, E_REQ, bad_ip);
    }

    assert_contiguous_active_qual_expiry(&mut a, &mut brk, &mut runs, &rel);
}
