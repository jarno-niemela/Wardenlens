//! In-memory handshakes against the production server config (ADR 0016 Decision 2 and 8.1, ADR 0009 section 8.5).
//! No sockets: rustls connection pairs pumped through buffers, and `tokio::io::duplex` for the stream types.
#![expect(clippy::unwrap_used, reason = "test code")]

mod common;

use std::io;
use std::net::{IpAddr, Ipv4Addr};

use common::{NAME, Pki};
use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};
use wardenlens_tls::testing::{Side, TestClient, TestHandshakeError};
use wardenlens_tls::{
    ExpectedLeaf, KxGroup, ServerIdentity, ServerTlsConfig, TlsHandshakeError, TlsPolicyError,
    pinned_probe_connector,
};

/// Hang guard (TEST-5): an in-memory handshake that stops making progress fails (the unwrap of a 30 s timeout)
/// instead of hanging.
async fn guard<T>(work: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(30), work)
        .await
        .unwrap()
}

struct Fixture {
    pki: Pki,
    cert_pem: String,
    key_pem: String,
    server: ServerTlsConfig,
}

fn fixture() -> Fixture {
    let pki = Pki::new();
    let leaf = pki.leaf(&[NAME, "127.0.0.2"]);
    let server = ServerTlsConfig::new(
        &ServerIdentity::from_pem(leaf.cert_pem.as_bytes(), leaf.key_pem.as_bytes()).unwrap(),
    )
    .unwrap();
    Fixture {
        pki,
        cert_pem: leaf.cert_pem,
        key_pem: leaf.key_pem,
        server,
    }
}

// ---- criterion 1: the hybrid, on both sides ----

#[test]
fn hybrid_first_client_negotiates_x25519mlkem768_on_both_sides() {
    let f = fixture();
    let r = TestClient::hybrid_first(f.pki.ca_pem.as_bytes(), NAME)
        .unwrap()
        .handshake(&f.server)
        .unwrap();
    assert_eq!(r.client_group, Some(KxGroup::X25519Mlkem768));
    assert_eq!(r.server_group, Some(KxGroup::X25519Mlkem768));
    assert!(r.tls13);
    assert!(!r.hello_retry_request);
    assert_eq!(r.client_flights, 2);
}

// ---- criterion 2: classical fallback ----

#[test]
fn x25519_only_client_completes_with_x25519() {
    let f = fixture();
    let r = TestClient::x25519_only(f.pki.ca_pem.as_bytes(), NAME)
        .unwrap()
        .handshake(&f.server)
        .unwrap();
    assert_eq!(
        (r.client_group, r.server_group),
        (Some(KxGroup::X25519), Some(KxGroup::X25519))
    );
}

#[test]
fn secp256r1_only_client_completes_with_secp256r1() {
    let f = fixture();
    let r = TestClient::secp256r1_only(f.pki.ca_pem.as_bytes(), NAME)
        .unwrap()
        .handshake(&f.server)
        .unwrap();
    assert_eq!(
        (r.client_group, r.server_group),
        (Some(KxGroup::Secp256r1), Some(KxGroup::Secp256r1))
    );
}

#[test]
fn pure_mlkem768_client_is_refused_with_no_kx_groups_in_common() {
    let f = fixture();
    let err = TestClient::pure_mlkem768(f.pki.ca_pem.as_bytes(), NAME)
        .unwrap()
        .handshake(&f.server)
        .unwrap_err();
    assert_eq!(
        err,
        TestHandshakeError {
            side: Side::Server,
            error: TlsHandshakeError::NoKxGroupsInCommon
        }
    );
}

// ---- criterion 3: TLS 1.3 only, ALPN ----

#[test]
fn tls12_only_client_is_refused() {
    let f = fixture();
    // Control: the same trust and name with TLS 1.3 completes, so the refusal below is the protocol version.
    TestClient::hybrid_first(f.pki.ca_pem.as_bytes(), NAME)
        .unwrap()
        .handshake(&f.server)
        .unwrap();
    let err = TestClient::tls12_only(f.pki.ca_pem.as_bytes(), NAME)
        .unwrap()
        .handshake(&f.server)
        .unwrap_err();
    assert_eq!(err.side, Side::Server);
    assert!(
        matches!(err.error, TlsHandshakeError::Refused { .. }),
        "{err}"
    );
}

