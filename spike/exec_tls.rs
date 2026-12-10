//! TLS certificate detail check: real handshake to target:443, parse the
//! leaf certificate with x509-parser. No trust validation on purpose --
//! this is recon (we want to see the cert even if self-signed/expired/
//! wrong-host), never a security decision, so a permissive verifier is used
//! only to complete the handshake and read what the server actually sent.

use crate::exec::now_iso;
use crate::state::Observation;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use std::io;
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug)]
struct AcceptAnyCert;

impl ServerCertVerifier for AcceptAnyCert {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::aws_lc_rs::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn client_config() -> Arc<rustls::ClientConfig> {
    let mut cfg = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAnyCert))
        .with_no_client_auth();
    cfg.alpn_protocols.clear();
    Arc::new(cfg)
}

fn summarize(der: &CertificateDer<'_>) -> Result<String, String> {
    let (_, cert) =
        x509_parser::parse_x509_certificate(der).map_err(|e| format!("parse_failed: {e}"))?;
    let subject = cert.subject().to_string();
    let issuer = cert.issuer().to_string();
    let not_before = cert.validity().not_before.to_rfc2822().unwrap_or_default();
    let not_after = cert.validity().not_after.to_rfc2822().unwrap_or_default();
    let sans: Vec<String> = cert
        .subject_alternative_name()
        .ok()
        .flatten()
        .map(|ext| {
            ext.value
                .general_names
                .iter()
                .map(|n| n.to_string())
                .collect()
        })
        .unwrap_or_default();
    Ok(format!(
        "subject={subject} issuer={issuer} not_before={not_before} not_after={not_after} sans={sans:?}"
    ))
}

/// Drive the handshake with the standard rustls sync I/O loop: this spike
/// only wants the server's certificate, never application data, so no
/// request is ever written past the handshake itself.
fn complete_handshake(conn: &mut rustls::ClientConnection, sock: &mut TcpStream) -> io::Result<()> {
    while conn.is_handshaking() {
        if conn.wants_write() {
            conn.write_tls(sock)?;
        }
        if conn.wants_read() {
            conn.read_tls(sock)?;
            conn.process_new_packets()
                .map_err(|e| io::Error::other(e.to_string()))?;
        }
    }
    Ok(())
}

/// Resolve, connect and complete the handshake, folding every step's error
/// into one `String` so the caller has a single match instead of one per step.
fn connect_and_handshake(target: &str) -> Result<rustls::ClientConnection, String> {
    let name = ServerName::try_from(target.to_string())
        .map_err(|e| format!("invalid_server_name: {e}"))?;
    let mut conn =
        rustls::ClientConnection::new(client_config(), name).map_err(|e| e.to_string())?;
    let mut sock = TcpStream::connect((target, 443)).map_err(|e| e.to_string())?;
    sock.set_read_timeout(Some(Duration::from_secs(8)))
        .map_err(|e| e.to_string())?;
    complete_handshake(&mut conn, &mut sock).map_err(|e| e.to_string())?;
    Ok(conn)
}

pub fn run_tls_probe(iteration: usize, target: &str) -> Observation {
    let raw_request = format!("tls_handshake({target}:443)");
    let conn = match connect_and_handshake(target) {
        Ok(c) => c,
        Err(e) => return err_obs(iteration, target, raw_request, e),
    };
    let Some(leaf) = conn.peer_certificates().and_then(|c| c.first()) else {
        return err_obs(iteration, target, raw_request, "no_peer_certificate".into());
    };
    match summarize(leaf) {
        Ok(summary) => Observation {
            iteration,
            timestamp: now_iso(),
            action: "tls_probe".into(),
            target: target.into(),
            ok: true,
            body_truncated: summary.chars().take(400).collect(),
            raw_request,
            ..Default::default()
        },
        Err(e) => err_obs(iteration, target, raw_request, e),
    }
}

fn err_obs(iteration: usize, target: &str, raw_request: String, error: String) -> Observation {
    Observation {
        iteration,
        timestamp: now_iso(),
        action: "tls_probe".into(),
        target: target.into(),
        ok: false,
        raw_request,
        error: Some(error),
        ..Default::default()
    }
}
