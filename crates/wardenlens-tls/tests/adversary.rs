//! Adversarial tests (PR #510, round 1): handshake policy edge cases, the pinned probe, identity parsing and reload.
//! Every test should pass if the code meets ADR 0016 and its own rustdoc.
#![cfg(feature = "testing")]
#![expect(clippy::unwrap_used, reason = "test code")]

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;

use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair, SignatureAlgorithm};
use rustls::crypto::SupportedKxGroup;
use rustls::crypto::aws_lc_rs::{self, kx_group};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, ClientConnection, NamedGroup, RootCertStore};
use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};
use wardenlens_tls::testing::{impostor_server, probe_handshake};
use wardenlens_tls::{
    ExpectedLeaf, KxGroup, ServerIdentity, ServerTlsConfig, TlsHandshakeError, TlsPolicyError,
    pinned_probe_connector,
};

const NAME: &str = "nvr.example.test";
const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// Hang guard (TEST-5): an in-memory handshake that stops making progress fails (the unwrap of a 30 s timeout)
/// instead of hanging.
async fn guard<T>(work: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(30), work)
        .await
        .unwrap()
}

struct Ca {
    pem: String,
    issuer: Issuer<'static, KeyPair>,
}

struct Leaf {
    cert: String,
    key: String,
}

fn ca() -> Ca {
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let pem = params.self_signed(&key).unwrap().pem();
    Ca {
        pem,
        issuer: Issuer::new(params, key),
    }
}

fn leaf_with(
    ca: &Ca,
    alg: &'static SignatureAlgorithm,
    tweak: impl FnOnce(&mut CertificateParams),
) -> Leaf {
    let key = KeyPair::generate_for(alg).unwrap();
    let mut params = CertificateParams::new(vec![NAME.to_owned()]).unwrap();
    tweak(&mut params);
    let cert = params.signed_by(&key, &ca.issuer).unwrap();
    Leaf {
        cert: cert.pem(),
        key: key.serialize_pem(),
    }
}

fn leaf(ca: &Ca) -> Leaf {
    leaf_with(ca, &rcgen::PKCS_ECDSA_P256_SHA256, |_| {})
}

fn server(l: &Leaf) -> ServerTlsConfig {
    ServerTlsConfig::new(&ServerIdentity::from_pem(l.cert.as_bytes(), l.key.as_bytes()).unwrap())
        .unwrap()
}

fn der(pem: &str) -> Vec<u8> {
    CertificateDer::from_pem_slice(pem.as_bytes())
        .unwrap()
        .as_ref()
        .to_vec()
}

/// A rustls client with an arbitrary group list (in this order) and ALPN list, TLS 1.3 only.
fn raw_client(
    ca_pem: &str,
    groups: Vec<&'static dyn SupportedKxGroup>,
    alpn: &[&[u8]],
) -> Arc<ClientConfig> {
    let mut roots = RootCertStore::empty();
    for c in CertificateDer::pem_slice_iter(ca_pem.as_bytes()) {
        roots.add(c.unwrap()).unwrap();
    }
    let mut provider = aws_lc_rs::default_provider();
    provider.kx_groups = groups;
    let mut cfg = ClientConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    cfg.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    Arc::new(cfg)
}

#[derive(Debug)]
struct Outcome {
    client_group: Option<NamedGroup>,
    server_group: Option<KxGroup>,
    server_alpn: Option<Vec<u8>>,
}

/// Run `client` against the production acceptor over an in-memory duplex stream.
fn run(client: Arc<ClientConfig>, srv: &ServerTlsConfig) -> Result<Outcome, String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let acceptor = srv.acceptor();
    rt.block_on(guard(async move {
        let (a, b) = duplex(1 << 20);
        let connector = tokio_rustls::TlsConnector::from(client);
        let name = ServerName::try_from(NAME.to_owned()).unwrap();
        let (c, s) = tokio::join!(connector.connect(name, a), acceptor.accept(b));
        let s = s.map_err(|e| format!("server: {e}"))?;
        let c = c.map_err(|e| format!("client: {e}"))?;
        Ok(Outcome {
            client_group: c
                .get_ref()
                .1
                .negotiated_key_exchange_group()
                .map(SupportedKxGroup::name),
            server_group: s.negotiated_group(),
            server_alpn: s.alpn_protocol().map(<[u8]>::to_vec),
        })
    }))
}