#[test]
fn alpn_negotiates_h2_for_an_h2_and_http11_client() {
    let f = fixture();
    let r = TestClient::hybrid_first(f.pki.ca_pem.as_bytes(), NAME)
        .unwrap()
        .with_alpn(&[b"h2", b"http/1.1"])
        .handshake(&f.server)
        .unwrap();
    assert_eq!(r.server_alpn.as_deref(), Some(&b"h2"[..]));
    assert_eq!(r.client_alpn.as_deref(), Some(&b"h2"[..]));
}

#[test]
fn alpn_follows_the_server_preference_when_the_client_lists_http11_first() {
    let f = fixture();
    let r = TestClient::hybrid_first(f.pki.ca_pem.as_bytes(), NAME)
        .unwrap()
        .with_alpn(&[b"http/1.1", b"h2"])
        .handshake(&f.server)
        .unwrap();
    assert_eq!(
        r.server_alpn.as_deref(),
        Some(&b"h2"[..]),
        "the server's order (h2 first) wins"
    );
}

#[test]
fn alpn_negotiates_http11_for_an_http11_only_client() {
    let f = fixture();
    let r = TestClient::hybrid_first(f.pki.ca_pem.as_bytes(), NAME)
        .unwrap()
        .with_alpn(&[b"http/1.1"])
        .handshake(&f.server)
        .unwrap();
    assert_eq!(r.server_alpn.as_deref(), Some(&b"http/1.1"[..]));
    assert_eq!(r.client_alpn.as_deref(), Some(&b"http/1.1"[..]));
}

#[test]
fn a_client_offering_no_known_alpn_protocol_is_refused() {
    let f = fixture();
    let err = TestClient::hybrid_first(f.pki.ca_pem.as_bytes(), NAME)
        .unwrap()
        .with_alpn(&[b"spdy/3"])
        .handshake(&f.server)
        .unwrap_err();
    assert_eq!(err.side, Side::Server);
    assert!(
        matches!(err.error, TlsHandshakeError::Refused { .. }),
        "{err}"
    );
}

// ---- ADR 0016 Decision 8.5: the retry behaviour of a server that follows the client's order ----

#[test]
fn hybrid_first_client_sending_only_an_x25519_share_is_upgraded_by_a_retry() {
    let f = fixture();
    let r = TestClient::hybrid_first_x25519_share(f.pki.ca_pem.as_bytes(), NAME)
        .unwrap()
        .handshake(&f.server)
        .unwrap();
    // The proof of the retry is the hybrid after an X25519-only share; the flight count is an extra assertion.
    assert_eq!(
        (r.client_group, r.server_group),
        (Some(KxGroup::X25519Mlkem768), Some(KxGroup::X25519Mlkem768))
    );
    assert!(r.hello_retry_request);
    assert_eq!(r.client_flights, 3);
}

#[test]
fn a_client_listing_x25519_first_stays_classical_without_a_retry() {
    let f = fixture();
    let r = TestClient::x25519_first(f.pki.ca_pem.as_bytes(), NAME)
        .unwrap()
        .handshake(&f.server)
        .unwrap();
    assert_eq!(
        (r.client_group, r.server_group),
        (Some(KxGroup::X25519), Some(KxGroup::X25519))
    );
    assert!(!r.hello_retry_request);
    assert_eq!(r.client_flights, 2);
}

// ---- no client authentication, names and anchors (the ADR 0009 M2 facts, re-observed with aws_lc_rs) ----

#[test]
fn a_client_without_a_certificate_is_accepted() {
    let f = fixture();
    // Every TestClient is built without client auth; completing proves the server did not demand a certificate.
    TestClient::x25519_only(f.pki.ca_pem.as_bytes(), NAME)
        .unwrap()
        .handshake(&f.server)
        .unwrap();
}

#[test]
fn a_name_not_in_the_san_is_refused() {
    let f = fixture();
    let err = TestClient::hybrid_first(f.pki.ca_pem.as_bytes(), NAME)
        .unwrap()
        .with_server_name("other.example.test")
        .unwrap()
        .handshake(&f.server)
        .unwrap_err();
    assert_eq!(err.side, Side::Client);
    assert!(
        matches!(err.error, TlsHandshakeError::Refused { .. }),
        "{err}"
    );
}

#[test]
fn an_ip_san_is_accepted() {
    let f = fixture();
    TestClient::hybrid_first(f.pki.ca_pem.as_bytes(), NAME)
        .unwrap()
        .with_server_name("127.0.0.2")
        .unwrap()
        .handshake(&f.server)
        .unwrap();
}

