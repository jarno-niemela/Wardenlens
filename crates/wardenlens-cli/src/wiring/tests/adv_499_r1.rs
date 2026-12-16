//! Adversarial tests for #499 round 1 (PR #714 at f50af3d): the permit of a failed TLS handshake, observed through
//! the semaphore itself (one slot) rather than through the open count, and the exact refusal an unsupported group
//! gets. Real TLS over 127.0.0.1, synthetic certificates, no sleeps: the order is forced by the single permit.

use axum::Router;
use axum::routing::get;
use wardenlens_tls::testing::TestClient;
use wardenlens_tls::{KxGroup, TlsHandshakeError};

use super::super::tls::tests::{NAME, Pki, write_pair};
use super::super::tls::{Hangup, TlsListener, load};
use super::*;

/// Only HTTP/1.1 is offered: these tests write a raw HTTP/1 request, and an `h2` ALPN would be served as HTTP/2 only (#702).
const H1: &[&[u8]] = &[b"http/1.1"];
const HOUR: Duration = Duration::from_secs(3600);
/// A hang guard on the real clock (TEST-5 (a)); a passing run takes well under 1 s.
const GUARD: Duration = Duration::from_secs(60);

struct NeverHup;

impl Hangup for NeverHup {
    async fn hangup(&mut self) {
        std::future::pending::<()>().await;
    }
}

struct Server {
    pki: Pki,
    addr: SocketAddr,
    stats: ConnectionStats,
    stop: CancelToken,
    task: JoinHandle<()>,
    _dir: TempDir,
}

impl Server {
    async fn start(limits: HttpLimits) -> Self {
        let (pki, dir) = (Pki::new(), tempfile::tempdir().unwrap());
        let files = write_pair(dir.path(), &pki.leaf());
        let loaded = load(&files).unwrap();
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        let listener = TlsListener::start(tcp, loaded, files, (HOUR, NeverHup)).unwrap();
        let stats = ConnectionStats::default();
        let stop = CancelToken::new();
        let router = Router::new().route("/api/v1/health", get(|| async { "ok" }));
        let task = tokio::spawn(http::serve(
            listener,
            router,
            limits,
            stats.clone(),
            stop.clone(),
        ));
        Self {
            pki,
            addr,
            stats,
            stop,
            task,
            _dir: dir,
        }
    }

    fn trust(&self) -> &[u8] {
        self.pki.ca_pem.as_bytes()
    }

    async fn refused(&self, client: &TestClient) -> TlsHandshakeError {
        let tcp = TcpStream::connect(self.addr).await.unwrap();
        match tokio::time::timeout(GUARD, client.connect(tcp))
            .await
            .expect("the handshake hung: the server never answered (a leaked permit?)")
        {
            Ok(_) => panic!("the handshake succeeded"),
            Err(e) => e,
        }
    }

    async fn health(&self, client: &TestClient) -> (String, Option<KxGroup>) {
        let tcp = TcpStream::connect(self.addr).await.unwrap();
        let mut tls = tokio::time::timeout(GUARD, client.connect(tcp))
            .await
            .expect("the handshake hung: the server never accepted (a leaked permit?)")
            .unwrap();
        let group = tls.negotiated_group();
        tls.write_all(b"GET /api/v1/health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut out = Vec::new();
        tokio::time::timeout(GUARD, async {
            let mut b = [0u8; 1024];
            loop {
                match tls.read(&mut b).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => out.extend_from_slice(&b[..n]),
                }
            }
        })
        .await
        .expect("the connection was never closed");
        let text = String::from_utf8_lossy(&out).into_owned();
        (text.lines().next().unwrap_or_default().to_owned(), group)
    }

    async fn stop(self) -> ConnectionStats {
        self.stop.cancel();
        tokio::time::timeout(GUARD, self.task)
            .await
            .expect("serve never returned")
            .unwrap();
        self.stats
    }
}

