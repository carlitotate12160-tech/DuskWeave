//! Target-specific public HTTPS admission fixtures, overlay and catalog helpers.
#![allow(dead_code)]

use crate::native;
use duskweave::Fail;
use duskweave::m1_autonomous_context::{AutonomousContext, RunContextBinding};
use duskweave::m1_context::https_loop;
use duskweave::m1_https::VERSION_HTTPS_LOOP;
use duskweave::m1_inference_profile::{
    HTTPS_PUBLIC_RUN_PROFILE, PRO_V2_PROFILE, PRO_V2_TIMING_PROFILE,
};
use duskweave::m1_reasoning::inference::{Provider, Received, Usage};
use duskweave::m1_reasoning::inference_intent;
use duskweave::m1_reasoning::postgres_terrain::TerrainBasis;
use duskweave::m1_reasoning::proposal::{self, ProposalBasis, RecordingPremises};
use duskweave::m1_reasoning::request::BoundCall;
use duskweave::m1_run::RunRequest;
use duskweave::mission::{CampaignId, EngagementId, OperationId};
use duskweave::postgres_m1_run::PgRunStore;
use duskweave::postgres_mission::{PgAllocator, PgContextReader, PgMissionStore};
use duskweave::postgres_trajectory::PgTrajectory;
use postgres::Client;
use postgres::error::SqlState;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::Instant;
use uuid::Uuid;

pub(crate) const PUBLIC_RECIPIENT: &str = "https://api.deepseek.com/responses";
pub(crate) const PUBLIC_RESOLVER: &str = "1.1.1.1";
pub(crate) const PUBLIC_HOST: &str = "probe.example.invalid";
pub(crate) const PUBLIC_DOMAIN: &str = "example.invalid";
pub(crate) const BROKER: &str = "DW_INFERENCE_BROKER_DATABASE_URL";

pub(crate) const SQL_0039: &str = include_str!("../../migrations/0039_https_provider_fixture.sql");
pub(crate) const SQL_0040: &str = include_str!("../../migrations/0040_https_public_admission.sql");

pub(crate) const NINE_FUNCTIONS: &[(&str, bool, &str, bool)] = &[
    ("execution.inference_profile_matches", false, "i", true),
    ("execution.run_start", true, "v", true),
    ("execution.inference_window_ms", true, "v", true),
    ("execution.genai_binding_valid", true, "s", false),
    ("execution.assert_successor_pack", false, "i", false),
    ("execution.assert_autonomous_pack", true, "v", false),
    ("cognition.successor_reasoning_identity", true, "s", false),
    ("execution.run_current", true, "v", true),
    ("execution.run_summary_without_diagnostics", true, "v", true),
];

pub(crate) const SPECIAL_CANONICAL_RESOLVERS: &str = "\
    0.0.0.0 10.0.0.1 100.64.0.1 127.0.0.1 169.254.1.1 172.16.0.1 \
    192.0.0.1 192.0.2.53 192.31.196.0 192.31.196.255 192.52.193.0 \
    192.52.193.255 192.88.99.1 192.168.1.1 192.175.48.0 192.175.48.255 \
    198.18.0.1 198.51.100.10 203.0.113.1 224.0.0.1";
pub(crate) const NONCANONICAL_RESOLVERS: &str = "01.1.1.1 1.1.1.1/32";
pub(crate) const ADJACENT_GLOBAL_RESOLVERS: &str = "\
    1.1.1.1 8.8.8.8 192.31.195.255 192.31.197.0 \
    192.52.192.255 192.52.194.0 192.175.47.255 192.175.49.0";

pub(crate) fn assert_db_raise(err: postgres::Error, expected_msg: &str, ctx: &str) {
    let db = err
        .as_db_error()
        .unwrap_or_else(|| panic!("{ctx}: expected PostgreSQL error, got non-db error"));
    let (code, msg) = (db.code(), db.message());
    assert_eq!(
        code,
        &SqlState::RAISE_EXCEPTION,
        "{ctx}: SQLSTATE {} ({msg})",
        code.code()
    );
    assert_eq!(msg, expected_msg, "{ctx}: unexpected PostgreSQL message");
}