// ---- handshake policy: odd client orders, retries, secp384r1, ALPN edges ----

#[test]
fn secp384r1_only_client_completes_with_secp384r1() {
    let ca = ca();
    let srv = server(&leaf(&ca));
    let o = run(
        raw_client(&ca.pem, vec![kx_group::SECP384R1], &[b"h2"]),
        &srv,
    )
    .unwrap();
    assert_eq!(o.client_group, Some(NamedGroup::secp384r1));
    assert_eq!(o.server_group, Some(KxGroup::Secp384r1));
}

#[test]
fn the_client_order_wins_even_when_a_classical_group_is_listed_before_the_hybrid() {
    // ADR 0016 Decision 2: the server's list decides membership, the client's order wins.
    let ca = ca();
    let srv = server(&leaf(&ca));
    let o = run(
        raw_client(
            &ca.pem,
            vec![kx_group::SECP384R1, kx_group::X25519MLKEM768],
            &[b"h2"],
        ),
        &srv,
    )
    .unwrap();
    assert_eq!(o.server_group, Some(KxGroup::Secp384r1));
}

#[test]
fn a_client_listing_an_unsupported_hybrid_first_gets_the_policy_hybrid_by_retry() {
    // secp256r1MLKEM768 is outside the policy list; its share is useless, the server must retry for X25519MLKEM768.
    let ca = ca();
    let srv = server(&leaf(&ca));
    let o = run(
        raw_client(
            &ca.pem,
            vec![
                kx_group::SECP256R1MLKEM768,
                kx_group::X25519MLKEM768,
                kx_group::X25519,
            ],
            &[b"h2"],
        ),
        &srv,
    )
    .unwrap();
    assert_eq!(o.server_group, Some(KxGroup::X25519Mlkem768));
    assert_eq!(o.client_group, Some(NamedGroup::X25519MLKEM768));
}

#[test]
fn a_pure_mlkem768_share_with_an_x25519_fallback_retries_to_x25519() {
    let ca = ca();
    let srv = server(&leaf(&ca));
    let o = run(
        raw_client(
            &ca.pem,
            vec![kx_group::MLKEM768, kx_group::X25519],
            &[b"h2"],
        ),
        &srv,
    )
    .unwrap();
    assert_eq!(o.server_group, Some(KxGroup::X25519));
}

#[test]
fn a_client_sending_no_alpn_extension_completes_without_a_protocol() {
    let ca = ca();
    let srv = server(&leaf(&ca));
    let o = run(
        raw_client(&ca.pem, vec![kx_group::X25519MLKEM768], &[]),
        &srv,
    )
    .unwrap();
    assert_eq!(o.server_alpn, None);
}

#[test]
fn a_huge_alpn_list_with_h2_last_negotiates_h2() {
    let ca = ca();
    let srv = server(&leaf(&ca));
    let names: Vec<Vec<u8>> = (0..3000)
        .map(|i| format!("x-proto-{i:05}").into_bytes())
        .collect();
    let mut list: Vec<&[u8]> = names.iter().map(Vec::as_slice).collect();
    list.push(b"http/1.1");
    list.push(b"h2");
    let o = run(
        raw_client(&ca.pem, vec![kx_group::X25519MLKEM768], &list),
        &srv,
    )
    .unwrap();
    assert_eq!(o.server_alpn.as_deref(), Some(&b"h2"[..]));
}

// ---- the pinned probe ----

#[test]
fn a_reused_probe_connector_refuses_the_server_after_it_rotated_to_another_leaf() {
    // ADR 0016 4a: "the handshake completes only if the server's end-entity certificate is byte-equal to the configured
    // leaf". A connector is a reusable, cloneable public type; after the server reloads to leaf B, a connector pinned to
    // leaf A must not report success.
    let ca = ca();
    let (a, b) = (leaf(&ca), leaf(&ca));
    let srv = server(&a);
    let connector =
        pinned_probe_connector(&ExpectedLeaf::from_pem(a.cert.as_bytes()).unwrap()).unwrap();
    probe_handshake(&connector, &srv, LOOPBACK).unwrap();
    srv.reload(&ServerIdentity::from_pem(b.cert.as_bytes(), b.key.as_bytes()).unwrap());
    // Control: a fresh connector pinned to A refuses the server now serving B.
    let fresh =
        pinned_probe_connector(&ExpectedLeaf::from_pem(a.cert.as_bytes()).unwrap()).unwrap();
    assert_eq!(
        probe_handshake(&fresh, &srv, LOOPBACK).unwrap_err().error,
        TlsHandshakeError::PinnedLeafMismatch
    );
    // The reused connector resumes its earlier session: the server presents no certificate and the pin is never checked.
    let result = probe_handshake(&connector, &srv, LOOPBACK);
    assert!(
        matches!(
            result.as_ref().map_err(|e| &e.error),
            Err(TlsHandshakeError::PinnedLeafMismatch)
        ),
        "served leaf B, pinned leaf A, probe said {result:?}"
    );
}

