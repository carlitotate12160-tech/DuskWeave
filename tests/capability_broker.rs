//! Contract, failure-taxonomy, privilege, and CLI-fixture reachability tests for DW-M1-R1a.
#[path = "support/registration_db.rs"]
mod db_support;
#[path = "support/m1_genai_fixture.rs"]
mod fixture;
#[path = "support/m1_terrain_context.rs"]
mod terrain;
#[path = "support/upgrade_db.rs"]
mod upgrade_db;

use duskweave::{
    Fail, Res,
    capability::{
        ActionEffect as Eff, AdmittedActionRequest as AReq, Broker, BrokerStore, CapabilityAdapter,
        CapabilityRegistry, EphemeralSecret, ExecutionMode, RawActionRequest as RawReq,
        ReserveOutcome, RunState, RunStatus,
        adapters::{PgBrokerStore, stock_registry},
    },
    m1_reasoning::postgres::qualify_owner,
    postgres_mission::{PgAllocator, PgMissionStore, qualify_runtime},
    postgres_trajectory::PgTrajectory,
};
use postgres::{Client, NoTls};
use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, MutexGuard, Once};
use terrain::terrain_support::native;
use uuid::Uuid;

const NI_DNS: &str = r#"{"category":"observe_more","references":["mission","asset_0"],"manifest_reference":"dns_udp","dependency_refresh":"none","view_request":null}"#;
const NI_H: &str = r#"{"category":"validate","references":["asset_0","endpoint_0"],"manifest_reference":"https-head-v1","dependency_refresh":"none"}"#;
const NI_RET: &str = r#"{"category":"retain","references":["asset_0","https_0"],"manifest_reference":null,"dependency_refresh":"none"}"#;

const H: &str = "www.example.invalid";
const P0: &str = r#"{"approved_path":"/"}"#;
const TO: &str = "target_override_forbidden";
static INIT_0043: Once = Once::new();

fn pj(s: &str) -> Value {
    serde_json::from_str(s).unwrap()
}
fn bc() -> Client {
    native::client("DW_INFERENCE_BROKER_DATABASE_URL")
}
fn ref_d(s: &str) -> Eff {
    Eff::Refused(s.into())
}

fn ensure_0043() -> MutexGuard<'static, ()> {
    let g = native::qualified_existing_db();
    INIT_0043.call_once(|| {
        let mut a = native::admin();
        let q = "SELECT to_regclass('execution.campaign_runs') IS NOT NULL";
        if !a.query_one(q, &[]).unwrap().get::<_, bool>(0) {
            a.batch_execute(include_str!("../migrations/0043_generic_broker_core.sql"))
                .unwrap();
        }
    });
    g
}

fn state(run_id: Uuid, engagement_id: Uuid, campaign_id: Uuid) -> RunState {
    let al = [H, "tlsfail.example.invalid", "failboth.example.invalid"]
        .map(str::to_owned)
        .into();
    RunState {
        run_id,
        engagement_id,
        campaign_id,
        execution_mode: ExecutionMode::Fixture,
        status: RunStatus::Active,
        allowlist: al,
        window_starts_at: 1000,
        window_ends_at: 2000,
        now_epoch_secs: 1500,
        budget_steps: 5,
        steps_used: 0,
        stop_signal: false,
    }
}

fn raw(run_id: Uuid, cap: &str, tgt: &str, p: Value, k: &str) -> RawReq {
    RawReq {
        request_id: Uuid::new_v4(),
        run_id,
        capability_id: cap.into(),
        target: tgt.into(),
        params: p,
        custody_secret_ref: None,
        idempotency_key: k.into(),
    }
}

struct Spy {
    calls: Arc<AtomicUsize>,
    mode: u8,
}
impl CapabilityAdapter for Spy {
    fn capability_id(&self) -> &'static str {
        "http_probe"
    }
    fn execute(&self, req: &AReq) -> Res<Eff> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        match self.mode {
            0 => Ok(Eff::Succeeded(json!({"target": req.target()}))),
            1 => Err(Fail::Input("bad_spy_params")),
            2 => Err(Fail::Store("spy_internal_fault")),
            _ => Ok(ref_d("illegal_post_admit")),
        }
    }
}

