//! Protocol framing, correlation, six-phase handshake, and absolute-deadline socket tests.

use super::super::super::input::{DeployError, DeployStatus};
use super::super::child::verify_peer_credentials;
use super::super::evidence::BridgePins;
use super::{
    BRIDGE_CONTROL_VERSION, BridgeCase, ControlFrame, ControlPayload, DeadlineSocket,
    MAX_CONTROL_FRAME_BYTES, drive_parent_handshake, encode_frame, read_frame, validate_child_run,
    write_frame,
};
use rustix::net::UCred;
use rustix::process::{Gid, Pid, Uid};
use std::io::Write;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::thread;
use std::time::{Duration, Instant};

const OP_ID: &str = "22222222-3333-4444-8555-666666666666";
const PARENT_NS: &str = "mnt:[4026531841]";
const CHILD_NS: &str = "mnt:[4026532632]";

fn sample_pins() -> BridgePins {
    BridgePins {
        commit: "1".repeat(40),
        tree: "2".repeat(40),
        sha256: "3".repeat(64),
    }
}

fn sample_run(case: BridgeCase) -> ControlFrame {
    ControlFrame::new(
        OP_ID,
        case,
        ControlPayload::Run {
            prep_sha: "a".repeat(64),
            bridge_pins: sample_pins(),
            parent_ns: PARENT_NS.into(),
        },
    )
}

fn send_raw_and_read(raw: &[u8]) -> Result<ControlFrame, DeployError> {
    let (mut r, mut w) = UnixStream::pair().unwrap();
    w.write_all(raw).unwrap();
    drop(w);
    let mut io = DeadlineSocket::new(&mut r, Instant::now() + Duration::from_secs(2));
    read_frame(&mut io)
}

#[test]
fn protocol_frames_measure_exact_bytes_and_reject_overflow_or_malformed() {
    let frames = [
        sample_run(BridgeCase::Positive),
        ControlFrame::new(
            OP_ID,
            BridgeCase::Positive,
            ControlPayload::NamespaceReady {
                child_ns: CHILD_NS.into(),
            },
        ),
        ControlFrame::new(
            OP_ID,
            BridgeCase::Positive,
            ControlPayload::NamespaceAck {
                child_ns: CHILD_NS.into(),
            },
        ),
        ControlFrame::new(
            OP_ID,
            BridgeCase::Positive,
            ControlPayload::ViewReady {
                child_ns: CHILD_NS.into(),
                manifest_sha: "b".repeat(64),
                ro: true,
                private: true,
            },
        ),
        ControlFrame::new(
            OP_ID,
            BridgeCase::Positive,
            ControlPayload::Proceed {
                host_unchanged: true,
            },
        ),
        ControlFrame::new(
            OP_ID,
            BridgeCase::Positive,
            ControlPayload::Result {
                disposition: "positive_missing_database_url_file".into(),
                exit_code: 1,
                pid: 4242,
                ticks: 99_999,
            },
        ),
    ];
    for f in &frames {
        let encoded = encode_frame(f).unwrap();
        let body_len = encoded.len() - 4;
        assert!(body_len <= MAX_CONTROL_FRAME_BYTES);
        assert!(body_len < 1_024);
        let (mut r, mut w) = UnixStream::pair().unwrap();
        w.write_all(&encoded).unwrap();
        drop(w);
        let mut io = DeadlineSocket::new(&mut r, Instant::now() + Duration::from_secs(2));
        assert_eq!(read_frame(&mut io).unwrap(), *f);
        io.expect_eof().unwrap();
    }

    let huge = ControlFrame::new(
        OP_ID,
        BridgeCase::Positive,
        ControlPayload::Result {
            disposition: "x".repeat(MAX_CONTROL_FRAME_BYTES + 16),
            exit_code: 1,
            pid: 1,
            ticks: 1,
        },
    );
    assert_eq!(
        encode_frame(&huge).unwrap_err().reason,
        "control_frame_exceeds_limit"
    );

    assert_eq!(
        send_raw_and_read(&0u32.to_be_bytes()).unwrap_err().reason,
        "control_frame_length_invalid"
    );
    let over_hdr = ((MAX_CONTROL_FRAME_BYTES + 1) as u32).to_be_bytes();
    assert_eq!(
        send_raw_and_read(&over_hdr).unwrap_err().reason,
        "control_frame_length_invalid"
    );
    let mut bad_utf8 = (2u32.to_be_bytes()).to_vec();
    bad_utf8.extend_from_slice(&[0xff, 0xfe]);
    assert_eq!(
        send_raw_and_read(&bad_utf8).unwrap_err().reason,
        "control_frame_non_utf8"
    );
    let (mut er, mut ew) = UnixStream::pair().unwrap();
    ew.write_all(b"x").unwrap();
    drop(ew);
    let mut eio = DeadlineSocket::new(&mut er, Instant::now() + Duration::from_secs(2));
    assert_eq!(
        eio.expect_eof().unwrap_err().reason,
        "control_channel_extra_frame"
    );

    assert!(validate_child_run(sample_run(BridgeCase::Positive)).is_ok());
    let mut swap = sample_run(BridgeCase::Positive);
    if let ControlPayload::Run {
        ref mut bridge_pins,
        ..
    } = swap.payload
    {
        bridge_pins.tree = bridge_pins.commit.clone();
    }
    assert_eq!(
        validate_child_run(swap).unwrap_err().reason,
        "child_run_frame_invalid"
    );
}

