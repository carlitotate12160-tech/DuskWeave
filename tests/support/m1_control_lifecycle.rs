use super::control_domain::Fail;
use super::control_domain::m1_run::RunRequest;
use super::control_domain::mission::{CampaignId, EngagementId};
use super::m1_run_control::premise::{
    PremiseState, STATE_VERSION, baseline_path, encode_record, load_baseline, load_state,
    lock_path, premise_dir, request_sha256, run_dir, state_path,
};
use super::m1_run_control::storage::lock_campaign;
use super::m1_run_control::{Binding, TerrainGuard};
use serde_json::json;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use uuid::Uuid;

#[path = "m1_control_publication.rs"]
mod publication;

pub(crate) struct OwnedRoot(pub(crate) PathBuf);
impl Drop for OwnedRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn private_root(tag: &str) -> OwnedRoot {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root =
        std::env::temp_dir().join(format!("dw-ctrl-life-{tag}-{}-{stamp}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    #[cfg(windows)]
    {
        let system = std::env::var_os("SystemRoot").unwrap();
        let script = "$ErrorActionPreference='Stop';$s=[Security.Principal.WindowsIdentity]::GetCurrent().User;\
            $a=New-Object Security.AccessControl.DirectorySecurity;$a.SetOwner($s);\
            $a.SetAccessRuleProtection($true,$false);\
            $a.AddAccessRule((New-Object Security.AccessControl.FileSystemAccessRule($s,'FullControl','ContainerInherit,ObjectInherit','None','Allow')));\
            Set-Acl -LiteralPath $env:DW_M1_RUN_CONTROL_ROOT -AclObject $a";
        let status =
            Command::new(Path::new(&system).join("System32/WindowsPowerShell/v1.0/powershell.exe"))
                .env_clear()
                .env("SystemRoot", system)
                .env("DW_M1_RUN_CONTROL_ROOT", &root)
                .args(["-NoProfile", "-NonInteractive", "-Command", script])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap();
        assert!(status.success());
    }
    OwnedRoot(root)
}

pub(crate) fn sample_request(e: EngagementId, c: CampaignId, run_id: Uuid) -> RunRequest {
    let asset = Uuid::from_u128(0x21);
    let perm = Uuid::from_u128(0x500);
    let raw = json!({
        "version": "m1_autonomous_run_request_v3",
        "run_id": run_id,
        "run_profile": "autonomous-dns-fixture-v2",
        "execution_mode": "controlled_fixture",
        "inference_profile": "fixture-genai-responses-v1",
        "deadline_at_ms": 1_800_000_000_000i64,
        "context": {
            "version": "m1_context_prepare_request_v1",
            "mission": {
                "version": "m1_inference_reservation_request_v1",
                "engagement_id": e,
                "campaign_id": c,
                "operator_ref": Uuid::from_u128(0x11),
                "expected_mission_revision": 1,
                "permission_id": perm,
                "goal_ref": Uuid::from_u128(0x13),
                "exercise_mode": "blind"
            },
            "candidates": [{"asset_ref": asset, "priority": "high"}]
        },
        "seed_names": [{"asset_ref": asset, "name": "www.example.invalid"}]
    });
    RunRequest::parse(&serde_json::to_vec(&raw).unwrap()).unwrap()
}

pub(crate) fn scope(seed: u128) -> (EngagementId, CampaignId, Uuid, Uuid) {
    (
        EngagementId(Uuid::from_u128(0x1000 + seed)),
        CampaignId(Uuid::from_u128(0x2000 + seed)),
        Uuid::from_u128(0x3000 + seed),
        Uuid::from_u128(0x4000 + seed),
    )
}

fn assert_unqualified<T>(res: Result<T, Fail>, label: &str) {
    assert!(
        matches!(res, Err(Fail::Config("run_control_unqualified"))),
        "expected run_control_unqualified for {label}"
    );
}

#[test]
fn create_once_sentinels_and_counter_overflow_refuse_cleanly() {
    let root = private_root("sentinel");
    let (e, c, r1, r2) = scope(2);
    let q1 = sample_request(e, c, r1);
    let q2 = sample_request(e, c, r2);

    assert_unqualified(
        Binding::qualify_with_root(&root.0, &q1),
        "qualify must not initialize",
    );
    assert!(!run_dir(&root.0, r1).exists());
    assert!(!premise_dir(&root.0, e, c).exists());

    std::fs::create_dir(premise_dir(&root.0, e, c)).unwrap();
    assert_unqualified(
        Binding::initialize_with_root(&root.0, &q1),
        "existing premise dir without state must refuse",
    );
    assert_unqualified(
        TerrainGuard::begin_with_root(&root.0, e, c),
        "existing premise dir without state must refuse terrain",
    );

    let (e2, c2, _, _) = scope(3);
    let q2_run = sample_request(e2, c2, r2);
    let _b = Binding::initialize_with_root(&root.0, &q2_run).unwrap();
    assert_unqualified(
        Binding::initialize_with_root(&root.0, &q2_run),
        "duplicate run init refuses",
    );
    std::fs::remove_file(baseline_path(&root.0, r2)).unwrap();
    assert_unqualified(
        Binding::initialize_with_root(&root.0, &q2_run),
        "existing run dir with missing baseline refuses",
    );

    let (e3, c3, r3, _) = scope(4);
    let q3 = sample_request(e3, c3, r3);
    let _b3 = Binding::initialize_with_root(&root.0, &q3).unwrap();
    let max_state = PremiseState {
        version: STATE_VERSION.to_owned(),
        engagement_id: e3,
        campaign_id: c3,
        generation: u64::MAX,
        pending: false,
    };
    let bytes = encode_record(&max_state).unwrap();
    std::fs::write(state_path(&root.0, e3, c3), &bytes).unwrap();
    assert_unqualified(
        TerrainGuard::begin_with_root(&root.0, e3, c3),
        "counter overflow refuses",
    );
    assert_eq!(std::fs::read(state_path(&root.0, e3, c3)).unwrap(), bytes);
    assert_unqualified(
        Binding::initialize_with_root(&root.0, &q2),
        "missing state on dir sentinel",
    );
}

#[cfg(unix)]
fn inode_of(path: &Path) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::symlink_metadata(path).unwrap();
    (m.dev(), m.ino())
}

#[test]
fn lifecycle_transitions_lock_inode_and_drop_retention() {
    let root = private_root("transitions");
    let (e, c, r1, r2) = scope(5);
    let r3 = Uuid::from_u128(0x5005);
    let q1 = sample_request(e, c, r1);
    let q2 = sample_request(e, c, r2);
    let q3 = sample_request(e, c, r3);

    let b1 = Binding::initialize_with_root(&root.0, &q1).unwrap();
    b1.current().unwrap();
    let mut g1 = TerrainGuard::begin_with_root(&root.0, e, c).unwrap();
    #[cfg(unix)]
    let lock_inode = inode_of(&lock_path(&root.0, e, c));
    assert_eq!(b1.current().err(), Some(Fail::State("run_control_stopped")));
    assert_unqualified(
        Binding::initialize_with_root(&root.0, &q2),
        "held campaign lock blocks new run init",
    );
    g1.resolve().unwrap();
    drop(g1);

    assert_eq!(b1.current().err(), Some(Fail::State("run_control_stopped")));
    let b2 = Binding::initialize_with_root(&root.0, &q2).unwrap();
    assert_eq!(
        load_baseline(&root.0, e, c, r2, &request_sha256(&q2).unwrap())
            .unwrap()
            .generation,
        1
    );

    let mut g2 = TerrainGuard::begin_with_root(&root.0, e, c).unwrap();
    assert_eq!(b2.current().err(), Some(Fail::State("run_control_stopped")));
    g2.resolve().unwrap();
    drop(g2);
    assert_eq!(load_state(&root.0, e, c).unwrap().generation, 2);
    #[cfg(unix)]
    assert_eq!(inode_of(&lock_path(&root.0, e, c)), lock_inode);
    assert!(lock_path(&root.0, e, c).exists());

    // Dropping TerrainGuard without resolve keeps pending=true and blocks new runs/mutations.
    let unresolved = TerrainGuard::begin_with_root(&root.0, e, c).unwrap();
    drop(unresolved);
    assert!(load_state(&root.0, e, c).unwrap().pending);
    assert_eq!(
        Binding::initialize_with_root(&root.0, &q3).err(),
        Some(Fail::State("run_control_stopped"))
    );
    assert_eq!(
        TerrainGuard::begin_with_root(&root.0, e, c).err(),
        Some(Fail::State("run_control_unresolved"))
    );
}

#[test]
fn legacy_stop_markers_remain_effective_and_monotonic() {
    let root = private_root("legacy");
    let (e, c, r1, r2) = scope(6);
    let q1 = sample_request(e, c, r1);
    let q2 = sample_request(e, c, r2);

    let cmp_marker = root.0.join(format!("{e}.{c}.campaign-stop"));
    std::fs::write(&cmp_marker, b"STOP\n").unwrap();
    assert_eq!(
        Binding::initialize_with_root(&root.0, &q1).err(),
        Some(Fail::State("run_control_stopped"))
    );
    assert!(!run_dir(&root.0, r1).exists());
    assert_eq!(std::fs::read(&cmp_marker).unwrap(), b"STOP\n");

    let (e2, c2, _, _) = scope(7);
    let q2_run = sample_request(e2, c2, r2);
    let b2 = Binding::initialize_with_root(&root.0, &q2_run).unwrap();
    let run_marker = root.0.join(format!("{r2}.run-stop"));
    std::fs::write(&run_marker, b"STOP\n").unwrap();
    assert_eq!(b2.current().err(), Some(Fail::State("run_control_stopped")));
    assert_eq!(
        Binding::qualify_with_root(&root.0, &q2).err(),
        Some(Fail::Config("run_control_unqualified"))
    );
}

#[test]
fn control_lifecycle_worker() {
    let Ok(mode) = std::env::var("DW_CONTROL_LIFECYCLE_WORKER") else {
        return;
    };
    let root = PathBuf::from(std::env::var_os("DW_M1_RUN_CONTROL_ROOT").unwrap());
    let e = EngagementId::parse(&std::env::var("DW_CTRL_ENG").unwrap()).unwrap();
    let c = CampaignId::parse(&std::env::var("DW_CTRL_CMP").unwrap()).unwrap();
    let mut guard = TerrainGuard::begin_with_root(&root, e, c).unwrap();
    std::fs::write(root.join("worker-ready"), b"ok").unwrap();
    if mode == "crash_pending" {
        std::mem::forget(guard);
        std::process::exit(99);
    }
    let mut buf = [0u8; 1];
    let _ = std::io::stdin().read(&mut buf);
    guard.resolve().unwrap();
}

fn spawn_worker(mode: &str, root: &Path, e: EngagementId, c: CampaignId) -> std::process::Child {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.env_clear()
        .env("DW_CONTROL_LIFECYCLE_WORKER", mode)
        .env("DW_M1_RUN_CONTROL_ROOT", root)
        .env("DW_CTRL_ENG", e.to_string())
        .env("DW_CTRL_CMP", c.to_string())
        .args([
            "--exact",
            "m1_control_lifecycle_tests::control_lifecycle_worker",
            "--nocapture",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(sys) = std::env::var_os("SystemRoot") {
        cmd.env("SystemRoot", sys);
    }
    if let Some(cov) = std::env::var_os("LLVM_PROFILE_FILE") {
        cmd.env("LLVM_PROFILE_FILE", cov);
    }
    cmd.spawn().unwrap()
}

fn wait_ready(root: &Path, child: &mut std::process::Child) {
    let sentinel = root.join("worker-ready");
    let end = Instant::now() + Duration::from_secs(5);
    while !sentinel.exists() {
        assert!(Instant::now() < end, "worker never reached ready sentinel");
        assert!(child.try_wait().unwrap().is_none(), "worker exited early");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn cross_process_lock_contention_bounded_timeout_and_crash_retention() {
    let root = private_root("xproc");
    let (e, c, r1, r2) = scope(8);
    let q1 = sample_request(e, c, r1);
    let q2 = sample_request(e, c, r2);
    let b1 = Binding::initialize_with_root(&root.0, &q1).unwrap();

    let mut holder = spawn_worker("hold_lock", &root.0, e, c);
    wait_ready(&root.0, &mut holder);

    // Lock-free reader must observe run_control_stopped quickly without waiting for writer lock.
    let read_start = Instant::now();
    assert_eq!(b1.current().err(), Some(Fail::State("run_control_stopped")));
    assert!(read_start.elapsed() < Duration::from_millis(500));

    let lock_wait = Instant::now();
    assert_unqualified(
        TerrainGuard::begin_with_root(&root.0, e, c),
        "contended writer must fail within cumulative bound",
    );
    assert!(lock_wait.elapsed() < Duration::from_millis(3500));
    assert_unqualified(
        Binding::initialize_with_root(&root.0, &q2),
        "contended init must fail within cumulative bound",
    );

    drop(holder.stdin.take());
    assert!(holder.wait().unwrap().success());
    assert!(!load_state(&root.0, e, c).unwrap().pending);

    let root2 = private_root("crash");
    let (ec, cc, rc1, rc2) = scope(9);
    let qc1 = sample_request(ec, cc, rc1);
    let qc2 = sample_request(ec, cc, rc2);
    let bc1 = Binding::initialize_with_root(&root2.0, &qc1).unwrap();
    let mut crasher = spawn_worker("crash_pending", &root2.0, ec, cc);
    let status = crasher.wait().unwrap();
    assert_eq!(status.code(), Some(99));

    let os_lock = lock_campaign(
        &root2.0,
        &lock_path(&root2.0, ec, cc),
        Instant::now() + Duration::from_millis(500),
    );
    assert!(os_lock.is_ok(), "OS lock must release on writer exit");
    drop(os_lock);
    assert!(load_state(&root2.0, ec, cc).unwrap().pending);
    assert_eq!(
        bc1.current().err(),
        Some(Fail::State("run_control_stopped"))
    );
    assert_eq!(
        Binding::initialize_with_root(&root2.0, &qc2).err(),
        Some(Fail::State("run_control_stopped"))
    );
    assert_eq!(
        TerrainGuard::begin_with_root(&root2.0, ec, cc).err(),
        Some(Fail::State("run_control_unresolved"))
    );
}
