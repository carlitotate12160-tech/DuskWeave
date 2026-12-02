use super::*;
use duskweave::m1_inference_profile::{HTTPS_LAB_RUN_PROFILE, HTTPS_PUBLIC_RUN_PROFILE};
use uuid::Uuid;

fn public_qualified() -> Qualified {
    Qualified {
        manifest: Manifest {
            qualification_ref: Uuid::from_u128(0x81),
            purpose: "LIVE".into(),
            run_profile: HTTPS_PUBLIC_RUN_PROFILE.into(),
            release_sha256: "a".repeat(64),
            launcher_sha256: "a".repeat(64),
            capture_sha256: "a".repeat(64),
            exporter_sha256: "a".repeat(64),
            image_digest: format!("sha256:{}", "a".repeat(64)),
            boot_id: Uuid::from_u128(0x82),
            resolver_ipv4: "1.1.1.1".into(),
            valid_from_ms: 0,
            valid_until_ms: i64::MAX,
            core_uid: 1001,
        },
        manifest_sha256: "b".repeat(64),
    }
}

fn public_dns_request(qref: Uuid, run_profile: &str) -> DnsRequest {
    DnsRequest {
        schema: "m1_dns_ipc_v1".into(),
        kind: "dns_lookup".into(),
        attempt: Uuid::new_v4(),
        session_generation: 1,
        sequence: 0,
        engagement_id: Uuid::new_v4(),
        campaign_id: Uuid::new_v4(),
        decision_id: Uuid::new_v4(),
        profile: "dns-routing-v2".into(),
        execution_mode: "live".into(),
        run_profile: run_profile.into(),
        release_sha256: "a".repeat(64),
        qualification_ref: qref,
        name: "probe.example.invalid".into(),
        resolver_ipv4: "1.1.1.1".into(),
        transport: "udp".into(),
        query_id: 0,
        allowed_names: vec!["probe.example.invalid".into()],
        deadline_at_ms: i64::MAX,
        max_duration_ms: 2000,
    }
}

fn public_https_request(qref: Uuid, now_ms: i64) -> HttpsIpcRequest {
    let mut req = crate::attempt::https::tests::sample_request(Uuid::new_v4(), now_ms);
    req.qualification_ref = qref;
    req.run_profile = HTTPS_PUBLIC_RUN_PROFILE.into();
    req.hostname = "probe.example.invalid".into();
    req.ipv4 = "93.184.216.34".into();
    req.resolver_ipv4 = "1.1.1.1".into();
    req
}

#[test]
fn public_dns_open_is_refused_before_acquisition_while_stop_and_qualify_retain_paths() {
    let pub_q = public_qualified();
    let dir = std::env::temp_dir().join(format!("dw-pub-ctrl-{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();

    crate::qualification::with_test_env(dir.join("c.json"), dir.clone(), || {
        assert_eq!(crate::qualification::verify_image_entries(), 0);
        // 1. Public manifest refuses HostCommand::Open before acquisition/image/session/network.
        for req_profile in [HTTPS_PUBLIC_RUN_PROFILE, "autonomous-dns-genai-live-v1"] {
            let dns = public_dns_request(pub_q.manifest.qualification_ref, req_profile);
            let (client, server) = UnixStream::pair().unwrap();
            let mut client_chan = HostChannel::new(client);
            client_chan
                .send_command(&HostCommand::Open {
                    run_id: Uuid::new_v4(),
                    request: Box::new(dns),
                })
                .unwrap();
            dispatch(server, &pub_q).unwrap();
            assert!(
                matches!(client_chan.reply().unwrap(), HostReply::Refused),
                "public DNS Open must return Refused for {req_profile}"
            );
            assert_eq!(
                crate::qualification::verify_image_entries(),
                0,
                "public DNS Open refusal must precede qualification::acquisition/verify_image"
            );
        }

        // 2. Even under a LAB manifest, a public-profile DNS Open command is refused before acquisition.
        let mut lab_q = public_qualified();
        lab_q.manifest.purpose = "LAB".into();
        lab_q.manifest.run_profile = "autonomous-dns-genai-lab-v1".into();
        lab_q.manifest.resolver_ipv4 = "192.0.2.53".into();
        let (client, server) = UnixStream::pair().unwrap();
        let mut client_chan = HostChannel::new(client);
        client_chan
            .send_command(&HostCommand::Open {
                run_id: Uuid::new_v4(),
                request: Box::new(public_dns_request(
                    lab_q.manifest.qualification_ref,
                    HTTPS_PUBLIC_RUN_PROFILE,
                )),
            })
            .unwrap();
        dispatch(server, &lab_q).unwrap();
        assert!(matches!(client_chan.reply().unwrap(), HostReply::Refused));
        assert_eq!(crate::qualification::verify_image_entries(), 0);
    });

    // 3. Stop-only commands still route normally under public qualified manifest.
    let (client, server) = UnixStream::pair().unwrap();
    let mut client_chan = HostChannel::new(client);
    let run_id = Uuid::new_v4();
    client_chan
        .send_command(&HostCommand::StopRun { run_id })
        .unwrap();
    dispatch(server, &pub_q).unwrap();
    assert!(matches!(
        client_chan.reply().unwrap(),
        HostReply::RunStopped { run_id: r, .. } if r == run_id
    ));

    // 4. Qualify reply accepts exact public binding and refuses mismatched profile/resolver.
    let ok = LiveBinding {
        qualification_ref: pub_q.manifest.qualification_ref,
        release_sha256: pub_q.manifest.release_sha256.clone(),
        resolver_ipv4: "1.1.1.1".into(),
    };
    assert!(matches!(
        qualify_reply(&pub_q, &ok, HTTPS_PUBLIC_RUN_PROFILE),
        HostReply::Qualified { .. }
    ));
    assert!(matches!(
        qualify_reply(&pub_q, &ok, HTTPS_LAB_RUN_PROFILE),
        HostReply::Refused
    ));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn open_https_rejects_mismatched_envelope_run_id_before_attempt_creation() {
    let root = crate::attempt::tests::TestRootGuard::new();
    let _net = crate::network::tests::fixture::Network::new();
    let _custody = crate::custody::tests::install_fixture_map();
    crate::custody::tests::simulate_root_directory(root.path());

    let now = crate::qualification::now_ms().unwrap();
    let pub_q = public_qualified();
    let mut lab_q = public_qualified();
    lab_q.manifest.purpose = "HTTPS_LOOP_LAB".into();
    lab_q.manifest.run_profile = HTTPS_LAB_RUN_PROFILE.into();
    lab_q.manifest.resolver_ipv4 = "192.0.2.53".into();

    let pub_req = public_https_request(pub_q.manifest.qualification_ref, now);
    let mut lab_req = crate::attempt::https::tests::sample_request(Uuid::new_v4(), now);
    lab_req.qualification_ref = lab_q.manifest.qualification_ref;

    for (manifest, req) in [(&pub_q.manifest, &pub_req), (&lab_q.manifest, &lab_req)] {
        let wrong_run = Uuid::new_v4();
        assert_ne!(wrong_run, req.run_id);
        let (client, server) = UnixStream::pair().unwrap();
        let err = open_https(
            &mut HostChannel::new(server),
            manifest,
            wrong_run,
            req,
            &client,
        )
        .expect_err("mismatched OpenHttps envelope run_id must reject");
        assert_eq!(err, Fail::Config("live_host_unqualified"));
        assert!(
            !crate::attempt::dir(req.attempt).exists(),
            "mismatched OpenHttps envelope must reject before attempt dir creation"
        );
    }
}
