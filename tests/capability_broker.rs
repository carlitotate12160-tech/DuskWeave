//! Contract, failure-taxonomy, privilege, and CLI-fixture reachability tests for DW-M1-R1a.
#[path = "capability_broker/cli_fixture.rs"]
mod cli_fixture;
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
    postgres_mission::qualify_runtime,
};
use postgres::Client;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, MutexGuard, Once};
use terrain::terrain_support::native;
use uuid::Uuid;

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
    fn validate_params(&self, _: &Value) -> Res<()> {
        Ok(())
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
        "INSERT INTO execution.action_requests (request_id,run_id,capability_id,idempotency_key,admitted,refused_reason) VALUES (gen_random_uuid(),'{id}','http_probe','x',false,'y')"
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

/// Refused attempts keep safe identifiers only: no target, params or secret reference.
fn assert_closed_projection(run_id: Uuid, rows: i64) {
    let mut c = bc();
    let q = "SELECT (SELECT count(*) FROM execution.action_requests WHERE run_id=$1 AND NOT admitted AND target IS NULL AND params_jsonb IS NULL AND custody_secret_ref IS NULL),(SELECT count(*) FROM trajectory.campaign_events WHERE run_id=$1 AND NOT payload ? 'target'),(SELECT count(*) FROM (SELECT to_jsonb(r)::text AS t FROM execution.action_requests r WHERE run_id=$1 UNION ALL SELECT to_jsonb(e)::text FROM trajectory.campaign_events e WHERE run_id=$1) x WHERE t ILIKE '%sentinel%')";
    let r = c.query_one(q, &[&run_id]).unwrap();
    let got: (i64, i64, i64) = (r.get(0), r.get(1), r.get(2));
    assert_eq!(got, (rows, rows, 0));
}

#[test]
fn m_refused_and_prevalidation_content_is_never_persisted() {
    let _g = ensure_0043();
    let mut ctx = Ctx::new(0, 5);
    let id = ctx.st.run_id;
    let url = "https://user:sentinel@example.invalid/";
    let note = json!({"note":"sentinel"});
    let r = raw(id, "http_probe", url, note.clone(), "m-url");
    assert_eq!(ctx.disp(r).unwrap(), ref_d("target_out_of_scope"));
    assert_closed_projection(id, 1);
    let stock = Broker::new(stock_registry());
    let extra = json!({"approved_path":"/","ipv4":"198.51.100.11","extra":"sentinel"});
    let r = raw(id, "http_probe", H, extra, "m-params");
    let got = stock.dispatch(&mut ctx.store, &mut ctx.st, r).unwrap();
    assert_eq!(got, ref_d("invalid_capability_params"));
    let paths = ["/health?x=sentinel", "/health#sentinel", "/sentinel\t"];
    for (i, path) in paths.into_iter().enumerate() {
        let params = json!({"approved_path":path,"ipv4":"198.51.100.11"});
        let r = raw(id, "http_probe", H, params, &format!("m-path-{i}"));
        let got = stock.dispatch(&mut ctx.store, &mut ctx.st, r).unwrap();
        assert_eq!(got, ref_d("invalid_capability_params"), "{path:?}");
    }
    let stop = "UPDATE execution.campaign_runs SET stop_signal=true WHERE run_id=$1";
    native::admin().execute(stop, &[&id]).unwrap();
    let r = raw(id, "http_probe", H, note, "m-reserve");
    assert_eq!(ctx.disp(r).unwrap(), ref_d("stop_signal_active"));
    assert_eq!(ctx.calls.load(Ordering::SeqCst), 0);
    assert_closed_projection(id, 6);
}

type R = RawReq;
type A = AReq;
type V = Value;
struct CommitFaultStore(PgBrokerStore);
impl BrokerStore for CommitFaultStore {
    fn record_refused_request(&mut self, r: &R, s: &str, k: &str, p: &V) -> Res<()> {
        self.0.record_refused_request(r, s, k, p)
    }
    fn reserve_admitted_request(&mut self, r: &A, rp: &V) -> Res<ReserveOutcome> {
        self.0.reserve_admitted_request(r, rp)
    }
    fn record_effect_and_event(&mut self, _: &A, _: Uuid, _: &Eff, _: &V, _: &V) -> Res<()> {
        Err(Fail::Store("commit_unknown"))
    }
}