pub(crate) fn assert_db_check(err: postgres::Error, allowed: &[&str], ctx: &str) {
    let db = err
        .as_db_error()
        .unwrap_or_else(|| panic!("{ctx}: expected PostgreSQL CHECK error, got non-db error"));
    let code = db.code();
    assert_eq!(
        code,
        &SqlState::CHECK_VIOLATION,
        "{ctx}: SQLSTATE {}",
        code.code()
    );
    let constraint = db
        .constraint()
        .unwrap_or_else(|| panic!("{ctx}: missing CHECK constraint"));
    assert!(
        allowed.contains(&constraint),
        "{ctx}: unexpected CHECK {constraint}"
    );
}

pub(crate) fn bind_public_d1_input(
    runs: &mut PgRunStore,
    req: &RunRequest,
    d1: Uuid,
) -> (https_loop::PreparedHttpsLoop, String) {
    let e = req.context.mission.engagement_id.0;
    let c = req.context.mission.campaign_id.0;
    let lb = req.live_binding.as_ref().expect("public live_binding");
    let auto = AutonomousContext {
        binding: RunContextBinding {
            engagement_id: EngagementId(e),
            campaign_id: CampaignId(c),
            run_profile: HTTPS_PUBLIC_RUN_PROFILE.into(),
            execution_mode: "live".into(),
            inference_profile: Some(PRO_V2_PROFILE.into()),
            release_sha256: lb.release_sha256.clone(),
            qualification_ref: lb.qualification_ref,
        },
        predecessor: None,
    };
    let mut reader = PgContextReader::new(broker());
    let prep = https_loop::prepare(
        &mut reader,
        &req.context,
        OperationId(d1),
        req.run_id,
        &auto,
    )
    .expect("public https_loop::prepare");
    let input_hash = sha256_hex(&serde_json::to_vec(&req.context).unwrap());
    runs.bind_https_input(
        e,
        c,
        d1,
        req.run_id,
        &input_hash,
        &prep.endpoint_map,
        prep.prepared.utf8().as_bytes(),
    )
    .unwrap();
    (prep, input_hash)
}

pub(crate) const ALL_ROLES: &[&str] = &[
    "dw_runtime",
    "dw_m1_broker",
    "dw_m1_cognition",
    "dw_m1_terrain",
    "dw_m1_trajectory",
    "dw_m1_stop_writer",
];

