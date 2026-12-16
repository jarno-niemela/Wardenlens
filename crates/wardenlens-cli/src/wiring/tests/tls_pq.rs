//! The post-quantum key exchange through the real `serve` TLS listener (#499, ADR 0016 Decisions 2 and 8): the
//! listener is built from `wardenlens_tls` (the shared hybrid-first provider) and clients with a limited group
//! list connect over a 127.0.0.1 socket. Synthetic certificates only; no external network, no sleeps.

use axum::Router;
use axum::routing::get;
use wardenlens_tls::testing::TestClient;
use wardenlens_tls::{KxGroup, TlsHandshakeError};

use super::super::tls::tests::{NAME, Pki, write_pair};
use super::super::tls::{Hangup, TlsListener, load};
use super::*;

/// Longer than any test runs.
/// Only HTTP/1.1 is offered: these tests write a raw HTTP/1 request, and an `h2` ALPN would be served as HTTP/2 only (#702).
const H1: &[&[u8]] = &[b"http/1.1"];
const HOUR: Duration = Duration::from_secs(3600);
/// A hang guard on the real clock (TEST-5 (a)): only a hang reaches it.
const GUARD: Duration = Duration::from_secs(60);

/// A hangup source that never fires.
struct NeverHup;

impl Hangup for NeverHup {
    async fn hangup(&mut self) {
        std::future::pending::<()>().await;
    }
}

/// The running `serve` accept loop over a TLS listener, and the PKI its clients trust.
struct Server {
    pki: Pki,
    addr: SocketAddr,
    stats: ConnectionStats,
    stop: CancelToken,
    task: JoinHandle<()>,
    _dir: TempDir,
}

impl Server {
    async fn start() -> Self {
        Self::start_with(HttpLimits::default()).await
    }

    async fn start_with(limits: HttpLimits) -> Self {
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

    /// `GET /api/v1/health` over TLS with `client`: the status line and the group it reports.
    async fn health(&self, client: &TestClient) -> (String, Option<KxGroup>) {
        let tcp = TcpStream::connect(self.addr).await.unwrap();
        let mut tls = tokio::time::timeout(GUARD, client.connect(tcp))
            .await
            .expect("the handshake hung")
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

    async fn stop(self) {
        self.stop.cancel();
        tokio::time::timeout(GUARD, self.task)
            .await
            .expect("serve never returned")
            .unwrap();
    }
}

/// Hybrid first: a client offering X25519MLKEM768 first is served and the hybrid is what was negotiated.
#[tokio::test(flavor = "multi_thread")]
async fn hybrid_first_client_gets_200_and_x25519mlkem768() {
    let srv = Server::start().await;
    let client = TestClient::hybrid_first(srv.trust(), NAME)
        .unwrap()
        .with_alpn(H1);
    let (status, group) = srv.health(&client).await;
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    assert_eq!(group, Some(KxGroup::X25519Mlkem768));
    srv.stop().await;
}

/// Classical fallback: a client that offers only X25519 is served with X25519.
#[tokio::test(flavor = "multi_thread")]
async fn x25519_only_client_gets_200_and_x25519() {
    let srv = Server::start().await;
    let client = TestClient::x25519_only(srv.trust(), NAME)
        .unwrap()
        .with_alpn(H1);
    let (status, group) = srv.health(&client).await;
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    assert_eq!(group, Some(KxGroup::X25519));
    srv.stop().await;
}

/// Classical fallback: a client that offers only secp256r1 is served with secp256r1.
#[tokio::test(flavor = "multi_thread")]
async fn secp256r1_only_client_gets_200_and_secp256r1() {
    let srv = Server::start().await;
    let client = TestClient::secp256r1_only(srv.trust(), NAME)
        .unwrap()
        .with_alpn(H1);
    let (status, group) = srv.health(&client).await;
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    assert_eq!(group, Some(KxGroup::Secp256r1));
    srv.stop().await;
}

/// A client offering only a group the server does not support (the pure ML-KEM-768) fails the handshake with the
/// handshake-failure alert, and the connection permit comes back. The server has ONE permit, so the good client
/// that follows can only be served if the failed handshake gave it back (a leaked permit would hang it, and the
/// hang guard would fire). The open count is also back to 0 once `serve` has joined (no polling).
#[tokio::test(flavor = "multi_thread")]
async fn unsupported_group_fails_the_handshake_and_releases_the_permit() {
    let srv = Server::start_with(HttpLimits {
        max_connections: 1,
        ..HttpLimits::default()
    })
    .await;
    assert_eq!(srv.stats.open(), 0);
    let client = TestClient::pure_mlkem768(srv.trust(), NAME)
        .unwrap()
        .with_alpn(H1);
    let tcp = TcpStream::connect(srv.addr).await.unwrap();
    let failed = tokio::time::timeout(GUARD, client.connect(tcp))
        .await
        .expect("the handshake hung");
    match failed {
        Err(TlsHandshakeError::Refused { cause }) if cause.contains("HandshakeFailure") => {}
        other => panic!(
            "an unsupported group was not refused with the handshake-failure alert: {:?}",
            other.map(|_| ())
        ),
    }
    // The listener serves a good client afterwards: only possible if the single permit came back.
    let good = TestClient::hybrid_first(srv.trust(), NAME)
        .unwrap()
        .with_alpn(H1);
    let (line, _) = srv.health(&good).await;
    assert!(line.starts_with("HTTP/1.1 200"), "{line}");
    let stats = srv.stats.clone();
    srv.stop().await;
    assert_eq!(stats.open(), 0, "a connection is still counted");
    assert!(stats.peak() >= 1, "the connection was never counted");
}