struct Ctx {
    broker: Broker,
    store: PgBrokerStore,
    st: RunState,
    calls: Arc<AtomicUsize>,
}
impl Ctx {
    fn new(mode: u8, budget: i32) -> Self {
        let (run_id, eng, cmp) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut adm = native::admin();
        let q = "INSERT INTO execution.campaign_runs (run_id,engagement_id,campaign_id,execution_mode,status,budget_steps) VALUES ($1,$2,$3,'fixture','active',$4)";
        adm.execute(q, &[&run_id, &eng, &cmp, &budget]).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let mut reg = CapabilityRegistry::new();
        let spy = Spy {
            calls: calls.clone(),
            mode,
        };
        reg.register(Box::new(spy)).unwrap();
        let mut st = state(run_id, eng, cmp);
        st.budget_steps = budget;
        Self {
            broker: Broker::new(reg),
            store: PgBrokerStore::new(bc()),
            st,
            calls,
        }
    }
    fn disp(&mut self, r: RawReq) -> Res<Eff> {
        self.broker.dispatch(&mut self.store, &mut self.st, r)
    }
    fn ok(&mut self, k: &str) -> Res<Eff> {
        let r = raw(self.st.run_id, "http_probe", H, pj(P0), k);
        self.disp(r)
    }
    fn refuse(&mut self, k: &str, why: &str) {
        assert_eq!(self.ok(k).unwrap(), ref_d(why));
    }
}

fn cnt(c: &mut Client, id: Uuid) -> (i64, i64, i64, i32) {
    let q = "SELECT (SELECT count(*) FROM execution.action_requests WHERE run_id=$1),(SELECT count(*) FROM execution.action_effects e JOIN execution.action_requests r USING (request_id) WHERE r.run_id=$1),(SELECT count(*) FROM trajectory.campaign_events WHERE run_id=$1),(SELECT steps_used FROM execution.campaign_runs WHERE run_id=$1)";
    let r = c.query_one(q, &[&id]).unwrap();
    (r.get(0), r.get(1), r.get(2), r.get(3))
}

#[test]
fn a_e_k_unknown_capability_ephemeral_secret_and_structural_rejections() {
    let _g = ensure_0043();
    trait NoSer {
        const OK: bool = false;
    }
    impl<T> NoSer for T {}
    #[allow(dead_code)]
    struct P<T>(std::marker::PhantomData<T>);
    #[allow(dead_code)]
    impl<T: serde::Serialize> P<T> {
        const OK: bool = true;
    }
    const {
        assert!(!<P<EphemeralSecret>>::OK);
    }
    let sec = EphemeralSecret::new(b"SECRET_SENTINEL_NEVER_LEAK_9f8e7d".to_vec());
    assert_eq!(format!("{sec:?}"), "[REDACTED]");
    drop(sec);
    let mut ctx = Ctx::new(0, 5);
    let bads = [
        "raw-secret",
        "custody:NOT-LOWER-UUID",
        "custody:00000000-0000-0000-0000-000000000000",
    ];
    for bad in bads {
        let mut r = raw(ctx.st.run_id, "http_probe", H, pj(P0), "e-bad");
        r.custody_secret_ref = Some(bad.into());
        assert_eq!(ctx.disp(r), Err(Fail::Input("invalid_custody_secret_ref")));
    }
    let id = ctx.st.run_id;
    let ks = [
        (true, id, "k-1"),
        (false, Uuid::nil(), "k-2"),
        (false, id, "  "),
        (false, Uuid::new_v4(), "k-4"),
    ];
    for (nil_req, rid, k) in ks {
        let mut r = raw(rid, "http_probe", H, json!({}), k);
        if nil_req {
            r.request_id = Uuid::nil();
        }
        let res = ctx.disp(r);
        assert!(matches!(res, Err(Fail::Input(_))));
    }
    assert_eq!(cnt(&mut bc(), id), (0, 0, 0, 0));

    let r0 = raw(id, "unknown_cap", H, pj(P0), "a-1");
    assert_eq!(ctx.disp(r0).unwrap(), ref_d("unknown_capability"));
    assert_eq!(ctx.calls.load(Ordering::SeqCst), 0);
    let mut c = bc();
    assert_eq!(cnt(&mut c, id), (1, 0, 1, 0));
    let q = "SELECT r.admitted,r.refused_reason,e.kind,e.payload FROM execution.action_requests r JOIN trajectory.campaign_events e ON e.run_id=r.run_id WHERE r.run_id=$1";
    let r = c.query_one(q, &[&id]).unwrap();
    let got: (bool, &str, &str) = (r.get(0), r.get(1), r.get(2));
    assert_eq!(got, (false, "unknown_capability", "REQUEST"));
    assert_eq!(r.get::<_, Value>(3)["dispatch_granted"], false);
}