#[test]
fn a_leaf_used_as_the_trust_anchor_is_refused() {
    let f = fixture();
    let err = TestClient::leaf_as_trust_anchor(f.cert_pem.as_bytes(), NAME)
        .unwrap()
        .handshake(&f.server)
        .unwrap_err();
    assert_eq!(err.side, Side::Client);
    match err.error {
        TlsHandshakeError::Refused { cause } => assert!(cause.contains("UnknownIssuer"), "{cause}"),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn test_client_constructors_report_each_policy_error() {
    let f = fixture();
    assert_eq!(
        TestClient::hybrid_first(b"", NAME).unwrap_err(),
        TlsPolicyError::NoCertificate
    );
    assert_eq!(
        TestClient::hybrid_first(f.pki.ca_pem.as_bytes(), "not a name!").unwrap_err(),
        TlsPolicyError::BadServerName
    );
    let client = TestClient::hybrid_first(f.pki.ca_pem.as_bytes(), NAME).unwrap();
    assert_eq!(
        client.with_server_name("").unwrap_err(),
        TlsPolicyError::BadServerName
    );
}

// ---- identity parsing ----

#[test]
fn identity_refuses_a_key_that_does_not_belong_to_the_leaf() {
    let f = fixture();
    let other = f.pki.leaf(&[NAME]);
    assert_eq!(
        ServerIdentity::from_pem(f.cert_pem.as_bytes(), other.key_pem.as_bytes()).unwrap_err(),
        TlsPolicyError::KeyMismatch
    );
}

#[test]
fn identity_names_each_unusable_input() {
    let f = fixture();
    let (cert, key) = (f.cert_pem.as_bytes(), f.key_pem.as_bytes());
    assert_eq!(
        ServerIdentity::from_pem(b"", key).unwrap_err(),
        TlsPolicyError::NoCertificate
    );
    assert_eq!(
        ServerIdentity::from_pem(b"hello", key).unwrap_err(),
        TlsPolicyError::NoCertificate
    );
    assert!(matches!(
        ServerIdentity::from_pem(
            b"-----BEGIN CERTIFICATE-----\n!!!!\n-----END CERTIFICATE-----\n",
            key
        )
        .unwrap_err(),
        TlsPolicyError::BadCertificatePem { .. }
    ));
    assert_eq!(
        ServerIdentity::from_pem(cert, b"").unwrap_err(),
        TlsPolicyError::NoPrivateKey
    );
    // An encrypted key is a key the crate cannot use without a passphrase, not "no key" (ERR-6).
    let encrypted =
        b"-----BEGIN ENCRYPTED PRIVATE KEY-----\nAAAA\n-----END ENCRYPTED PRIVATE KEY-----\n";
    assert_eq!(
        ServerIdentity::from_pem(cert, encrypted).unwrap_err(),
        TlsPolicyError::EncryptedPrivateKey
    );
    let legacy = b"-----BEGIN EC PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\nDEK-Info: AES-128-CBC,00\n\nAAAA\n-----END EC PRIVATE KEY-----\n";
    assert_eq!(
        ServerIdentity::from_pem(cert, legacy).unwrap_err(),
        TlsPolicyError::EncryptedPrivateKey
    );
    // A certificate where a key is expected is "no private key": the block is not a key.
    assert_eq!(
        ServerIdentity::from_pem(cert, cert).unwrap_err(),
        TlsPolicyError::NoPrivateKey
    );
    assert!(matches!(
        ServerIdentity::from_pem(
            cert,
            b"-----BEGIN PRIVATE KEY-----\n!!!!\n-----END PRIVATE KEY-----\n"
        )
        .unwrap_err(),
        TlsPolicyError::BadPrivateKeyPem { .. }
    ));
    // Valid PEM and valid base64, but not a key the provider can use.
    assert!(matches!(
        ServerIdentity::from_pem(
            cert,
            b"-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n"
        )
        .unwrap_err(),
        TlsPolicyError::UnsupportedKey { .. }
    ));
    // A certificate block that is valid PEM but not an X.509 certificate.
    assert!(matches!(
        ServerIdentity::from_pem(
            b"-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
            key
        )
        .unwrap_err(),
        TlsPolicyError::BadCertificate { .. }
    ));
}

#[test]
fn identity_caps_the_chain_at_four_certificates_and_the_input_at_64_kib() {
    let f = fixture();
    let key = f.key_pem.as_bytes();
    let chain = |n: usize| f.cert_pem.repeat(n);
    ServerIdentity::from_pem(chain(1).as_bytes(), key).unwrap();
    ServerIdentity::from_pem(chain(4).as_bytes(), key).unwrap();
    assert_eq!(
        ServerIdentity::from_pem(chain(5).as_bytes(), key).unwrap_err(),
        TlsPolicyError::TooManyCertificates
    );
    // Exactly 64 KiB passes the size check; one byte more is refused before any parsing.
    let mut at_cap = f.cert_pem.clone().into_bytes();
    at_cap.resize(64 * 1024, b'\n');
    ServerIdentity::from_pem(&at_cap, key).unwrap();
    ExpectedLeaf::from_pem(&at_cap).unwrap();
    at_cap.push(b'\n');
    assert_eq!(
        ServerIdentity::from_pem(&at_cap, key).unwrap_err(),
        TlsPolicyError::PemTooLarge { len: 64 * 1024 + 1 }
    );
    assert_eq!(
        ExpectedLeaf::from_pem(&at_cap).unwrap_err(),
        TlsPolicyError::PemTooLarge { len: 64 * 1024 + 1 }
    );
    let mut big_key = f.key_pem.clone().into_bytes();
    big_key.resize(64 * 1024 + 1, b'\n');
    assert_eq!(
        ServerIdentity::from_pem(f.cert_pem.as_bytes(), &big_key).unwrap_err(),
        TlsPolicyError::PemTooLarge { len: 64 * 1024 + 1 }
    );
}

#[test]
fn debug_output_names_no_key_material() {
    let f = fixture();
    let identity = ServerIdentity::from_pem(f.cert_pem.as_bytes(), f.key_pem.as_bytes()).unwrap();
    let body = f.key_pem.lines().nth(1).unwrap();
    for text in [
        format!("{identity:?}"),
        format!("{:?}", f.server),
        format!("{:?}", f.server.acceptor()),
    ] {
        assert!(!text.contains(body) && !text.contains("PRIVATE"), "{text}");
    }
}

// ---- reload ----

#[test]
fn reload_changes_the_identity_new_connections_see() {
    let f = fixture();
    let acceptor_before = f.server.acceptor();
    let first = TestClient::hybrid_first(f.pki.ca_pem.as_bytes(), NAME)
        .unwrap()
        .handshake(&f.server)
        .unwrap();
    let second_leaf = f.pki.leaf(&[NAME]);
    f.server.reload(
        &ServerIdentity::from_pem(
            second_leaf.cert_pem.as_bytes(),
            second_leaf.key_pem.as_bytes(),
        )
        .unwrap(),
    );
    let after = TestClient::hybrid_first(f.pki.ca_pem.as_bytes(), NAME)
        .unwrap()
        .handshake(&f.server)
        .unwrap();
    let expected = ExpectedLeaf::from_pem(second_leaf.cert_pem.as_bytes()).unwrap();
    assert_ne!(first.server_leaf_der, after.server_leaf_der);
    // The pinned probe for the new leaf now accepts what is served, through an acceptor made before the reload.
    let connector = pinned_probe_connector(&expected).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    rt.block_on(guard(async {
        let (a, b) = duplex(16 * 1024);
        let (client, server) = tokio::join!(
            connector.connect(IpAddr::V4(Ipv4Addr::LOCALHOST), a),
            acceptor_before.accept(b)
        );
        client.unwrap();
        server.unwrap();
    }));
}

// ---- the opaque stream types over an in-memory stream ----

#[tokio::test]
async fn acceptor_and_client_exchange_data_and_report_group_and_alpn() {
    let fx = fixture();
    let acceptor = fx.server.acceptor();
    let client = TestClient::hybrid_first(fx.pki.ca_pem.as_bytes(), NAME)
        .unwrap()
        .with_alpn(&[b"http/1.1"]);
    let (client_end, server_end) = duplex(16 * 1024);
    let (client_tls, server_tls) =
        tokio::join!(client.connect(client_end), acceptor.accept(server_end));
    let (mut client_tls, mut server_tls) = (client_tls.unwrap(), server_tls.unwrap());
    let hybrid = Some(KxGroup::X25519Mlkem768);
    assert_eq!(
        (client_tls.negotiated_group(), server_tls.negotiated_group()),
        (hybrid, hybrid)
    );
    let http11 = Some(&b"http/1.1"[..]);
    assert_eq!(
        (client_tls.alpn_protocol(), server_tls.alpn_protocol()),
        (http11, http11)
    );
    client_tls.write_all(b"ping").await.unwrap();
    client_tls.flush().await.unwrap();
    let mut buf = [0_u8; 4];
    server_tls.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"ping");
    server_tls.write_all(b"pong").await.unwrap();
    server_tls.flush().await.unwrap();
    client_tls.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"pong");
    server_tls.shutdown().await.unwrap();
    assert_eq!(client_tls.read(&mut buf).await.unwrap(), 0);
}

