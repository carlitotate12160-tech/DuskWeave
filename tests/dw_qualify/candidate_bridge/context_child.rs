//! Child-side lifecycle, pre-ACK mount refusal, request custody, and ProdChildEffects tests.

use super::super::super::input::{DRes, DeployEnv, DeployStatus, system_now_ms};
use super::super::super::process::{CommandWindow, OperationBudget};
use super::super::super::process_io::SubprocessOut;
use super::super::custody::{REQ_POSITIVE_LEAF, create_operation_layout, write_context_files};
use super::super::probe::{POSITIVE_SENTINEL_DISPOSITION, prepare_payloads};
use super::super::protocol::{
    BridgeCase, ControlFrame, ControlPayload, DeadlineSocket, drive_parent_handshake, read_frame,
    write_frame,
};
use super::super::tests::fixture::{BridgeFixture, create_ns_link};
use super::{
    ChildEffects, MountReq, ProbeReq, ProdChildEffects, accept_context_socket, execute_child_with,
    run_internal_context_cli,
};
use rustix::process::geteuid;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

struct RecordingChildEffects {
    mount_calls: usize,
    probe_calls: usize,
    dispose_calls: usize,
    last_src: Option<PathBuf>,
    probe_stdout: Vec<u8>,
}

impl RecordingChildEffects {
    fn new(stdout: &[u8]) -> Self {
        Self {
            mount_calls: 0,
            probe_calls: 0,
            dispose_calls: 0,
            last_src: None,
            probe_stdout: stdout.to_vec(),
        }
    }
}

impl ChildEffects for RecordingChildEffects {
    fn mount_ro_bind(&mut self, _env: &DeployEnv, (src, exp_sha, _): MountReq<'_>) -> DRes<String> {
        self.mount_calls += 1;
        self.last_src = Some(src.to_path_buf());
        Ok(exp_sha.to_owned())
    }

    fn run_probe(
        &mut self,
        _env: &DeployEnv,
        (_, req, dsn, _): ProbeReq<'_>,
    ) -> DRes<SubprocessOut> {
        self.probe_calls += 1;
        assert!(req.is_file() && dsn.is_file());
        Ok(SubprocessOut {
            code: Some(1),
            stdout: self.probe_stdout.clone(),
            stderr_bytes: 0,
        })
    }

    fn dispose_child_ns(&mut self, _root: &Path, _ns: &str, _pid: u32, _end: Instant) -> DRes<()> {
        self.dispose_calls += 1;
        Ok(())
    }
}

fn setup_child_fixture(tag: &str) -> (BridgeFixture, String, String, usize, usize) {
    let now = system_now_ms().unwrap();
    let fx = BridgeFixture::create(tag, now - 10_000, now + 60_000);
    let pl = prepare_payloads(&fx.cand, fx.intent.valid_until_ms).unwrap();
    let layout =
        create_operation_layout(&fx.be.report_root, &fx.inp.operation_id, &fx.core, &fx.env)
            .unwrap();
    write_context_files(
        &layout,
        &fx.core,
        &fx.env,
        (&pl.pos_req, &pl.neg_req, &pl.neg_manifest),
    )
    .unwrap();
    let (child_ns, _) = create_ns_link(&fx.env.proc_root.join("self/ns"));
    let pid = std::process::id();
    let pdir = fx.env.proc_root.join(pid.to_string());
    fs::create_dir_all(&pdir).unwrap();
    fs::write(
        pdir.join("stat"),
        format!("{pid} (child) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 77777 19\n"),
    )
    .unwrap();
    (
        fx,
        child_ns,
        pl.neg_manifest_sha,
        pl.pos_req.len(),
        pl.neg_req.len(),
    )
}

fn make_run_frame(fx: &BridgeFixture, case: BridgeCase, parent_ns: &str) -> ControlFrame {
    ControlFrame::new(
        &fx.inp.operation_id,
        case,
        ControlPayload::Run {
            prep_sha: fx.inp.prep_sha.clone(),
            bridge_pins: fx.inp.pins.clone(),
            parent_ns: parent_ns.into(),
        },
    )
}

