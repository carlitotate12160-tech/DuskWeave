//! Resource-dependent Linux Docker executable-pair qualification for public HTTPS worker boundary.
use super::{sample_public_request, uid};
use crate::public_pair::{
    BuiltPairImage, ROOT_SHA, dec_res, go_cmd, now_ms, read_eof_res, read_frame_raw_res,
    write_frame_res,
};
use crate::public_process::run_bounded;
use duskweave::m1_https::ipc::{
    HTTPS_IPC_MAX_CONTROL, HTTPS_IPC_MAX_FRAME, HttpsAck, HttpsIpcRequest, HttpsOutcome,
    HttpsPhase, HttpsPhaseReady, HttpsPhaseStart, HttpsSafeResult,
};
use duskweave::m1_https::result::{LAB_SCOPE_LIMITATION, PUBLIC_SCOPE_LIMITATION};
use duskweave::m1_inference_profile::{
    HTTPS_LAB_HOSTNAME, HTTPS_LAB_IPV4, HTTPS_LAB_RESOLVER, HTTPS_LAB_RUN_PROFILE,
};
use std::io::Write;

fn run_full_pair(
    built: &BuiltPairImage,
    suffix: &str,
    image_tag: &str,
    expected_image_id: &str,
) -> (HttpsIpcRequest, HttpsSafeResult) {
    let mut pair = built.spawn_pair_for(suffix, image_tag, Some(expected_image_id));
    let mut cap_in = pair.capture.stdin.take().unwrap();
    let cap_out = pair.capture.stdout.take().unwrap();
    let mut exp_in = pair.exporter.stdin.take().unwrap();
    let exp_out = pair.exporter.stdout.take().unwrap();

    // Construct fresh request clock ONLY after both containers are warm-started.
    let req = sample_public_request(now_ms());
    write_frame_res(&mut exp_in, &req, HTTPS_IPC_MAX_FRAME).unwrap();
    write_frame_res(&mut cap_in, &req, HTTPS_IPC_MAX_FRAME).unwrap();

    let (exp_out, _, exp_b) = read_frame_raw_res(exp_out, HTTPS_IPC_MAX_CONTROL).unwrap();
    let (cap_out, _, cap_b) = read_frame_raw_res(cap_out, HTTPS_IPC_MAX_CONTROL).unwrap();
    let p = HttpsPhase::Connect;
    let exp_rdy: HttpsPhaseReady = dec_res(&exp_b, HTTPS_IPC_MAX_CONTROL).unwrap();
    let cap_rdy: HttpsPhaseReady = dec_res(&cap_b, HTTPS_IPC_MAX_CONTROL).unwrap();
    assert!(exp_rdy.matches(&req, p) && cap_rdy.matches(&req, p));

    let start = HttpsPhaseStart::new(&req, p, req.deadline_at_ms);
    write_frame_res(&mut exp_in, &start, HTTPS_IPC_MAX_CONTROL).unwrap();
    write_frame_res(&mut cap_in, &start, HTTPS_IPC_MAX_CONTROL).unwrap();

    // Relay bounded raw frame opaquely without parsing private capture content.
    let (cap_out, pfx, raw) = read_frame_raw_res(cap_out, HTTPS_IPC_MAX_FRAME).unwrap();
    assert!(read_eof_res(cap_out, "cap eof").unwrap().is_empty());
    exp_in.write_all(&[&pfx[..], &raw[..]].concat()).unwrap();
    exp_in.flush().unwrap();

    let (_, _, safe_b) = read_frame_raw_res(exp_out, HTTPS_IPC_MAX_FRAME).unwrap();
    let safe: HttpsSafeResult = dec_res(&safe_b, HTTPS_IPC_MAX_FRAME).unwrap();
    safe.validate_for(&req, p, now_ms()).unwrap();
    let res = safe.into_head_result(&req).unwrap();
    assert_eq!(res.limitations[0], PUBLIC_SCOPE_LIMITATION);

    write_frame_res(&mut exp_in, &HttpsAck::new(&req), HTTPS_IPC_MAX_CONTROL).unwrap();
    drop((cap_in, exp_in));
    let cap_fin = pair.capture.finish_and_remove().expect("capture wait");
    assert!(
        cap_fin.succeeded_and_removed(),
        "capture failed: {cap_fin:?}"
    );
    let exp_fin = pair.exporter.finish_and_remove().expect("exporter wait");
    assert!(
        exp_fin.succeeded_and_removed(),
        "exporter failed: {exp_fin:?}"
    );
    (req, safe)
}

fn assert_capture_control_fails(built: &BuiltPairImage, suffix: &str, wrong_attempt: bool) {
    let mut cap = built.spawn_capture_only(suffix);
    let mut cap_in = cap.stdin.take().unwrap();
    let cap_out = cap.stdout.take().unwrap();
    let req = sample_public_request(now_ms());
    write_frame_res(&mut cap_in, &req, HTTPS_IPC_MAX_FRAME).unwrap();
    let (cap_out, _, rdy_b) = read_frame_raw_res(cap_out, HTTPS_IPC_MAX_CONTROL).unwrap();
    let rdy: HttpsPhaseReady = dec_res(&rdy_b, HTTPS_IPC_MAX_CONTROL).unwrap();
    assert!(rdy.matches(&req, HttpsPhase::Connect));
    if wrong_attempt {
        let mut bad = HttpsPhaseStart::new(&req, HttpsPhase::Connect, req.deadline_at_ms);
        bad.attempt = uid(0xdead);
        write_frame_res(&mut cap_in, &bad, HTTPS_IPC_MAX_CONTROL).unwrap();
    }
    drop(cap_in);
    assert!(read_eof_res(cap_out, "neg eof").unwrap().is_empty());
    let cap_fin = cap
        .finish_and_remove()
        .expect("capture rejection must observe exit without wait error");
    assert!(
        cap_fin.rejected_and_removed(),
        "capture rejection requires nonzero exit and confirmed removal: {cap_fin:?}"
    );
}