/// The stream forwards the vectored write of the TLS layer beneath it (hyper picks queued or
/// flat writes by `is_write_vectored`; a default `false` would copy every body byte), and the
/// bytes of every slice arrive, in order.
#[tokio::test]
async fn the_stream_forwards_vectored_writes() {
    use std::io::IoSlice;
    use tokio::io::AsyncWrite;
    let fx = fixture();
    let acceptor = fx.server.acceptor();
    let client = TestClient::hybrid_first(fx.pki.ca_pem.as_bytes(), NAME).unwrap();
    let (client_end, server_end) = duplex(16 * 1024);
    let (client_tls, server_tls) =
        tokio::join!(client.connect(client_end), acceptor.accept(server_end));
    let (mut client_tls, mut server_tls) = (client_tls.unwrap(), server_tls.unwrap());
    assert!(
        server_tls.is_write_vectored(),
        "tokio-rustls's stream takes vectored writes; the wrapper must say so"
    );
    let parts = [
        IoSlice::new(b"ab"),
        IoSlice::new(b"cd"),
        IoSlice::new(b"ef"),
    ];
    let n = server_tls.write_vectored(&parts).await.unwrap();
    assert_eq!(n, 6, "every slice is written, not only the first");
    server_tls.flush().await.unwrap();
    let mut got = vec![0_u8; n];
    client_tls.read_exact(&mut got).await.unwrap();
    assert_eq!(&got[..], &b"abcdef"[..n]);
}