#[test]
fn an_impostor_signing_with_an_ed25519_key_is_bad_signature() {
    let ca = ca();
    let genuine = leaf(&ca);
    let other = KeyPair::generate_for(&rcgen::PKCS_ED25519)
        .unwrap()
        .serialize_pem();
    let impostor = impostor_server(genuine.cert.as_bytes(), other.as_bytes()).unwrap();
    let connector =
        pinned_probe_connector(&ExpectedLeaf::from_pem(genuine.cert.as_bytes()).unwrap()).unwrap();
    let err = probe_handshake(&connector, &impostor, LOOPBACK).unwrap_err();
    assert_eq!(err.error, TlsHandshakeError::BadSignature, "{err}");
}

#[test]
fn an_impostor_signing_with_a_p384_key_is_bad_signature() {
    let ca = ca();
    let genuine = leaf(&ca);
    let other = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384)
        .unwrap()
        .serialize_pem();
    let impostor = impostor_server(genuine.cert.as_bytes(), other.as_bytes()).unwrap();
    let connector =
        pinned_probe_connector(&ExpectedLeaf::from_pem(genuine.cert.as_bytes()).unwrap()).unwrap();
    let err = probe_handshake(&connector, &impostor, LOOPBACK).unwrap_err();
    assert_eq!(err.error, TlsHandshakeError::BadSignature, "{err}");
}

#[test]
fn a_not_yet_valid_leaf_passes_the_probe() {
    let ca = ca();
    let l = leaf_with(&ca, &rcgen::PKCS_ECDSA_P256_SHA256, |p| {
        p.not_before = rcgen::date_time_ymd(2999, 1, 1);
        p.not_after = rcgen::date_time_ymd(3000, 1, 1);
    });
    let connector =
        pinned_probe_connector(&ExpectedLeaf::from_pem(l.cert.as_bytes()).unwrap()).unwrap();
    probe_handshake(&connector, &server(&l), LOOPBACK).unwrap();
}

#[test]
fn the_probe_accepts_the_pinned_leaf_served_with_an_extra_chain_certificate() {
    let ca = ca();
    let l = leaf(&ca);
    let chain = format!("{}{}", l.cert, ca.pem);
    let srv = ServerTlsConfig::new(
        &ServerIdentity::from_pem(chain.as_bytes(), l.key.as_bytes()).unwrap(),
    )
    .unwrap();
    // Pinned from the bare leaf and from the full chain file: the same leaf.
    let from_leaf = ExpectedLeaf::from_pem(l.cert.as_bytes()).unwrap();
    let from_chain = ExpectedLeaf::from_pem(chain.as_bytes()).unwrap();
    assert_eq!(from_leaf, from_chain);
    let r = probe_handshake(
        &pinned_probe_connector(&from_chain).unwrap(),
        &srv,
        LOOPBACK,
    )
    .unwrap();
    assert_eq!(r.server_leaf_der, Some(der(&l.cert)));
}

#[test]
fn the_probe_refuses_the_ca_certificate_pinned_by_a_misordered_file() {
    let ca = ca();
    let l = leaf(&ca);
    let misordered = format!("{}{}", ca.pem, l.cert);
    let connector =
        pinned_probe_connector(&ExpectedLeaf::from_pem(misordered.as_bytes()).unwrap()).unwrap();
    let err = probe_handshake(&connector, &server(&l), LOOPBACK).unwrap_err();
    assert_eq!(err.error, TlsHandshakeError::PinnedLeafMismatch);
}

#[test]
fn a_p521_leaf_serves_and_passes_the_probe() {
    let ca = ca();
    let l = leaf_with(&ca, &rcgen::PKCS_ECDSA_P521_SHA512, |_| {});
    let connector =
        pinned_probe_connector(&ExpectedLeaf::from_pem(l.cert.as_bytes()).unwrap()).unwrap();
    probe_handshake(&connector, &server(&l), LOOPBACK).unwrap();
}

