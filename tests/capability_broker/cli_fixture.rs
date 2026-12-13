//! Real `duskweave m1-run` entrypoint reachability for the brokered fixture HTTPS HEAD.
use super::{H, P0, bc, cnt, ensure_0043, native, pj, raw, state};
use crate::{db_support, fixture, terrain, upgrade_db};
use duskweave::{
    Fail,
    capability::{
        ActionEffect as Eff, Broker, ExecutionMode,
        adapters::{PgBrokerStore, lookup_campaign_run, stock_registry},
    },
    postgres_mission::{PgAllocator, PgMissionStore},
    postgres_trajectory::PgTrajectory,
};
use postgres::{Client, NoTls};
use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Output};
use uuid::Uuid;

const NI_DNS: &str = r#"{"category":"observe_more","references":["mission","asset_0"],"manifest_reference":"dns_udp","dependency_refresh":"none","view_request":null}"#;
const NI_H: &str = r#"{"category":"validate","references":["asset_0","endpoint_0"],"manifest_reference":"https-head-v1","dependency_refresh":"none"}"#;
const NI_RET: &str = r#"{"category":"retain","references":["asset_0","https_0"],"manifest_reference":null,"dependency_refresh":"none"}"#;

const STOP_WRITER: &str = "DO $$ BEGIN IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname='dw_m1_stop_writer') THEN CREATE ROLE dw_m1_stop_writer NOLOGIN NOSUPERUSER NOBYPASSRLS; END IF; END $$;";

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
    // `0024` grants to this cluster-wide group; bootstrap below `0030` never creates it.
    adm.batch_execute(STOP_WRITER).unwrap();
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

/// Child DSN for database `db`, from either DSN form the operator environment may use.
fn with_dbname(raw: &str, db: &str) -> String {
    // Both forms take a later `dbname` over an earlier one, however the first was spelled.
    let uri = ["postgres://", "postgresql://"]
        .iter()
        .any(|scheme| raw.starts_with(scheme));
    let sep = match (uri, raw.ends_with(['?', '&']), raw.contains('?')) {
        (false, ..) => " ",
        (_, true, _) => "",
        (_, _, true) => "&",
        _ => "?",
    };
    format!("{raw}{sep}dbname={db}")
}

fn cli_in(var: &str, db: &str) -> (String, Client) {
    let dsn = with_dbname(&std::env::var(var).unwrap(), db);
    let config: postgres::Config = dsn.parse().unwrap();
    (dsn, config.connect(NoTls).unwrap())
}