pub(crate) fn uid(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

pub(crate) fn sample_release() -> String {
    "a".repeat(64)
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub(crate) fn broker() -> Client {
    native::client(BROKER)
}

pub(crate) fn db_now_ms(c: &mut Client) -> i64 {
    c.query_one(
        "SELECT floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint",
        &[],
    )
    .unwrap()
    .get(0)
}

pub(crate) fn public_live_binding(qref: Uuid, release: &str, resolver: &str) -> Value {
    json!({
        "qualification_ref": qref,
        "release_sha256": release,
        "resolver_ipv4": resolver,
    })
}

pub(crate) fn public_registration_json(
    eng: Uuid,
    cmp: Uuid,
    qref: Uuid,
    release: &str,
    now_s: i64,
) -> Value {
    let mut reg = crate::lab_support::lab_registration_json(eng, cmp, qref, release, now_s);
    let asset = reg["included_assets"][0].clone();
    reg["starts_at"] = json!(now_s - 120);
    reg["ends_at"] = json!(now_s + 3600);
    let mp = &mut reg["m1_permission"];
    mp["ct_base_domain"] = json!(PUBLIC_DOMAIN);
    mp["resolver_ipv4"] = json!(PUBLIC_RESOLVER);
    mp["discovery_rules"] = json!([{"label_suffix": PUBLIC_DOMAIN}]);
    mp["contact_rules"] = json!([{
        "asset_ref": asset,
        "rule": {"exact": PUBLIC_HOST},
        "priority": 1
    }]);
    mp["starts_at"] = json!(now_s - 90);
    mp["ends_at"] = json!(now_s + 3500);
    let ip = &mut reg["m1_inference_permission"];
    ip["version"] = json!(VERSION_HTTPS_LOOP);
    ip["run_profile"] = json!(HTTPS_PUBLIC_RUN_PROFILE);
    ip["execution_mode"] = json!("live");
    ip["profile"] = json!(PRO_V2_PROFILE);
    ip["recipient"] = json!(PUBLIC_RECIPIENT);
    ip["live_binding"] = public_live_binding(qref, release, PUBLIC_RESOLVER);
    ip["starts_at"] = json!(now_s - 90);
    ip["ends_at"] = json!(now_s + 3500);
    reg
}

pub(crate) fn public_run_request_json(
    reg: &Value,
    run_id: Uuid,
    qref: Uuid,
    release: &str,
    deadline_ms: i64,
) -> Value {
    let mut req = crate::lab_support::lab_run_request_json(reg, run_id, qref, release, deadline_ms);
    req["run_profile"] = json!(HTTPS_PUBLIC_RUN_PROFILE);
    req["inference_profile"] = json!(PRO_V2_PROFILE);
    req["live_binding"] = public_live_binding(qref, release, PUBLIC_RESOLVER);
    req["seed_names"][0]["name"] = json!(PUBLIC_HOST);
    req
}

pub(crate) fn public_context_pack_json(
    eng: Uuid,
    cmp: Uuid,
    dec: Uuid,
    perm: Uuid,
    qref: Uuid,
    release: &str,
) -> Value {
    let mut pack = crate::lab_support::sample_lab_context_pack(eng, cmp, dec, perm, qref);
    pack["run_profile"] = json!(HTTPS_PUBLIC_RUN_PROFILE);
    pack["inference_profile"] = json!(PRO_V2_PROFILE);
    pack["qualification_purpose"] = json!("LIVE");
    pack["live_binding"] = public_live_binding(qref, release, PUBLIC_RESOLVER);
    pack
}

pub(crate) fn defer_proposal_json() -> Value {
    json!({
        "version": VERSION_HTTPS_LOOP,
        "hypothesis": "Public HTTPS admission D1 evaluates initial mission premise without external acquisition.",
        "considered_alternative": "Defer rather than issue live DNS or HTTPS validation before effect admission.",
        "references": ["mission", "asset_0"],
        "expected_observation": "No external observation requested while deferring in admission-only slice.",
        "falsifying_observation": "Unavailable mission authority or invalid context binding.",
        "uncertainty": "No live target DNS or HTTPS evidence exists yet for asset_0.",
        "rationale": "Defer cleanly under closed public HTTPS admission boundaries.",
        "next_intent": {
            "category": "defer",
            "references": ["mission", "asset_0"],
            "manifest_reference": Value::Null,
            "dependency_refresh": "none"
        }
    })
}

pub(crate) fn register_campaign(reg: &Value) -> duskweave::Res<()> {
    let mut allocator = PgAllocator::new(native::client("DW_TEST_DATABASE_URL"));
    let mut mission = PgMissionStore::new(native::client("DW_TEST_DATABASE_URL"));
    let mut history = PgTrajectory::new(native::client("DW_TEST_DATABASE_URL"));
    let bytes = serde_json::to_vec(reg).map_err(|_| Fail::Input("invalid_registration"))?;
    let input = duskweave::input::parse_register(&bytes)?;
    let op = duskweave::registration::prepare_operation(&mut allocator)?;
    let receipt =
        duskweave::registration::register(&mut allocator, &mut mission, &mut history, op, &input)?;
    assert_eq!(
        receipt.history,
        duskweave::trajectory::HistoryStatus::Completed
    );
    Ok(())
}

pub(crate) fn seed_qual(
    a: &mut Client,
    qref: Uuid,
    run_profile: &str,
    purpose: &str,
    resolver: &str,
    release: &str,
    window: (i64, i64),
) -> Result<u64, postgres::Error> {
    let hex = "b".repeat(64);
    let ip: std::net::IpAddr = resolver.parse().unwrap();
    a.execute(
        "INSERT INTO execution.live_qualifications
         (qualification_ref,run_profile,purpose,release_sha256,launcher_sha256,
          capture_sha256,exporter_sha256,image_digest,manifest_sha256,boot_id,
          resolver_ipv4,valid_from_ms,valid_until_ms)
         VALUES ($1,$2,$3,$4,$5,$5,$5,$6,$5,$7,$8,$9,$10)",
        &[
            &qref,
            &run_profile,
            &purpose,
            &release,
            &hex,
            &format!("sha256:{hex}"),
            &uid(0x1111),
            &ip,
            &window.0,
            &window.1,
        ],
    )
}

pub(crate) fn seed_public_qual(a: &mut Client, qref: Uuid, release: &str) -> (i64, i64) {
    let now = db_now_ms(a);
    let window = (now - 60_000, now + 3_600_000);
    seed_qual(
        a,
        qref,
        HTTPS_PUBLIC_RUN_PROFILE,
        "LIVE",
        PUBLIC_RESOLVER,
        release,
        window,
    )
    .expect("seed public LIVE qualification");
    window
}

pub(crate) fn expected_fn_sha256(sql: &str, name: &str) -> String {
    let normalized = sql.replace("\r\n", "\n");
    let head = format!("CREATE OR REPLACE FUNCTION {name}(");
    let start = normalized
        .find(&head)
        .unwrap_or_else(|| panic!("missing {name}"));
    let marker = normalized[start..].find("AS $$").expect("AS $$") + start + 5;
    let end = normalized[marker..].find("$$;").expect("$$;") + marker;
    sha256_hex(&normalized.as_bytes()[marker..end])
}

pub(crate) fn catalog_row(a: &mut Client, qualified: &str) -> postgres::Row {
    let (ns, name) = qualified.split_once('.').unwrap();
    let sql = "SELECT p.prosecdef, p.provolatile::text, coalesce(p.proconfig, ARRAY[]::text[]), \
               has_function_privilege('public', p.oid, 'EXECUTE'), p.proowner, p.oid, \
               encode(sha256(convert_to(replace(p.prosrc, E'\\r\\n', E'\\n'), 'UTF8')), 'hex'), \
               p.prosrc ~ '(^|[^.])\\mpg_roles\\M' \
               FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
               WHERE n.nspname = $1 AND p.proname = $2";
    a.query_one(sql, &[&ns, &name]).unwrap()
}

pub(crate) fn can_exec(a: &mut Client, role: &str, oid: u32) -> bool {
    a.query_one(
        "SELECT has_function_privilege($1, $2::oid, 'EXECUTE')",
        &[&role, &oid],
    )
    .unwrap()
    .get(0)
}

pub(crate) fn is_at_0040(a: &mut Client) -> bool {
    let sha: String = catalog_row(a, "execution.run_start").get(6);
    sha == expected_fn_sha256(SQL_0040, "execution.run_start")
}

pub(crate) fn is_at_0039(a: &mut Client) -> bool {
    let sha: String = catalog_row(a, "execution.run_start").get(6);
    sha == expected_fn_sha256(SQL_0039, "execution.run_start")
}

pub(crate) fn ensure_0039_then_0040(a: &mut Client) -> (bool, bool) {
    if is_at_0040(a) {
        return (false, false);
    }
    let applied_0039 = if is_at_0039(a) {
        false
    } else {
        a.batch_execute(SQL_0039).expect("apply exact 0039 overlay");
        assert!(is_at_0039(a));
        true
    };
    a.batch_execute(SQL_0040).expect("apply exact 0040 overlay");
    assert!(is_at_0040(a));
    (applied_0039, true)
}

pub(crate) fn assert_all_nine_functions_0040(a: &mut Client) {
    let reference_owner: u32 = catalog_row(a, "execution.run_record").get(4);
    for &(qualified, secdef, volatility, broker_exec) in NINE_FUNCTIONS {
        let row = catalog_row(a, qualified);
        let cfg: Vec<String> = row.get(2);
        let oid: u32 = row.get(5);
        assert_eq!(row.get::<_, bool>(0), secdef, "{qualified} secdef");
        assert_eq!(row.get::<_, String>(1), volatility, "{qualified} vol");
        assert!(
            cfg.iter().any(|c| c == "search_path=pg_catalog, pg_temp"),
            "{qualified} search_path={cfg:?}"
        );
        assert!(!row.get::<_, bool>(3), "{qualified} PUBLIC EXECUTE");
        assert_eq!(row.get::<_, u32>(4), reference_owner, "{qualified} owner");
        assert!(!row.get::<_, bool>(7), "{qualified} unqualified pg_roles");
        assert_eq!(
            row.get::<_, String>(6),
            expected_fn_sha256(SQL_0040, qualified),
            "{qualified} body sha256"
        );
        for role in ALL_ROLES {
            let expected = broker_exec && *role == "dw_m1_broker";
            assert_eq!(
                can_exec(a, role, oid),
                expected,
                "{role} execute on {qualified}"
            );
        }
    }
}

pub(crate) struct HttpsLoopBasis(pub TerrainBasis);

impl ProposalBasis for HttpsLoopBasis {
    fn reference_eligible(&self, r: &str) -> bool {
        self.0.reference_eligible(r)
    }
    fn manifest_eligible(&self, r: &str) -> bool {
        self.0.manifest_eligible(r)
    }
    fn current_authority_and_premises(&mut self) -> Result<(), &'static str> {
        self.0.current_authority_and_premises()
    }
    fn before_provider_release(&mut self) -> Result<(), &'static str> {
        self.0.before_provider_release()
    }
    fn current_authority_for_references(&mut self, refs: &[String]) -> Result<(), &'static str> {
        self.0.current_authority_for_references(refs)
    }
    fn safe_explanation(&self, text: &str) -> bool {
        self.0.safe_explanation(text)
    }
    fn recording_premises(&mut self) -> Result<RecordingPremises, &'static str> {
        self.0.recording_integrity()
    }
    fn expected_proposal_version(&self) -> &'static str {
        VERSION_HTTPS_LOOP
    }
}