#[test]
fn b_gate2_refuses_scope_mode_window_status_override_and_secret_pre_adapter() {
    let _g = ensure_0043();
    let mut ctx = Ctx::new(0, 5);
    let f0: fn(&mut RunState) = |_| {};
    let f1: fn(&mut RunState) = |s| s.execution_mode = ExecutionMode::Live;
    let f2: fn(&mut RunState) = |s| s.now_epoch_secs = 2000;
    let f3: fn(&mut RunState) = |s| s.now_epoch_secs = 999;
    let f4: fn(&mut RunState) = |s| s.status = RunStatus::Stopped;
    let cases = [
        ("scope", "evil.invalid", "{}", f0, "target_out_of_scope"),
        ("live", H, "{}", f1, "live_mode_forbidden"),
        ("w-end", H, "{}", f2, "execution_window_inactive"),
        ("w-pre", H, "{}", f3, "execution_window_inactive"),
        ("stop", H, "{}", f4, "run_not_active"),
        ("khn", H, r#"{"hostname":"x.invalid"}"#, f0, TO),
        ("kh", H, r#"{"host":"x.invalid"}"#, f0, TO),
        ("ku", H, r#"{"url":"https://x"}"#, f0, TO),
    ];
    for (k, tgt, p, mutate, exp) in cases {
        let mut st = ctx.st.clone();
        mutate(&mut st);
        let r = raw(st.run_id, "http_probe", tgt, pj(p), k);
        let got = ctx.broker.dispatch(&mut ctx.store, &mut st, r).unwrap();
        assert_eq!(got, ref_d(exp), "{k}");
    }
    let mut sec = raw(ctx.st.run_id, "http_probe", H, json!({}), "sec");
    sec.custody_secret_ref = Some("custody:00000000-0000-0000-0000-000000000001".into());
    let got = ctx.disp(sec).unwrap();
    assert_eq!(got, ref_d("secret_ref_forbidden_for_capability"));
    assert_eq!(ctx.calls.load(Ordering::SeqCst), 0);
    assert_eq!(cnt(&mut bc(), ctx.st.run_id), (9, 0, 9, 0));
}

#[test]
fn c_f_g_h_i_j_budget_stop_dup_unknown_audit_privs_and_faults() {
    let _g = ensure_0043();
    let mut ctx = Ctx::new(0, 5);
    ctx.st.steps_used = 5;
    ctx.refuse("c-mb", "budget_exhausted");
    ctx.st.steps_used = 0;
    ctx.st.stop_signal = true;
    ctx.refuse("c-ms", "stop_signal_active");
    ctx.st.stop_signal = false;
    let mut adm = native::admin();
    let id = ctx.st.run_id;
    let u1 = "UPDATE execution.campaign_runs SET stop_signal=true WHERE run_id=$1";
    let u2 = "UPDATE execution.campaign_runs SET stop_signal=false,steps_used=5 WHERE run_id=$1";
    adm.execute(u1, &[&id]).unwrap();
    ctx.refuse("c-ds", "stop_signal_active");
    adm.execute(u2, &[&id]).unwrap();
    ctx.refuse("c-db", "budget_exhausted");
    let dup = ctx.ok("c-db");
    assert_eq!(dup, Err(Fail::Conflict("duplicate_idempotency_key")));
    assert_eq!(cnt(&mut bc(), id), (4, 0, 4, 5));
    let mut miss = state(Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let req = raw(miss.run_id, "http_probe", H, json!({}), "c-miss");
    let gm = ctx.broker.dispatch(&mut ctx.store, &mut miss, req);
    assert_eq!(gm, Err(Fail::State("run_not_found")));
    assert_eq!(ctx.calls.load(Ordering::SeqCst), 0);
    let su = format!("UPDATE trajectory.campaign_events SET kind='X' WHERE run_id='{id}'");
    let sd = format!("DELETE FROM trajectory.campaign_events WHERE run_id='{id}'");
    for sql in [su, sd, "TRUNCATE trajectory.campaign_events".into()] {
        let err = adm.batch_execute(&sql).unwrap_err();
        let msg = err.as_db_error().unwrap().message().to_owned();
        assert!(msg.contains("campaign_events_append_only"), "{msg}");
    }
    let mut bcli = bc();
    let s1 = "INSERT INTO execution.campaign_runs (run_id,engagement_id,campaign_id,execution_mode,status) VALUES (gen_random_uuid(),gen_random_uuid(),gen_random_uuid(),'fixture','active')".into();
    let s2 = format!(
        "INSERT INTO execution.action_requests (request_id,run_id,capability_id,target,params_jsonb,idempotency_key,admitted,refused_reason) VALUES (gen_random_uuid(),'{id}','http_probe','{H}','{{}}','x',false,'y')"
    );
    let s3 = format!(
        "INSERT INTO trajectory.campaign_events (event_id,run_id,kind,payload) VALUES (gen_random_uuid(),'{id}','EFFECT','{{}}')"
    );
    for sql in [s1, s2, s3] {
        assert!(bcli.batch_execute(&sql).is_err(), "{sql}");
    }
    qualify_owner(&mut bcli, "dw_m1_broker").unwrap();
    qualify_runtime(&mut native::client("DW_TEST_DATABASE_URL")).unwrap();
    let (mut g, mut h, mut i) = (Ctx::new(1, 5), Ctx::new(2, 5), Ctx::new(3, 5));
    assert!(matches!(g.ok("g-1").unwrap(), Eff::Failed(_)));
    assert_eq!(h.ok("h-1").unwrap(), Eff::Unknown);
    assert_eq!(i.ok("i-1"), Err(Fail::State("adapter_unexpected_refusal")));
    let mut j = Ctx::new(0, 5);
    let mut fs = CommitFaultStore(PgBrokerStore::new(bc()));
    let rj = raw(j.st.run_id, "http_probe", H, json!({}), "j-1");
    let gj = j.broker.dispatch(&mut fs, &mut j.st, rj);
    assert_eq!(gj, Err(Fail::Store("commit_unknown")));
    assert_eq!(j.calls.load(Ordering::SeqCst), 1);
    assert_eq!(cnt(&mut bc(), j.st.run_id), (1, 0, 0, 1));
}

fn want_mig(p: &Path, lo: u32) -> bool {
    let n: u32 = p.file_name().unwrap().to_str().unwrap()[..4]
        .parse()
        .unwrap();
    n == 43 || (n >= lo && n <= 37 && n != 4 && n != 6)
}

fn prepare_cli_db() -> (Option<upgrade_db::OwnedUpgradeDatabase>, String) {
    let dsn = db_support::dsn("DW_TEST_DATABASE_URL");
    let db = dsn.get_dbname().unwrap().to_owned();
    let q = "SELECT to_regclass('execution.https_loop_steps') IS NOT NULL";
    if native::admin().query_one(q, &[]).unwrap().get::<_, bool>(0) {
        return (None, db);
    }
    let owned = upgrade_db::OwnedUpgradeDatabase::create().ok();
    let (mut adm, lo) = match &owned {
        Some(o) => (upgrade_db::admin_in(&o.name), 1u32),
        None => (native::admin(), 22u32),
    };
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut all: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    all.sort();
    for p in all {
        if want_mig(&p, lo) {
            let s = std::fs::read_to_string(p).unwrap();
            adm.batch_execute(&s).unwrap();
        }
    }
    let out = owned.as_ref().map_or(db, |o| o.name.clone());
    (owned, out)
}

fn cli_in(var: &str, db: &str) -> (String, Client) {
    let raw = std::env::var(var).unwrap();
    let cfg: postgres::Config = raw.parse().unwrap();
    let (a, b) = (format!("/{}", cfg.get_dbname().unwrap()), format!("/{db}"));
    let dsn = raw.replacen(&a, &b, 1);
    let c2: postgres::Config = dsn.parse().unwrap();
    (dsn, c2.connect(NoTls).unwrap())
}

fn seed_cli_run(db: &str) -> (Value, Uuid) {
    let (e, c) = db_support::scope(0xb901);
    let mut admin = upgrade_db::admin_in(db);
    let qn = "SELECT floor(extract(epoch FROM clock_timestamp()))::bigint";
    let now: i64 = admin.query_one(qn, &[]).unwrap().get(0);
    let mut r = terrain::combined_registration_json(e, c, now, true);
    let inf = r#"{"version":"m1_https_loop_v1","profile":"fixture-genai-v4-pro-low-v2","recipient":"http://127.0.0.1:18083/responses","run_profile":"m1_https_loop_v1","execution_mode":"controlled_fixture","field_classes":["mission_question_constraints","scoped_opaque_references","owner_qualified_summaries","admitted_operator_premises","manifest_availability","omissions_unknown","capacity","admitted_repair_fields_codes","admitted_campaign_decision_feedback"],"campaign_limits":{"calls":8,"request_bytes":131072,"response_bytes":524288,"output_token_capacity":65536,"wall_time_ms":996000}}"#;
    let ops = r#"{"json_depth":32,"collection_entries":64,"context_bytes":8192,"configuration_bytes":16384,"request_bytes":16384,"response_bytes":65536,"proposal_bytes":8192,"text_field_bytes":1024,"repair_bytes":2048,"repair_error_codes":8,"calls_per_decision":2,"output_tokens_per_call":8192,"concurrency":1,"connect_time_ms":5000,"soft_completion_ms":120000,"per_call_wall_time_ms":122000,"shared_wall_time_ms":244000,"decision_wall_time_ms":249000,"phase_wall_time_ms":254000,"cancel_grace_ms":2000,"accounting_window_ms":3000}"#;
    let cl = r#"{"episodes":3,"provider_calls":8,"dns_questions":3,"dns_followups":3,"tcp_connections":2,"head_requests":2}"#;
    for (k, v) in pj(inf).as_object().unwrap() {
        r["m1_inference_permission"][k] = v.clone();
    }
    for (k, v) in pj(ops).as_object().unwrap() {
        r["m1_inference_permission"]["operation_limits"][k] = v.clone();
    }
    r["m1_permission"]["campaign_limits"] = pj(cl);
    let asset = Uuid::from_u128(0x21);
    r["included_assets"] = json!([asset]);
    let cr = r["m1_permission"]["contact_rules"].as_array_mut().unwrap();
    cr.truncate(1);
    let input = duskweave::input::parse_register(&serde_json::to_vec(&r).unwrap()).unwrap();
    let tc = || cli_in("DW_TEST_DATABASE_URL", db).1;
    let (mut al, mut ms) = (PgAllocator::new(tc()), PgMissionStore::new(tc()));
    let mut tj = PgTrajectory::new(tc());
    let op = duskweave::registration::prepare_operation(&mut al).unwrap();
    duskweave::registration::register(&mut al, &mut ms, &mut tj, op, &input).unwrap();
    let prio = vec![(asset, duskweave::m1_context_input::Priority::High)];
    let ctx = terrain::context_request_for(e, c, &r, prio).0;
    let seed = &r["m1_permission"]["contact_rules"][0];
    let run_id = Uuid::new_v4();
    let q = json!({"version":"m1_https_loop_v1","run_id":run_id,"run_profile":"m1_https_loop_v1","execution_mode":"controlled_fixture","inference_profile":"fixture-genai-v4-pro-low-v2","deadline_at_ms":now*1000+635_000,"context":ctx,"seed_names":[{"asset_ref":seed["asset_ref"],"name":seed["rule"]["exact"]}]});
    let sql = "INSERT INTO execution.campaign_runs (run_id,engagement_id,campaign_id,execution_mode,status,budget_steps) VALUES ($1,$2,$3,'fixture','active',200)";
    admin.execute(sql, &[&run_id, &e.0, &c.0]).unwrap();
    (q, run_id)
}

fn srv_reply(inc: &fixture::Incoming) -> fixture::Reply {
    let req: Value = serde_json::from_slice(&inc.body).unwrap();
    let arr = req["input"].as_array().unwrap().iter();
    let s = arr
        .filter_map(|v| v["content"].as_str())
        .find(|x| x.contains("m1_https_loop_v1"))
        .unwrap();
    let refs = pj(s)["references"].as_array().unwrap().clone();
    let ep = refs.iter().any(|r| r["id"] == "endpoint_0");
    let hs = refs.iter().any(|r| r["id"] == "https_0");
    let ni_s = match (ep, hs) {
        (false, _) => NI_DNS,
        (true, false) => NI_H,
        _ => NI_RET,
    };
    let p = json!({"version":"m1_https_loop_v1","hypothesis":"h","considered_alternative":"alt","references":["asset_0"],"expected_observation":"obs","falsifying_observation":"fal","uncertainty":"unc","rationale":"rat","next_intent":pj(ni_s)});
    let body = json!({"id":"syn","model":"deepseek-v4-pro","status":"completed","output":[{"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":p.to_string()}]}],"usage":{"input_tokens":100,"output_tokens":80,"output_tokens_details":{"reasoning_tokens":10}}});
    fixture::Reply::Length(200, serde_json::to_vec(&body).unwrap())
}

fn run_m1_cli(db: &str, run_id: Uuid, q: &Value) {
    let tmp = std::env::temp_dir();
    let ip = tmp.join(format!("dw-r1a-{run_id}.json"));
    let ctrl = tmp.join(format!("dw-r1a-ctrl-{}", std::process::id()));
    std::fs::write(&ip, serde_json::to_vec(q).unwrap()).unwrap();
    let _ = std::fs::create_dir(&ctrl);
    #[cfg(unix)]
    std::fs::set_permissions(&ctrl, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let bin = std::env::var("DW_TEST_RUN_BINARY")
        .unwrap_or_else(|_| env!("CARGO_BIN_EXE_duskweave").into());
    let mut cmd = Command::new(bin);
    cmd.env_clear().env("DW_DATABASE_CONFIG_MODE", "env-local");
    cmd.env("DW_M1_RUN_CONTROL_ROOT", &ctrl);
    cmd.env("DW_DATABASE_URL", cli_in("DW_TEST_DATABASE_URL", db).0);
    let vars = "DW_TEST_DATABASE_URL,DW_INFERENCE_BROKER_DATABASE_URL,DW_COGNITION_DATABASE_URL,DW_TRAJECTORY_DATABASE_URL,DW_TERRAIN_DATABASE_URL";
    for v in vars.split(',') {
        cmd.env(v, cli_in(v, db).0);
    }
    for v in ["SystemRoot", "LLVM_PROFILE_FILE"] {
        if let Some(val) = std::env::var_os(v) {
            cmd.env(v, val);
        }
    }
    let pf = ["--timing-profile", "reasoning-bounded-pro-v2"];
    let args = cmd.args(["m1-run", "--input", ip.to_str().unwrap()]);
    let out = args.args(pf).output().unwrap();
    let _ = std::fs::remove_file(&ip);
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn d_cli_fixture_path_and_stock_http_probe_persist_effect_and_event() {
    let _g = ensure_0043();
    let (owned, db) = prepare_cli_db();
    let (q, run_id) = seed_cli_run(&db);
    let _srv = fixture::Server::start("127.0.0.1:18083", srv_reply);
    run_m1_cli(&db, run_id, &q);
    let mut bcli = cli_in("DW_INFERENCE_BROKER_DATABASE_URL", &db).1;
    assert_eq!(cnt(&mut bcli, run_id), (1, 1, 1, 1));
    let sql = "SELECT r.admitted,r.capability_id,r.target,f.status,e.kind,e.payload FROM execution.action_requests r JOIN execution.action_effects f USING (request_id) JOIN trajectory.campaign_events e ON e.run_id=r.run_id WHERE r.run_id=$1";
    let row = bcli.query_one(sql, &[&run_id]).unwrap();
    let got: (bool, &str, &str) = (row.get(0), row.get(1), row.get(2));
    assert_eq!(got, (true, "http_probe", H));
    let g2: (&str, &str) = (row.get(3), row.get(4));
    assert_eq!(g2, ("succeeded", "EFFECT"));
    assert_eq!(row.get::<_, Value>(5)["dispatch_granted"], false);
    let (r2, e2, c2) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let ins = "INSERT INTO execution.campaign_runs (run_id,engagement_id,campaign_id,execution_mode,status,budget_steps) VALUES ($1,$2,$3,'lab','active',5)";
    native::admin().execute(ins, &[&r2, &e2, &c2]).unwrap();
    let mut st = state(r2, e2, c2);
    st.execution_mode = ExecutionMode::Lab;
    let (stock, mut store) = (Broker::new(stock_registry()), PgBrokerStore::new(bc()));
    let ph = r#"{"approved_path":"/health","port":443,"method":"HEAD"}"#;
    let px = r#"{"approved_path":"/","extra":1}"#;
    let mut chk = |t: &str, ps: &str, k: &str| {
        let r = raw(r2, "http_probe", t, pj(ps), k);
        matches!(
            stock.dispatch(&mut store, &mut st, r).unwrap(),
            Eff::Succeeded(_)
        )
    };
    assert!(chk("WWW.EXAMPLE.INVALID.", ph, "d1"));
    assert!(!chk("tlsfail.example.invalid", P0, "d2"));
    assert!(!chk("failboth.example.invalid", P0, "d3"));
    assert!(!chk(H, px, "d4"));
    if let Some(o) = owned {
        o.finish().unwrap();
    }
}

type R = RawReq;
type A = AReq;
type V = Value;
struct CommitFaultStore(PgBrokerStore);
impl BrokerStore for CommitFaultStore {
    fn record_refused_request(&mut self, r: &R, t: &str, s: &str, k: &str, p: &V) -> Res<()> {
        self.0.record_refused_request(r, t, s, k, p)
    }
    fn reserve_admitted_request(&mut self, r: &A, rp: &V) -> Res<ReserveOutcome> {
        self.0.reserve_admitted_request(r, rp)
    }
    fn record_effect_and_event(&mut self, _: &A, _: Uuid, _: &Eff, _: &V, _: &V) -> Res<()> {
        Err(Fail::Store("commit_unknown"))
    }
}