fn seed_cli_run(db: &str, slot: u128, register_run: bool) -> (Value, Uuid) {
    let (e, c) = db_support::scope(slot);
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
    if register_run {
        let sql = "INSERT INTO execution.campaign_runs (run_id,engagement_id,campaign_id,execution_mode,status,budget_steps) VALUES ($1,$2,$3,'fixture','active',200)";
        admin.execute(sql, &[&run_id, &e.0, &c.0]).unwrap();
    }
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

fn run_m1_cli(db: &str, run_id: Uuid, q: &Value) -> Output {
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
    out
}

#[test]
fn d_cli_fixture_path_records_one_outcome_and_stock_probe_follows_endpoint_map() {
    let _g = ensure_0043();
    let (owned, db) = prepare_cli_db();
    let (q, run_id) = seed_cli_run(&db, 0xb901, true);
    let _srv = fixture::Server::start("127.0.0.1:18083", srv_reply);
    let out = run_m1_cli(&db, run_id, &q);
    assert!(out.status.success(), "{out:?}");
    let mut bcli = cli_in("DW_INFERENCE_BROKER_DATABASE_URL", &db).1;
    assert_eq!(cnt(&mut bcli, run_id), (1, 1, 1, 1));
    let sql = "SELECT r.admitted,r.capability_id,r.target,f.status,e.kind,e.payload,f.detail_jsonb,r.request_id,r.params_jsonb->>'ipv4' FROM execution.action_requests r JOIN execution.action_effects f USING (request_id) JOIN trajectory.campaign_events e ON e.run_id=r.run_id WHERE r.run_id=$1";
    let row = bcli.query_one(sql, &[&run_id]).unwrap();
    let got: (bool, &str, &str) = (row.get(0), row.get(1), row.get(2));
    assert_eq!(got, (true, "http_probe", H));
    let g2: (&str, &str, Option<&str>) = (row.get(3), row.get(4), row.get(8));
    assert_eq!(g2, ("failed", "EFFECT", Some("198.51.100.10")));
    assert_eq!(row.get::<_, Value>(5)["dispatch_granted"], false);
    assert_eq!(row.get::<_, Value>(6)["error"], "connection_failed");
    let attempt: Uuid = row.get(7);
    let hist = "SELECT result_payload->>'outcome' FROM execution.fixture_https_results WHERE run_id=$1 AND attempt=$2";
    let fx = upgrade_db::admin_in(&db)
        .query_one(hist, &[&run_id, &attempt])
        .unwrap();
    assert_eq!(fx.get::<_, &str>(0), "connection_failed");
    stock_probe_endpoint_map();
    if let Some(o) = owned {
        o.finish().unwrap();
    }
}

fn stock_probe_endpoint_map() {
    let (r2, e2, c2) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let ins = "INSERT INTO execution.campaign_runs (run_id,engagement_id,campaign_id,execution_mode,status,budget_steps) VALUES ($1,$2,$3,'lab','active',9)";
    native::admin().execute(ins, &[&r2, &e2, &c2]).unwrap();
    let mut st = state(r2, e2, c2);
    st.execution_mode = ExecutionMode::Lab;
    let (stock, mut store) = (Broker::new(stock_registry()), PgBrokerStore::new(bc()));
    let cases = [
        ("WWW.EXAMPLE.INVALID.", "11", "succeeded"),
        (H, "10", "connection_failed"),
        ("tlsfail.example.invalid", "10", "tls_failed"),
        ("tlsfail.example.invalid", "11", "succeeded"),
        ("failboth.example.invalid", "11", "connection_failed"),
    ];
    for (i, (tgt, octet, want)) in cases.into_iter().enumerate() {
        let params = json!({"approved_path":"/health","port":443,"method":"HEAD","ipv4":format!("198.51.100.{octet}")});
        let r = raw(r2, "http_probe", tgt, params, &format!("d-{i}"));
        let got = match stock.dispatch(&mut store, &mut st, r).unwrap() {
            Eff::Succeeded(_) => "succeeded".to_owned(),
            Eff::Failed(code) => code,
            other => format!("{other:?}"),
        };
        assert_eq!(got, want, "{tgt} {octet}");
    }
    let no_endpoint = raw(r2, "http_probe", H, pj(P0), "d-noip");
    let got = stock.dispatch(&mut store, &mut st, no_endpoint).unwrap();
    assert_eq!(got, Eff::Refused("invalid_capability_params".into()));
}

#[test]
fn l_cli_unregistered_campaign_run_is_run_not_found_and_writes_nothing() {
    let _g = ensure_0043();
    let (owned, db) = prepare_cli_db();
    let (q, run_id) = seed_cli_run(&db, 0xb902, false);
    let _srv = fixture::Server::start("127.0.0.1:18083", srv_reply);
    let out = run_m1_cli(&db, run_id, &q);
    assert!(!out.status.success(), "{out:?}");
    // The parent drops the child's category: assert it at the lookup, and the phase here.
    let mut child_conn = cli_in("DW_INFERENCE_BROKER_DATABASE_URL", &db).1;
    let got = lookup_campaign_run(&mut child_conn, run_id);
    assert_eq!(got, Err(Fail::State("run_not_found")));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains(r#""phase":"acquisition_two","steps""#),
        "{out:?}"
    );
    let count = "SELECT (SELECT count(*) FROM execution.action_requests WHERE run_id=$1)+(SELECT count(*) FROM trajectory.campaign_events WHERE run_id=$1)+(SELECT count(*) FROM execution.fixture_https_results WHERE run_id=$1)";
    let row = upgrade_db::admin_in(&db)
        .query_one(count, &[&run_id])
        .unwrap();
    assert_eq!(row.get::<_, i64>(0), 0, "{out:?}");
    if let Some(o) = owned {
        o.finish().unwrap();
    }
}

#[test]
fn n_child_dsn_rebinds_the_database_for_uri_and_keyword_forms() {
    for raw in [
        "postgres://u:p%40w@127.0.0.1:5432/primary",
        "postgresql://u@127.0.0.1/primary?connect_timeout=5",
        "postgres://u@127.0.0.1/%70rimary",
        "postgres://u@127.0.0.1/primary?",
        "postgres://u@127.0.0.1/primary?connect_timeout=5&",
        "host=127.0.0.1 port=5432 user=u dbname=primary",
    ] {
        let config: postgres::Config = with_dbname(raw, "owned").parse().unwrap();
        assert_eq!(config.get_dbname(), Some("owned"), "{raw}");
    }
}