#[test]
fn an_ed25519_leaf_serves_and_passes_the_probe() {
    let ca = ca();
    let l = leaf_with(&ca, &rcgen::PKCS_ED25519, |_| {});
    let connector =
        pinned_probe_connector(&ExpectedLeaf::from_pem(l.cert.as_bytes()).unwrap()).unwrap();
    probe_handshake(&connector, &server(&l), LOOPBACK).unwrap();
}

#[test]
fn expected_leaf_and_server_identity_agree_on_a_block_that_is_not_x509() {
    // SEC-10: the server refuses this certificate with BadCertificate; the probe's parser must not accept what the
    // server can never serve (it would then report "pinned leaf mismatch" for a corrupt file).
    let pem = b"-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";
    let result = ExpectedLeaf::from_pem(pem);
    assert!(
        matches!(result, Err(TlsPolicyError::BadCertificate { .. })),
        "{result:?}"
    );
}

// ---- identity parsing ----

fn crlf(s: &str) -> String {
    s.replace('\n', "\r\n")
}

#[test]
fn crlf_line_endings_are_accepted_and_pin_the_same_leaf() {
    let ca = ca();
    let l = leaf(&ca);
    ServerIdentity::from_pem(crlf(&l.cert).as_bytes(), crlf(&l.key).as_bytes()).unwrap();
    assert_eq!(
        ExpectedLeaf::from_pem(crlf(&l.cert).as_bytes()).unwrap(),
        ExpectedLeaf::from_pem(l.cert.as_bytes()).unwrap()
    );
}

#[test]
fn text_around_the_blocks_is_ignored() {
    let ca = ca();
    let l = leaf(&ca);
    let cert = format!(
        "subject=whatever\n{}trailing garbage \u{0}\u{7f} é\n",
        l.cert
    );
    let key = format!("Bag Attributes\n{}garbage after END\n", l.key);
    ServerIdentity::from_pem(cert.as_bytes(), key.as_bytes()).unwrap();
    assert_eq!(
        ExpectedLeaf::from_pem(cert.as_bytes()).unwrap(),
        ExpectedLeaf::from_pem(l.cert.as_bytes()).unwrap()
    );
}

#[test]
fn of_two_keys_the_first_is_used() {
    let ca = ca();
    let l = leaf(&ca);
    let other = leaf(&ca);
    ServerIdentity::from_pem(
        l.cert.as_bytes(),
        format!("{}{}", l.key, other.key).as_bytes(),
    )
    .unwrap();
    assert_eq!(
        ServerIdentity::from_pem(
            l.cert.as_bytes(),
            format!("{}{}", other.key, l.key).as_bytes()
        )
        .unwrap_err(),
        TlsPolicyError::KeyMismatch
    );
}

#[test]
fn a_key_on_another_curve_is_a_key_mismatch() {
    let ca = ca();
    let l = leaf(&ca);
    for alg in [
        &rcgen::PKCS_ECDSA_P384_SHA384,
        &rcgen::PKCS_ECDSA_P521_SHA512,
        &rcgen::PKCS_ED25519,
    ] {
        let key = KeyPair::generate_for(alg).unwrap().serialize_pem();
        assert_eq!(
            ServerIdentity::from_pem(l.cert.as_bytes(), key.as_bytes()).unwrap_err(),
            TlsPolicyError::KeyMismatch,
            "{alg:?}"
        );
    }
}

#[test]
fn an_encrypted_key_is_not_reported_as_no_private_key() {
    // ERR-6: the file holds a private key, only an encrypted one; "the key pem holds no private key" points the
    // operator at the wrong cause.
    let ca = ca();
    let l = leaf(&ca);
    let key = b"-----BEGIN ENCRYPTED PRIVATE KEY-----\nAAAA\n-----END ENCRYPTED PRIVATE KEY-----\n";
    let err = ServerIdentity::from_pem(l.cert.as_bytes(), key).unwrap_err();
    assert_ne!(err, TlsPolicyError::NoPrivateKey, "{err}");
}

// ---- reload atomicity ----

