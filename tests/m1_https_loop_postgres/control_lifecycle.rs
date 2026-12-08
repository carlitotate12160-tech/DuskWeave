use crate::https_support;
use crate::run_support;
use crate::terrain::terrain_support::{self, native};
use duskweave::mission::{CampaignId, EngagementId};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use uuid::Uuid;

struct TempFile(PathBuf);
impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct OwnedControlRoot(PathBuf);
impl Drop for OwnedControlRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write_json(tag: &str, value: &Value) -> TempFile {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "dw-hl-ctrl-{tag}-{}-{stamp}.json",
        std::process::id()
    ));
    std::fs::write(&path, serde_json::to_vec(value).unwrap()).unwrap();
    TempFile(path)
}

fn run_json(root: &Path, args: &[&str]) -> (bool, Value, String, String) {
    let out = run_support::command()
        .env("DW_M1_RUN_CONTROL_ROOT", root)
        .args(args)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let receipt = stdout
        .lines()
        .find(|line| line.starts_with('{'))
        .and_then(|line| serde_json::from_str::<Value>(line).ok())
        .unwrap_or_else(|| json!({ "stdout": stdout.trim(), "stderr": stderr.trim() }));
    (out.status.success(), receipt, stdout, stderr)
}

fn two_asset_campaign(slot: u128) -> (Value, EngagementId, CampaignId) {
    let asset_a = Uuid::from_u128(0x21);
    let asset_b = Uuid::from_u128(0x22);
    let mut q = https_support::registered_with(slot, |raw| {
        raw["included_assets"] = json!([asset_a, asset_b]);
        raw["m1_permission"]["contact_rules"] = json!([
            {"asset_ref": asset_a, "rule": {"exact": "www.example.invalid"}, "priority": 1},
            {"asset_ref": asset_b, "rule": {"exact": "side.example.invalid"}, "priority": 2}
        ]);
    });
    q["context"]["candidates"]
        .as_array_mut()
        .unwrap()
        .truncate(1);
    q["seed_names"].as_array_mut().unwrap().truncate(1);
    assert_eq!(q["seed_names"][0]["name"], json!("www.example.invalid"));
    let m = &q["context"]["mission"];
    let e = EngagementId(Uuid::parse_str(m["engagement_id"].as_str().unwrap()).unwrap());
    let c = CampaignId(Uuid::parse_str(m["campaign_id"].as_str().unwrap()).unwrap());
    (q, e, c)
}

fn terrain_b_json(e: EngagementId, c: CampaignId, perceived_at: i64, rev: u32) -> Value {
    let mut req = terrain_support::dns_request_json(e, c, perceived_at);
    req["subject_name"] = json!("side.example.invalid");
    req["asset_ref"] = json!(Uuid::from_u128(0x22));
    req["expected_claim_revision"] = json!(rev);
    req
}

fn pg_now_s() -> i64 {
    native::admin()
        .query_one(
            "SELECT floor(extract(epoch FROM clock_timestamp()))::bigint",
            &[],
        )
        .unwrap()
        .get(0)
}

#[ignore]
#[test]
fn completed_terrain_intake_under_shared_control_root_permits_new_m1_run() {
    let _guard = native::qualified_existing_db();
    let (_server, reqs) = https_support::start_server(|_pack| {
        https_support::proposal_json(
            "D1 defers cleanly under completed operator terrain.",
            json!(["asset_0"]),
            "defer",
            json!(["asset_0"]),
            None,
            "none",
        )
    });
    let (q, e, c) = two_asset_campaign(0xf201);
    let root = OwnedControlRoot(run_support::control_root());

    let dns_file = write_json("terrain", &terrain_b_json(e, c, pg_now_s() - 10, 0));
    let (ok_t, rec_t, out_t, err_t) = run_json(
        &root.0,
        &[
            "m1-terrain-record",
            "--input",
            dns_file.0.to_str().unwrap(),
            "--operation",
            "new",
        ],
    );
    assert!(
        ok_t,
        "m1-terrain-record failed: {rec_t} out={out_t} err={err_t}"
    );
    assert_eq!(rec_t["publication"], "committed");
    assert_eq!(rec_t["history"], "completed");
    assert!(rec_t.get("local_control").is_none(), "{rec_t}");

    let run_file = write_json("run", &q);
    let (ok_r, rec_r, out_r, err_r) = run_json(
        &root.0,
        &[
            "m1-run",
            "--input",
            run_file.0.to_str().unwrap(),
            "--timing-profile",
            "reasoning-bounded-pro-v2",
        ],
    );
    assert!(ok_r, "m1-run failed: {rec_r} out={out_r} err={err_r}");
    assert_eq!(rec_r["status"], "deferred");
    assert_eq!(rec_r["decision_count"], 1);
    assert_eq!(rec_r["decision_history_count"], 1);
    assert_eq!(rec_r["dns_effect_count"], 0);
    assert_eq!(rec_r["head_effect_count"], 0);
    assert_eq!(reqs.lock().unwrap().len(), 1);
    assert!(
        !root
            .0
            .join(format!("{}.{}.campaign-stop", e.0, c.0))
            .exists(),
        "completed Terrain intake must not create a permanent campaign-stop marker"
    );
    let run_id = Uuid::parse_str(q["run_id"].as_str().unwrap()).unwrap();
    let row = native::admin()
        .query_one(
            "SELECT (SELECT count(*) FROM execution.https_loop_steps WHERE run_id=$1 AND status='completed'), \
             (SELECT count(*) FROM trajectory.reasoning_history th JOIN execution.https_loop_steps s ON s.decision_id=th.operation_id WHERE s.run_id=$1), \
             (SELECT count(*) FROM execution.fixture_dns_attempts WHERE run_id=$1), \
             (SELECT count(*) FROM execution.fixture_https_attempts WHERE run_id=$1)",
            &[&run_id],
        )
        .unwrap();
    assert_eq!(
        (
            row.get::<_, i64>(0),
            row.get::<_, i64>(1),
            row.get::<_, i64>(2),
            row.get::<_, i64>(3)
        ),
        (1, 1, 0, 0)
    );
}