fn spawn_happy_child_peer(mut c: UnixStream, exp_sha: String) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut cio = DeadlineSocket::new(&mut c, Instant::now() + Duration::from_secs(3));
        let got = read_frame(&mut cio).unwrap();
        assert_eq!(got.version, BRIDGE_CONTROL_VERSION);
        write_frame(
            &mut cio,
            &ControlFrame::new(
                OP_ID,
                BridgeCase::Positive,
                ControlPayload::NamespaceReady {
                    child_ns: CHILD_NS.into(),
                },
            ),
        )
        .unwrap();
        let ack = read_frame(&mut cio).unwrap();
        assert!(matches!(
            ack.payload,
            ControlPayload::NamespaceAck { ref child_ns } if child_ns == CHILD_NS
        ));
        write_frame(
            &mut cio,
            &ControlFrame::new(
                OP_ID,
                BridgeCase::Positive,
                ControlPayload::ViewReady {
                    child_ns: CHILD_NS.into(),
                    manifest_sha: exp_sha,
                    ro: true,
                    private: true,
                },
            ),
        )
        .unwrap();
        let go = read_frame(&mut cio).unwrap();
        assert!(matches!(
            go.payload,
            ControlPayload::Proceed {
                host_unchanged: true
            }
        ));
        write_frame(
            &mut cio,
            &ControlFrame::new(
                OP_ID,
                BridgeCase::Positive,
                ControlPayload::Result {
                    disposition: "positive_missing_database_url_file".into(),
                    exit_code: 1,
                    pid: 100,
                    ticks: 555,
                },
            ),
        )
        .unwrap();
        let _ = c.shutdown(Shutdown::Write);
    })
}