/// With one connection slot, a failed handshake must give the slot back: otherwise the next client is never
/// accepted. Three failures in a row then a good client; each later connection needs the permit the earlier one
/// held, so a permit leaked on the handshake-failure path hangs the next handshake. The open count, read only after
/// `serve` has joined every task, is 0 without polling.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_handshake_gives_back_the_only_permit() {
    let srv = Server::start(HttpLimits {
        max_connections: 1,
        ..HttpLimits::default()
    })
    .await;
    let bad = TestClient::pure_mlkem768(srv.trust(), NAME)
        .unwrap()
        .with_alpn(H1);
    for _ in 0..3 {
        let _ = srv.refused(&bad).await;
    }
    let good = TestClient::hybrid_first(srv.trust(), NAME)
        .unwrap()
        .with_alpn(H1);
    let (line, group) = srv.health(&good).await;
    assert!(line.starts_with("HTTP/1.1 200"), "{line}");
    assert_eq!(group, Some(KxGroup::X25519Mlkem768));
    let stats = srv.stop().await;
    assert_eq!(
        stats.open(),
        0,
        "a connection is still counted after serve returned"
    );
    assert_eq!(
        stats.peak(),
        1,
        "more than one connection at once with one permit"
    );
}

/// The refusal of a client offering only the pure ML-KEM-768 is the server's handshake-failure alert (the TLS
/// library's answer to "no group in common"), not any other refusal: a wrong issuer, a wrong name or a protocol version
/// refusal also arrive as `Refused`, so `Refused { .. }` alone does not show that the group was the cause.
#[tokio::test(flavor = "multi_thread")]
async fn the_unsupported_group_refusal_is_the_handshake_failure_alert() {
    let srv = Server::start(HttpLimits::default()).await;
    let bad = TestClient::pure_mlkem768(srv.trust(), NAME)
        .unwrap()
        .with_alpn(H1);
    let err = srv.refused(&bad).await;
    match &err {
        TlsHandshakeError::NoKxGroupsInCommon => {}
        TlsHandshakeError::Refused { cause } => assert!(
            cause.contains("HandshakeFailure"),
            "refused for another reason: {cause}"
        ),
        other => panic!("not a group refusal: {other:?}"),
    }
    // A control: an unrelated refusal (a client that does not trust the server) is not taken for a group refusal.
    let other = Pki::new();
    let stranger = TestClient::hybrid_first(other.ca_pem.as_bytes(), NAME)
        .unwrap()
        .with_alpn(H1);
    let unrelated = srv.refused(&stranger).await;
    assert!(
        !matches!(&unrelated, TlsHandshakeError::NoKxGroupsInCommon)
            && !matches!(&unrelated, TlsHandshakeError::Refused { cause } if cause.contains("HandshakeFailure")),
        "an untrusted server was classified as a group refusal: {unrelated:?}"
    );
    srv.stop().await;
}

/// Over the real listener, the hybrid wins on the client's order even when the client's first key share is
/// classical (a `HelloRetryRequest`, ADR 0016 Decision 8.5); a client listing X25519 first stays classical.
#[tokio::test(flavor = "multi_thread")]
async fn hybrid_first_client_with_a_classical_share_is_retried_into_the_hybrid() {
    let srv = Server::start(HttpLimits::default()).await;
    // A client that lists the hybrid first but predicts X25519: the server must ask for the hybrid (ADR 0016 8.5).
    let c = TestClient::hybrid_first_x25519_share(srv.trust(), NAME)
        .unwrap()
        .with_alpn(H1);
    let (line, group) = srv.health(&c).await;
    assert!(line.starts_with("HTTP/1.1 200"), "{line}");
    assert_eq!(group, Some(KxGroup::X25519Mlkem768));
    // The control: a client listing X25519 first stays classical.
    let c = TestClient::x25519_first(srv.trust(), NAME)
        .unwrap()
        .with_alpn(H1);
    let (line, group) = srv.health(&c).await;
    assert!(line.starts_with("HTTP/1.1 200"), "{line}");
    assert_eq!(group, Some(KxGroup::X25519));
    srv.stop().await;
}