pub(crate) struct SyntheticDeferProvider {
    pub calls: usize,
    pub last_gen_bytes: usize,
    pub last_digest: String,
    pub last_call_id: Option<Uuid>,
}

impl Provider for SyntheticDeferProvider {
    fn prepare(&mut self, call: &BoundCall, _deadline: Instant) -> Result<(), &'static str> {
        let intent = inference_intent::verify(call)?;
        assert_eq!(intent["version"], "dw-inference-intent-v1");
        assert_eq!(intent["profile"], PRO_V2_PROFILE);
        assert_eq!(intent["recipient"], PUBLIC_RECIPIENT);
        assert_eq!(intent["model"], "deepseek-v4-pro");
        assert_eq!(intent["run_profile"], HTTPS_PUBLIC_RUN_PROFILE);
        assert_eq!(intent["execution_mode"], "live");
        assert_eq!(intent["qualification_purpose"], "LIVE");
        assert_eq!(intent["timing_profile"], PRO_V2_TIMING_PROFILE);
        assert_eq!(intent["live_binding"]["resolver_ipv4"], PUBLIC_RESOLVER);
        self.last_gen_bytes = call.configuration.len();
        self.last_digest = call.digest.clone();
        self.last_call_id = intent["call_id"]
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok());
        Ok(())
    }

    fn call(
        &mut self,
        _call: &BoundCall,
        _deadline: Instant,
        basis: &mut dyn ProposalBasis,
        release: &mut dyn FnMut() -> Result<(), &'static str>,
    ) -> Result<Received, &'static str> {
        release()?;
        self.calls += 1;
        let raw = serde_json::to_vec(&defer_proposal_json()).unwrap();
        Ok(Received {
            admission: proposal::admit(&raw, basis),
            usage: Usage {
                input_tokens: Some(180),
                output_tokens: Some(110),
                reasoning_tokens: Some(25),
                response_bytes: raw.len(),
                wall_time_ms: 15,
                requested_model: "deepseek-v4-pro",
                reported_model: Some("deepseek-v4-pro".into()),
            },
            accounting_confirmed: true,
        })
    }
}
