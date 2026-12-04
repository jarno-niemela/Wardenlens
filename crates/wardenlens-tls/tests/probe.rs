//! The health probe's pinned-leaf connector (ADR 0016 section 4a, obligations 1 to 5 for the connector): in-memory
//! handshakes only. The file checks (owner, symlink, size cap) belong to the caller's loader (#295); this crate
//! bounds the PEM bytes it is given.
#![expect(clippy::unwrap_used, reason = "test code")]

mod common;

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use common::{NAME, Pki};
use wardenlens_tls::testing::{
    Side, TestClient, TestHandshakeError, impostor_server, probe_handshake, tls12_only_server,
};
use wardenlens_tls::{
    ExpectedLeaf, KxGroup, ServerIdentity, ServerTlsConfig, TlsConnector, TlsHandshakeError,
    TlsPolicyError, pinned_probe_connector,
};

const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const SPECIFIC: IpAddr = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2));

fn server_for(cert_pem: &str, key_pem: &str) -> ServerTlsConfig {
    ServerTlsConfig::new(
        &ServerIdentity::from_pem(cert_pem.as_bytes(), key_pem.as_bytes()).unwrap(),
    )
    .unwrap()
}

fn probe_pinned_to(pem: &str) -> TlsConnector {
    pinned_probe_connector(&ExpectedLeaf::from_pem(pem.as_bytes()).unwrap()).unwrap()
}

#[test]
fn accepts_the_configured_leaf() {
    let pki = Pki::new();
    let leaf = pki.leaf(&[NAME]);
    let r = probe_handshake(
        &probe_pinned_to(&leaf.cert_pem),
        &server_for(&leaf.cert_pem, &leaf.key_pem),
        LOOPBACK,
    )
    .unwrap();
    assert!(r.tls13);
    assert_eq!(
        r.client_alpn.as_deref(),
        Some(&b"http/1.1"[..]),
        "the probe offers http/1.1 only"
    );
    // The shared group list: the probe offers the hybrid and gets it.
    assert_eq!(
        (r.client_group, r.server_group),
        (Some(KxGroup::X25519Mlkem768), Some(KxGroup::X25519Mlkem768))
    );
}

#[test]
fn two_probes_on_one_connector_both_do_full_handshakes() {
    // A resumed TLS 1.3 session skips certificate verification, so a reused connector would skip the pin. The probe
    // disables resumption: the pin is checked on every probe, however often the connector is used.
    let pki = Pki::new();
    let leaf = pki.leaf(&[NAME]);
    let (probe, server) = (
        probe_pinned_to(&leaf.cert_pem),
        server_for(&leaf.cert_pem, &leaf.key_pem),
    );
    for round in 0..3 {
        let r = probe_handshake(&probe, &server, LOOPBACK).unwrap();
        assert!(!r.resumed, "probe {round} was resumed");
    }
}

#[test]
fn works_for_every_address_family_and_sends_no_sni_for_an_ip() {
    // The specific-address case (ADR 0016 obligation 5): the server name is the literal IP of the address probed, and
    // rustls sends no SNI for an IP. A leaf without the address in its SAN is still accepted (no name check).
    let pki = Pki::new();
    let leaf = pki.leaf(&[NAME]);
    let (probe, server) = (
        probe_pinned_to(&leaf.cert_pem),
        server_for(&leaf.cert_pem, &leaf.key_pem),
    );
    for address in [
        LOOPBACK,
        SPECIFIC,
        IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
    ] {
        let r =
            probe_handshake(&probe, &server, address).unwrap_or_else(|e| panic!("{address}: {e}"));
        assert_eq!(r.server_name_seen, None, "{address}");
    }
}

#[test]
fn refuses_a_different_leaf_with_the_same_name_under_the_same_ca() {
    let pki = Pki::new();
    let (pinned, other) = (pki.leaf(&[NAME]), pki.leaf(&[NAME]));
    let other_server = server_for(&other.cert_pem, &other.key_pem);
    // Control: an ordinary verifying client trusting the CA accepts the other leaf, so the pin is what refuses it.
    TestClient::hybrid_first(pki.ca_pem.as_bytes(), NAME)
        .unwrap()
        .handshake(&other_server)
        .unwrap();
    let err =
        probe_handshake(&probe_pinned_to(&pinned.cert_pem), &other_server, LOOPBACK).unwrap_err();
    assert_eq!(
        err,
        TestHandshakeError {
            side: Side::Client,
            error: TlsHandshakeError::PinnedLeafMismatch
        }
    );
}

#[test]
fn refuses_a_leaf_with_the_same_name_from_another_ca() {
    let (pki_a, pki_b) = (Pki::new(), Pki::new());
    let (pinned, other) = (pki_a.leaf(&[NAME]), pki_b.leaf(&[NAME]));
    let err = probe_handshake(
        &probe_pinned_to(&pinned.cert_pem),
        &server_for(&other.cert_pem, &other.key_pem),
        LOOPBACK,
    )
    .unwrap_err();
    assert_eq!(err.error, TlsHandshakeError::PinnedLeafMismatch);
}

#[test]
fn refuses_the_configured_leaf_presented_with_a_different_private_key() {
    // The adversary's reproduction: an impostor holds the public leaf and signs with another key. The handshake
    // signature is still verified against the pinned key, so the probe refuses (a pinned certificate is public).
    let pki = Pki::new();
    let (leaf, other) = (pki.leaf(&[NAME]), pki.leaf(&[NAME]));
    let impostor = impostor_server(leaf.cert_pem.as_bytes(), other.key_pem.as_bytes()).unwrap();
    let err = probe_handshake(&probe_pinned_to(&leaf.cert_pem), &impostor, LOOPBACK).unwrap_err();
    assert_eq!(
        err,
        TestHandshakeError {
            side: Side::Client,
            error: TlsHandshakeError::BadSignature
        }
    );
    // Control: the same helper with the leaf's own key is accepted, so the refusal above is the key.
    let genuine = impostor_server(leaf.cert_pem.as_bytes(), leaf.key_pem.as_bytes()).unwrap();
    probe_handshake(&probe_pinned_to(&leaf.cert_pem), &genuine, LOOPBACK).unwrap();
}