#[test]
fn parent_handshake_happy_and_rejection_paths_over_bounded_unix_socketpair() {
    let exp_sha = "c".repeat(64);
    let run = sample_run(BridgeCase::Positive);

    let (mut p, c) = UnixStream::pair().unwrap();
    let child_t = spawn_happy_child_peer(c, exp_sha.clone());
    let (mut ns_checked, mut host_checked) = (false, false);
    let mut pio = DeadlineSocket::new(&mut p, Instant::now() + Duration::from_secs(3));
    let ev = drive_parent_handshake(
        &mut pio,
        &run,
        &exp_sha,
        1036,
        |ns| {
            assert_eq!(ns, CHILD_NS);
            ns_checked = true;
            Ok(())
        },
        |ns| {
            assert_eq!(ns, CHILD_NS);
            host_checked = true;
            Ok(())
        },
    )
    .unwrap();
    child_t.join().unwrap();
    assert!(ns_checked && host_checked);
    assert_eq!(ev.child_mnt_ns.as_deref(), Some(CHILD_NS));
    assert!(ev.isolated_private_ro_verified);

    // Concurrent host-check failure aborts BEFORE sending PROCEED (both ends bounded).
    let (mut p2, mut c2) = UnixStream::pair().unwrap();
    let exp2 = exp_sha.clone();
    let t2 = thread::spawn(move || {
        let mut cio = DeadlineSocket::new(&mut c2, Instant::now() + Duration::from_secs(3));
        let _ = read_frame(&mut cio).unwrap();
        let nr = ControlPayload::NamespaceReady {
            child_ns: CHILD_NS.into(),
        };
        write_frame(
            &mut cio,
            &ControlFrame::new(OP_ID, BridgeCase::Positive, nr),
        )
        .unwrap();
        let _ = read_frame(&mut cio).unwrap();
        let vr = ControlPayload::ViewReady {
            child_ns: CHILD_NS.into(),
            manifest_sha: exp2,
            ro: true,
            private: true,
        };
        write_frame(
            &mut cio,
            &ControlFrame::new(OP_ID, BridgeCase::Positive, vr),
        )
        .unwrap();
        assert!(
            read_frame(&mut cio).is_err(),
            "parent must not send PROCEED"
        );
    });
    let mut pio2 = DeadlineSocket::new(&mut p2, Instant::now() + Duration::from_secs(3));
    let err = drive_parent_handshake(
        &mut pio2,
        &run,
        &exp_sha,
        1036,
        |_| Ok(()),
        |_| Err(DeployError::unknown("host_drift")),
    )
    .unwrap_err();
    drop(p2);
    t2.join().unwrap();
    assert_eq!(
        (err.status, err.reason.as_str()),
        (DeployStatus::Unknown, "host_drift")
    );

    // Same namespace in NAMESPACE_READY rejected before ACK.
    let (mut p3, mut c3) = UnixStream::pair().unwrap();
    let t3 = thread::spawn(move || {
        let mut cio = DeadlineSocket::new(&mut c3, Instant::now() + Duration::from_secs(3));
        let _ = read_frame(&mut cio).unwrap();
        let nr = ControlPayload::NamespaceReady {
            child_ns: PARENT_NS.into(),
        };
        write_frame(
            &mut cio,
            &ControlFrame::new(OP_ID, BridgeCase::Positive, nr),
        )
        .unwrap();
        assert!(read_frame(&mut cio).is_err(), "parent must not send ACK");
    });
    let mut pio3 = DeadlineSocket::new(&mut p3, Instant::now() + Duration::from_secs(3));
    let err3 = drive_parent_handshake(&mut pio3, &run, &exp_sha, 1036, |_| Ok(()), |_| Ok(()))
        .unwrap_err();
    drop(p3);
    t3.join().unwrap();
    assert_eq!(err3.reason, "control_namespace_ready_invalid");

    // Peer credential verification.
    let ppid = Pid::from_raw(777);
    let ok_cred = UCred {
        pid: ppid.unwrap(),
        uid: Uid::from_raw(0),
        gid: Gid::from_raw(0),
    };
    assert!(verify_peer_credentials(ok_cred, ppid).is_ok());
    let non_root = UCred {
        pid: ppid.unwrap(),
        uid: Uid::from_raw(1000),
        gid: Gid::from_raw(1000),
    };
    assert!(verify_peer_credentials(non_root, ppid).is_err());
    assert!(verify_peer_credentials(ok_cred, Pid::from_raw(778)).is_err());
}