#[tokio::test]
async fn acceptor_reports_each_handshake_failure_by_cause() {
    let f = fixture();
    let acceptor = f.server.acceptor();

    let (a, b) = duplex(16 * 1024);
    let client = TestClient::pure_mlkem768(f.pki.ca_pem.as_bytes(), NAME).unwrap();
    let (_, s) = tokio::join!(client.connect(a), acceptor.accept(b));
    assert_eq!(s.unwrap_err(), TlsHandshakeError::NoKxGroupsInCommon);

    let (a, b) = duplex(16 * 1024);
    let client = TestClient::tls12_only(f.pki.ca_pem.as_bytes(), NAME).unwrap();
    let (_, s) = tokio::join!(client.connect(a), acceptor.accept(b));
    assert!(matches!(s.unwrap_err(), TlsHandshakeError::Refused { .. }));

    // The peer vanishes before sending anything: a transport failure, not a TLS one.
    let (a, b) = duplex(16 * 1024);
    drop(a);
    match acceptor.accept(b).await.unwrap_err() {
        TlsHandshakeError::Transport { kind, .. } => assert_eq!(kind, io::ErrorKind::UnexpectedEof),
        other => panic!("unexpected {other:?}"),
    }
}

/// #704: an accepted connection buffers at most 16 KiB of outgoing plaintext (`SEND_BUFFER_LIMIT`),
/// so that what an application queues behind a body (an HTTP/2 keep-alive `PING`) is not stuck
/// behind a slow reader's whole buffer. A peer that reads nothing sees writes wait after the
/// limit plus what the transport itself holds, however large each write is.
#[tokio::test]
async fn an_accepted_stream_takes_only_a_bounded_amount_of_plaintext_from_a_peer_that_reads_nothing()
 {
    let fx = fixture();
    let acceptor = fx.server.acceptor();
    let client = TestClient::hybrid_first(fx.pki.ca_pem.as_bytes(), NAME).unwrap();
    let transport = 1024;
    let (client_end, server_end) = duplex(transport);
    let (client_tls, server_tls) =
        tokio::join!(client.connect(client_end), acceptor.accept(server_end));
    let (_client_tls, mut server_tls) = (client_tls.unwrap(), server_tls.unwrap());
    let big = vec![9_u8; 1024 * 1024];
    let mut taken = 0_usize;
    for _ in 0..64 {
        match tokio::time::timeout(std::time::Duration::from_millis(50), server_tls.write(&big))
            .await
        {
            Ok(n) => taken = taken.saturating_add(n.unwrap()),
            Err(_) => break,
        }
    }
    assert!(taken > 0, "nothing was accepted");
    // The limit, one record's overhead and what the transport holds; a mutant without the limit
    // takes the whole 1 MiB in its first write.
    assert!(
        taken
            <= 16_usize
                .saturating_mul(1024)
                .saturating_add(transport)
                .saturating_add(1024),
        "the stream took {taken} bytes of plaintext from a peer that reads nothing"
    );
}