fn assert_go_cmd_ignores_saved_user_goenv(built: &BuiltPairImage) {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let iso_home = built.temp_dir().join("isolated-go-home");
    let go_env_dir = iso_home.join(".config/go");
    std::fs::create_dir_all(&go_env_dir).unwrap();
    std::fs::write(
        go_env_dir.join("env"),
        "GOFLAGS=-tags=dw_poison_goenv_ignored\n",
    )
    .unwrap();

    let mut isolated = go_cmd(&root.join("boundary"), &built.go_bin, &built.work_root);
    isolated
        .env("HOME", &iso_home)
        .args(["env", "GOENV", "GOFLAGS"]);
    let out = run_bounded(&mut isolated, None, "go-env-off").unwrap();
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        lines.get(1).copied(),
        Some(""),
        "GOENV=off must ignore saved GOFLAGS (got {lines:?})"
    );
    assert!(
        matches!(lines.first().copied(), Some("" | "off")),
        "GOENV=off must not point at saved user env file (got {lines:?})"
    );

    // Negative control: removing GOENV from the exact same isolated HOME loads the saved GOFLAGS.
    let mut control = go_cmd(&root.join("boundary"), &built.go_bin, &built.work_root);
    control
        .env_remove("GOENV")
        .env("HOME", &iso_home)
        .args(["env", "GOENV", "GOFLAGS"]);
    let ctrl_out = run_bounded(&mut control, None, "go-env-ctrl").unwrap();
    let ctrl_lines: Vec<&str> = ctrl_out.lines().collect();
    assert_eq!(ctrl_lines.len(), 2);
    assert!(ctrl_lines[0].ends_with("/.config/go/env"));
    assert_eq!(ctrl_lines[1], "-tags=dw_poison_goenv_ignored");
}

fn run_neg_root(built: &BuiltPairImage, lab_pem: &[u8]) {
    let df_miss = b"FROM scratch\nCOPY --chmod=0555 dw-dns-capture /dw-dns-capture\nCOPY --chmod=0555 dw-dns-exporter /dw-dns-exporter\n";
    let mut bad = built.pem.clone();
    let idx = bad.len() - 2;
    bad[idx] ^= 0x01;
    let lim = [
        PUBLIC_SCOPE_LIMITATION,
        "single_endpoint_execution_refused_not_whole_host",
    ];
    let cases = [
        ("missing", ("Dockerfile.missing", df_miss.as_slice()), None),
        (
            "tampered",
            ("Dockerfile.https-public", built.df_pub.as_slice()),
            Some(bad.as_slice()),
        ),
        (
            "lab",
            ("Dockerfile.https-public", built.df_pub.as_slice()),
            Some(lab_pem),
        ),
    ];
    for (k, d, r) in cases {
        let (tag, id) = built.build_variant_image(k, d, r);
        let (_, res) = run_full_pair(built, k, &tag, &id);
        assert_eq!(res.outcome, HttpsOutcome::ExecutionRefused, "{k}");
        assert_eq!(res.limitations, lim, "{k}");
    }
}

#[ignore = "resource-dependent: requires qualified Linux Docker engine and pinned Go 1.27.3 toolchain"]
#[test]
fn public_https_worker_pair_uses_pinned_roots_and_safe_projection() {
    let built = BuiltPairImage::prepare_public("dwpub");
    assert_go_cmd_ignores_saved_user_goenv(&built);
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let lab_pem = std::fs::read(root.join("boundary/fixtures/https-lab-root-v1.pem")).unwrap();

    let (req_ok, safe_ok) = run_full_pair(&built, "ok", &built.image_tag, &built.image_id);
    assert_eq!(safe_ok.outcome, HttpsOutcome::ConnectionFailed);
    assert_eq!(
        safe_ok.limitations,
        [
            PUBLIC_SCOPE_LIMITATION,
            "single_endpoint_connection_failed_not_whole_host"
        ]
    );

    run_neg_root(&built, &lab_pem);
    for wrong in [true, false] {
        assert_capture_control_fails(&built, &format!("neg-{wrong}"), wrong);
    }

    let lab_req = HttpsIpcRequest {
        run_profile: HTTPS_LAB_RUN_PROFILE.into(),
        hostname: HTTPS_LAB_HOSTNAME.into(),
        ipv4: HTTPS_LAB_IPV4.into(),
        resolver_ipv4: HTTPS_LAB_RESOLVER.into(),
        ..req_ok.clone()
    };
    let mut lab_safe = safe_ok.clone();
    lab_safe.limitations[0] = LAB_SCOPE_LIMITATION.into();
    for (s, q) in [(&safe_ok, &lab_req), (&lab_safe, &req_ok)] {
        assert!(s.validate_for(q, HttpsPhase::Connect, now_ms()).is_err());
        assert!(s.into_head_result(q).is_err());
    }

    eprintln!(
        "PAIR_QUALIFIED image={} capture_sha256={} exporter_sha256={} root_sha256={ROOT_SHA} outcome={:?}",
        built.image_id, built.capture_sha256, built.exporter_sha256, safe_ok.outcome
    );
    built.cleanup().unwrap();
}