/// Drive a rustls client over `io`: send what it wants to send, feed what arrives. With `until_wants_write` stop as
/// soon as a server flight leaves the client with something to send (before sending it); otherwise stop once the
/// client's handshake is done and its last flight is sent.
async fn drive(
    client: &mut ClientConnection,
    io: &mut tokio::io::DuplexStream,
    until_wants_write: bool,
) {
    let mut buf = vec![0_u8; 1 << 16];
    for _ in 0..50 {
        let mut out = Vec::new();
        while client.wants_write() {
            client.write_tls(&mut out).unwrap();
        }
        if !out.is_empty() {
            io.write_all(&out).await.unwrap();
        }
        if !until_wants_write && !client.is_handshaking() {
            return;
        }
        let n = io.read(&mut buf).await.unwrap();
        assert_ne!(n, 0, "the server closed the stream");
        client.read_tls(&mut buf.get(..n).unwrap()).unwrap();
        client.process_new_packets().unwrap();
        if until_wants_write && client.wants_write() {
            return;
        }
    }
    unreachable!("no progress");
}

#[test]
fn a_reload_during_a_hello_retry_exchange_uses_the_new_identity_after_a_hello_retry() {
    // Ruling R2 (documentation of accepted behaviour): rustls resolves the identity again on the second ClientHello,
    // so a reload during a HelloRetryRequest exchange applies to that connection, and the handshake stays consistent
    // (the signature is made with the key of the certificate sent). The client's first
    // hello carries only an MLKEM768 share, so the server sends a HelloRetryRequest; the reload lands between the
    // retry and the second hello. No timing: the server task can only progress when the client writes.
    let ca = ca();
    let (a, b) = (leaf(&ca), leaf(&ca));
    let srv = server(&a);
    let acceptor = srv.acceptor();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let seen = rt.block_on(guard(async {
        let (mut client_io, server_io) = duplex(1 << 20);
        let task = tokio::spawn(async move {
            acceptor
                .accept(server_io)
                .await
                .map(|s| s.negotiated_group())
        });
        let mut client = ClientConnection::new(
            raw_client(
                &ca.pem,
                vec![kx_group::MLKEM768, kx_group::X25519],
                &[b"h2"],
            ),
            ServerName::try_from(NAME.to_owned()).unwrap(),
        )
        .unwrap();
        // Up to the retry: the client wants to send its second hello.
        drive(&mut client, &mut client_io, true).await;
        assert!(client.is_handshaking());
        srv.reload(&ServerIdentity::from_pem(b.cert.as_bytes(), b.key.as_bytes()).unwrap());
        drive(&mut client, &mut client_io, false).await;
        let group = task.await.unwrap().unwrap();
        assert_eq!(group, Some(KxGroup::X25519), "the retry path was not taken");
        client
            .peer_certificates()
            .and_then(<[_]>::first)
            .map(|c| c.as_ref().to_vec())
    }));
    assert_eq!(
        seen,
        Some(der(&b.cert)),
        "R2: the second ClientHello resolves the reloaded identity"
    );
}

#[test]
fn a_handshake_past_the_server_flight_completes_on_the_old_identity_after_a_reload() {
    let ca = ca();
    let (a, b) = (leaf(&ca), leaf(&ca));
    let srv = server(&a);
    let acceptor = srv.acceptor();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let seen = rt.block_on(guard(async {
        let (mut client_io, server_io) = duplex(1 << 20);
        let task = tokio::spawn(async move {
            acceptor
                .accept(server_io)
                .await
                .map(|s| s.negotiated_group())
        });
        let mut client = ClientConnection::new(
            raw_client(&ca.pem, vec![kx_group::X25519MLKEM768], &[b"h2"]),
            ServerName::try_from(NAME.to_owned()).unwrap(),
        )
        .unwrap();
        // The server's whole first flight is in: the client wants to send its Finished.
        drive(&mut client, &mut client_io, true).await;
        srv.reload(&ServerIdentity::from_pem(b.cert.as_bytes(), b.key.as_bytes()).unwrap());
        drive(&mut client, &mut client_io, false).await;
        task.await.unwrap().unwrap();
        client
            .peer_certificates()
            .and_then(<[_]>::first)
            .map(|c| c.as_ref().to_vec())
    }));
    assert_eq!(seen, Some(der(&a.cert)));
    // A new connection after the reload sees B.
    let o = probe_handshake(
        &pinned_probe_connector(&ExpectedLeaf::from_pem(b.cert.as_bytes()).unwrap()).unwrap(),
        &srv,
        LOOPBACK,
    )
    .unwrap();
    assert_eq!(o.server_leaf_der, Some(der(&b.cert)));
}