#[test]
fn child_lifecycle_positive_and_negative_roundtrip_real_custody_and_handshake() {
    let (fx, child_ns, neg_sha, pos_len, neg_len) = setup_child_fixture("child_ok");
    let parent_ns = "mnt:[4026531841]";

    // 1. Positive candidate view.
    let (mut ps, cs) = UnixStream::pair().unwrap();
    let run_pos = make_run_frame(&fx, BridgeCase::Positive, parent_ns);
    let (env1, root1) = (fx.env.clone(), fx.be.report_root.clone());
    let child_t = thread::spawn(move || {
        let mut eff =
            RecordingChildEffects::new(b"config_owner=core\nerror=missing_database_url_file\n");
        execute_child_with(cs, &env1, &root1, OperationBudget::new(), &mut eff).unwrap();
        (eff.mount_calls, eff.probe_calls, eff.dispose_calls)
    });
    let mut pio = DeadlineSocket::new(&mut ps, Instant::now() + Duration::from_secs(3));
    let ev = drive_parent_handshake(
        &mut pio,
        &run_pos,
        &fx.cand_sha,
        pos_len,
        |ns| {
            assert_eq!(ns, child_ns);
            Ok(())
        },
        |ns| {
            assert_eq!(ns, child_ns);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(child_t.join().unwrap(), (1, 1, 1));
    assert_eq!(ev.disposition, POSITIVE_SENTINEL_DISPOSITION);
    assert_eq!(ev.child_mnt_ns.as_deref(), Some(child_ns.as_str()));

    // 2. Negative manifest copy.
    let (mut ps2, cs2) = UnixStream::pair().unwrap();
    let run_neg = make_run_frame(&fx, BridgeCase::Negative, parent_ns);
    let (env2, root2) = (fx.env.clone(), fx.be.report_root.clone());
    let child_t2 = thread::spawn(move || {
        let mut eff = RecordingChildEffects::new(b"error=live_host_unqualified\n");
        execute_child_with(cs2, &env2, &root2, OperationBudget::new(), &mut eff).unwrap();
        (eff.mount_calls, eff.probe_calls, eff.dispose_calls)
    });
    let mut pio2 = DeadlineSocket::new(&mut ps2, Instant::now() + Duration::from_secs(3));
    let ev2 = drive_parent_handshake(
        &mut pio2,
        &run_neg,
        &neg_sha,
        neg_len,
        |_| Ok(()),
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(child_t2.join().unwrap(), (1, 1, 1));
    assert_eq!(ev2.disposition, "negative_refused:live_host_unqualified");
}

#[test]
fn child_refuses_mount_before_ack_and_refuses_probe_before_proceed() {
    let (fx, child_ns, _, _, _) = setup_child_fixture("child_gate");
    let parent_ns = "mnt:[4026531841]";
    let run = make_run_frame(&fx, BridgeCase::Positive, parent_ns);

    // 1. Wrong NamespaceAck -> zero mount calls, zero probe calls!
    let (mut ps, cs) = UnixStream::pair().unwrap();
    let (op_id, run_c) = (fx.inp.operation_id.clone(), run.clone());
    let parent_t = thread::spawn(move || {
        let mut io = DeadlineSocket::new(&mut ps, Instant::now() + Duration::from_secs(2));
        write_frame(&mut io, &run_c).unwrap();
        let nr = read_frame(&mut io).unwrap();
        assert!(matches!(nr.payload, ControlPayload::NamespaceReady { .. }));
        let bad_ack = ControlPayload::NamespaceAck {
            child_ns: "mnt:[999999]".into(),
        };
        write_frame(
            &mut io,
            &ControlFrame::new(&op_id, BridgeCase::Positive, bad_ack),
        )
        .unwrap();
    });
    let mut eff = RecordingChildEffects::new(b"");
    let err = execute_child_with(
        cs,
        &fx.env,
        &fx.be.report_root,
        OperationBudget::new(),
        &mut eff,
    )
    .unwrap_err();
    parent_t.join().unwrap();
    assert_eq!(err.reason, "child_namespace_ack_invalid");
    assert_eq!(
        (eff.mount_calls, eff.probe_calls, eff.dispose_calls),
        (0, 0, 0)
    );

    // 2. Valid ACK then bad PROCEED -> 1 mount call, ZERO probe calls!
    let (mut ps2, cs2) = UnixStream::pair().unwrap();
    let (op_id2, cns2, run_c2) = (fx.inp.operation_id.clone(), child_ns, run);
    let parent_t2 = thread::spawn(move || {
        let mut io = DeadlineSocket::new(&mut ps2, Instant::now() + Duration::from_secs(2));
        write_frame(&mut io, &run_c2).unwrap();
        let _ = read_frame(&mut io).unwrap();
        let ok_ack = ControlPayload::NamespaceAck { child_ns: cns2 };
        write_frame(
            &mut io,
            &ControlFrame::new(&op_id2, BridgeCase::Positive, ok_ack),
        )
        .unwrap();
        let vr = read_frame(&mut io).unwrap();
        assert!(matches!(vr.payload, ControlPayload::ViewReady { .. }));
        let bad_go = ControlPayload::Proceed {
            host_unchanged: false,
        };
        write_frame(
            &mut io,
            &ControlFrame::new(&op_id2, BridgeCase::Positive, bad_go),
        )
        .unwrap();
    });
    let mut eff2 = RecordingChildEffects::new(b"");
    let err2 = execute_child_with(
        cs2,
        &fx.env,
        &fx.be.report_root,
        OperationBudget::new(),
        &mut eff2,
    )
    .unwrap_err();
    parent_t2.join().unwrap();
    assert_eq!(err2.reason, "child_proceed_invalid");
    assert_eq!((eff2.mount_calls, eff2.probe_calls), (1, 0));
}

#[test]
fn child_rejects_bad_request_mode_group_and_unisolated_namespace() {
    let (fx, child_ns, _, _, _) = setup_child_fixture("child_neg");
    let parent_ns = "mnt:[4026531841]";

    // 1. Same namespace as parent -> refused before ACK and with zero mounts.
    let (mut ps, cs) = UnixStream::pair().unwrap();
    let run_same = make_run_frame(&fx, BridgeCase::Positive, &child_ns);
    let p_t = thread::spawn(move || {
        let mut io = DeadlineSocket::new(&mut ps, Instant::now() + Duration::from_secs(2));
        write_frame(&mut io, &run_same).unwrap();
    });
    let mut eff = RecordingChildEffects::new(b"");
    let e_iso = execute_child_with(
        cs,
        &fx.env,
        &fx.be.report_root,
        OperationBudget::new(),
        &mut eff,
    )
    .unwrap_err();
    p_t.join().unwrap();
    assert_eq!(e_iso.reason, "child_mnt_ns_not_isolated");
    assert_eq!(eff.mount_calls, 0);

    // 2. Request file mode changed from 0440 to 0400 -> refused before mount!
    let req_path = fx
        .be
        .report_root
        .join("operations")
        .join(&fx.inp.operation_id)
        .join("context")
        .join(REQ_POSITIVE_LEAF);
    fs::set_permissions(&req_path, fs::Permissions::from_mode(0o400)).unwrap();

    let (mut ps2, cs2) = UnixStream::pair().unwrap();
    let run_ok = make_run_frame(&fx, BridgeCase::Positive, parent_ns);
    let (op2, cns2) = (fx.inp.operation_id.clone(), child_ns);
    let p_t2 = thread::spawn(move || {
        let mut io = DeadlineSocket::new(&mut ps2, Instant::now() + Duration::from_secs(2));
        write_frame(&mut io, &run_ok).unwrap();
        let _ = read_frame(&mut io).unwrap();
        let ack = ControlPayload::NamespaceAck { child_ns: cns2 };
        write_frame(&mut io, &ControlFrame::new(&op2, BridgeCase::Positive, ack)).unwrap();
    });
    let mut eff2 = RecordingChildEffects::new(b"");
    let e_mode = execute_child_with(
        cs2,
        &fx.env,
        &fx.be.report_root,
        OperationBudget::new(),
        &mut eff2,
    )
    .unwrap_err();
    p_t2.join().unwrap();
    assert_eq!(e_mode.status, DeployStatus::Refused);
    assert!(e_mode.reason.contains("unexpected_file_mode"));
    assert_eq!(eff2.mount_calls, 0);
}

#[test]
fn prod_child_effects_and_internal_cli_fail_closed_cleanly() {
    let now = system_now_ms().unwrap();
    let fx = BridgeFixture::create("child_prod", now - 10_000, now + 60_000);
    let mut prod = ProdChildEffects;
    let short =
        CommandWindow::from_durations(Duration::from_millis(1), Duration::from_millis(50)).unwrap();
    thread::sleep(Duration::from_millis(5));
    assert_eq!(
        prod.mount_ro_bind(&fx.env, (&fx.root.join("x"), &"a".repeat(64), short))
            .unwrap_err()
            .reason,
        "mount_timeout"
    );
    assert_eq!(
        prod.run_probe(&fx.env, (&fx.core, &fx.root, &fx.root, short))
            .err()
            .unwrap()
            .reason,
        "core_probe_timeout"
    );
    let empty_proc = fx.root.join("empty_proc");
    fs::create_dir_all(&empty_proc).unwrap();
    prod.dispose_child_ns(
        &empty_proc,
        "mnt:[4026532632]",
        std::process::id(),
        Instant::now() + Duration::from_secs(1),
    )
    .unwrap();

    if geteuid().as_raw() != 0 {
        let win = CommandWindow::from_durations(Duration::from_secs(2), Duration::from_millis(200))
            .unwrap();
        let cand_p = fx.env.report_root.join("candidate-manifest.json");
        let err = prod
            .mount_ro_bind(&fx.env, (&cand_p, &fx.cand_sha, win))
            .unwrap_err();
        assert_eq!(err.reason, "private_bind_mount_failed");
        let acc = accept_context_socket(&[]).unwrap_err();
        assert!(matches!(
            acc,
            "root_euid_required" | "internal_context_forbidden_env"
        ));
    }
    assert_eq!(
        accept_context_socket(&["--extra"]).unwrap_err(),
        "internal_context_unexpected_args"
    );
    assert_eq!(run_internal_context_cli(&["--extra"]), ExitCode::from(2));
}