#[test]
fn absolute_deadline_blocks_late_ack_late_proceed_and_slow_trickle_io() {
    let exp_sha = "c".repeat(64);
    let run = sample_run(BridgeCase::Positive);

    // 1. Late host check finishing past deadline sends NO PROCEED.
    let (mut p1, mut c1) = UnixStream::pair().unwrap();
    let exp1 = exp_sha.clone();
    let t1 = thread::spawn(move || {
        let mut cio = DeadlineSocket::new(&mut c1, Instant::now() + Duration::from_secs(2));
        let _ = read_frame(&mut cio).unwrap();
        let nr = ControlPayload::NamespaceReady {
            child_ns: CHILD_NS.into(),
        };
        write_frame(
            &mut cio,
            &ControlFrame::new(OP_ID, BridgeCase::Positive, nr),
        )
        .unwrap();
        let _ = read_frame(&mut cio).unwrap();
        let vr = ControlPayload::ViewReady {
            child_ns: CHILD_NS.into(),
            manifest_sha: exp1,
            ro: true,
            private: true,
        };
        write_frame(
            &mut cio,
            &ControlFrame::new(OP_ID, BridgeCase::Positive, vr),
        )
        .unwrap();
        assert!(
            read_frame(&mut cio).is_err(),
            "late host check must not send PROCEED"
        );
    });
    let dl1 = Instant::now() + Duration::from_millis(120);
    let mut pio1 = DeadlineSocket::new(&mut p1, dl1);
    let e1 = drive_parent_handshake(
        &mut pio1,
        &run,
        &exp_sha,
        1036,
        |_| Ok(()),
        |_| {
            while Instant::now() < dl1 + Duration::from_millis(5) {
                thread::sleep(Duration::from_millis(5));
            }
            Ok(())
        },
    )
    .unwrap_err();
    drop(p1);
    t1.join().unwrap();
    assert_eq!(
        (e1.status, e1.reason.as_str()),
        (DeployStatus::Unknown, "control_channel_timeout")
    );

    // 2. Late namespace custody callback finishing past deadline sends NO NAMESPACE_ACK.
    let (mut p2, mut c2) = UnixStream::pair().unwrap();
    let t2 = thread::spawn(move || {
        let mut cio = DeadlineSocket::new(&mut c2, Instant::now() + Duration::from_secs(2));
        let _ = read_frame(&mut cio).unwrap();
        let nr = ControlPayload::NamespaceReady {
            child_ns: CHILD_NS.into(),
        };
        write_frame(
            &mut cio,
            &ControlFrame::new(OP_ID, BridgeCase::Positive, nr),
        )
        .unwrap();
        assert!(
            read_frame(&mut cio).is_err(),
            "late ns check must not send ACK"
        );
    });
    let dl2 = Instant::now() + Duration::from_millis(100);
    let mut pio2 = DeadlineSocket::new(&mut p2, dl2);
    let e2 = drive_parent_handshake(
        &mut pio2,
        &run,
        &exp_sha,
        1036,
        |_| {
            while Instant::now() < dl2 + Duration::from_millis(5) {
                thread::sleep(Duration::from_millis(5));
            }
            Ok(())
        },
        |_| Ok(()),
    )
    .unwrap_err();
    drop(p2);
    t2.join().unwrap();
    assert_eq!(
        (e2.status, e2.reason.as_str()),
        (DeployStatus::Unknown, "control_channel_timeout")
    );

    // 3. Slow byte-by-byte trickle cannot stretch the absolute work deadline.
    let (mut r, mut w) = UnixStream::pair().unwrap();
    let frame_bytes = encode_frame(&run).unwrap();
    let writer = thread::spawn(move || {
        let _ = w.set_write_timeout(Some(Duration::from_secs(2)));
        for &b in &frame_bytes[..12] {
            if w.write_all(&[b]).is_err() {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
    });
    let t0 = Instant::now();
    let mut rio = DeadlineSocket::new(&mut r, t0 + Duration::from_millis(90));
    let err = read_frame(&mut rio).unwrap_err();
    drop(r);
    writer.join().unwrap();
    assert_eq!(
        (err.status, err.reason.as_str()),
        (DeployStatus::Unknown, "control_channel_timeout")
    );
    assert!(t0.elapsed() < Duration::from_millis(400));
}