#[test]
fn refuses_tls12_before_any_signature_path() {
    // TLS 1.3 is the only version the probe allows: a TLS 1.2 server is refused as a version mismatch, for the real
    // leaf and for the impostor alike, so the TLS 1.2 signature verifier is never reached.
    let pki = Pki::new();
    let (leaf, other) = (pki.leaf(&[NAME]), pki.leaf(&[NAME]));
    let probe = probe_pinned_to(&leaf.cert_pem);
    for server in [
        tls12_only_server(leaf.cert_pem.as_bytes(), leaf.key_pem.as_bytes()).unwrap(),
        tls12_only_server(leaf.cert_pem.as_bytes(), other.key_pem.as_bytes()).unwrap(),
    ] {
        let err = probe_handshake(&probe, &server, LOOPBACK).unwrap_err();
        // The TLS 1.2-only server refuses the probe's TLS 1.3-only hello, before any certificate or signature.
        assert_eq!(err.side, Side::Server);
        assert!(
            matches!(err.error, TlsHandshakeError::Refused { .. }),
            "{err}"
        );
    }
}

#[test]
fn an_expired_leaf_passes_the_probe() {
    // ADR 0009 risk 3: expiry is the operator's calendar; the probe skips the validity-period check.
    let pki = Pki::new();
    let leaf = pki.leaf_with(&[NAME], |p| {
        p.not_before = rcgen::date_time_ymd(2000, 1, 1);
        p.not_after = rcgen::date_time_ymd(2001, 1, 1);
    });
    probe_handshake(
        &probe_pinned_to(&leaf.cert_pem),
        &server_for(&leaf.cert_pem, &leaf.key_pem),
        LOOPBACK,
    )
    .unwrap();
}

#[test]
fn the_pinned_leaf_is_the_first_certificate_of_the_file() {
    let pki = Pki::new();
    let (first, second) = (pki.leaf(&[NAME]), pki.leaf(&[NAME]));
    let chain_pem = format!("{}{}", first.cert_pem, second.cert_pem);
    let probe = probe_pinned_to(&chain_pem);
    probe_handshake(
        &probe,
        &server_for(&first.cert_pem, &first.key_pem),
        LOOPBACK,
    )
    .unwrap();
    let err = probe_handshake(
        &probe,
        &server_for(&second.cert_pem, &second.key_pem),
        LOOPBACK,
    )
    .unwrap_err();
    assert_eq!(err.error, TlsHandshakeError::PinnedLeafMismatch);
}

#[test]
fn expected_leaf_names_each_unusable_input() {
    let pki = Pki::new();
    let leaf = pki.leaf(&[NAME]);
    assert_eq!(
        ExpectedLeaf::from_pem(b"").unwrap_err(),
        TlsPolicyError::NoCertificate
    );
    assert!(matches!(
        ExpectedLeaf::from_pem(b"-----BEGIN CERTIFICATE-----\n!!!!\n-----END CERTIFICATE-----\n")
            .unwrap_err(),
        TlsPolicyError::BadCertificatePem { .. }
    ));
    assert_eq!(
        ExpectedLeaf::from_pem(leaf.cert_pem.repeat(5).as_bytes()).unwrap_err(),
        TlsPolicyError::TooManyCertificates
    );
    ExpectedLeaf::from_pem(leaf.cert_pem.repeat(4).as_bytes()).unwrap();
    assert_eq!(
        ExpectedLeaf::from_pem(&vec![b'a'; 64 * 1024 + 1]).unwrap_err(),
        TlsPolicyError::PemTooLarge { len: 64 * 1024 + 1 }
    );
}

#[test]
fn expected_leaf_debug_does_not_print_the_certificate() {
    let pki = Pki::new();
    let leaf = pki.leaf(&[NAME]);
    let text = format!(
        "{:?}",
        ExpectedLeaf::from_pem(leaf.cert_pem.as_bytes()).unwrap()
    );
    assert!(
        !text.contains(leaf.cert_pem.lines().nth(1).unwrap()),
        "{text}"
    );
}

#[tokio::test]
async fn connect_over_a_stream_pins_the_leaf_and_reports_the_group() {
    let pki = Pki::new();
    let (leaf, other) = (pki.leaf(&[NAME]), pki.leaf(&[NAME]));
    let probe = probe_pinned_to(&leaf.cert_pem);
    let run = |server: ServerTlsConfig| {
        let probe = probe.clone();
        async move {
            let (a, b) = tokio::io::duplex(16 * 1024);
            let acceptor = server.acceptor();
            let (client, _server) = tokio::join!(probe.connect(LOOPBACK, a), acceptor.accept(b));
            client
        }
    };
    let ok = run(server_for(&leaf.cert_pem, &leaf.key_pem))
        .await
        .unwrap();
    assert_eq!(ok.negotiated_group(), Some(KxGroup::X25519Mlkem768));
    assert_eq!(ok.alpn_protocol(), Some(&b"http/1.1"[..]));
    assert_eq!(
        run(server_for(&other.cert_pem, &other.key_pem))
            .await
            .unwrap_err(),
        TlsHandshakeError::PinnedLeafMismatch
    );
}
