//! Adversarial tests for #499 round 2 (PR #714 at 3721732): every handshake-failure cause, not only the unsupported
//! group, gives back the only permit of the real TLS listener; a concurrent mix of group-limited clients each gets
//! its own group; a hello-retry fits in a single permit. Real TLS over 127.0.0.1, synthetic certificates, no sleeps:
//! the order is forced by the single permit or by joining every client.

use axum::Router;
use axum::routing::get;
use tokio::task::JoinSet;
use wardenlens_tls::testing::TestClient;
use wardenlens_tls::{KxGroup, TlsHandshakeError};

use super::super::tls::tests::{NAME, Pki, write_pair};
use super::super::tls::{Hangup, TlsListener, load};
use super::*;

/// Only HTTP/1.1 is offered: these tests write a raw HTTP/1 request, and an `h2` ALPN would be served as HTTP/2 only (#702).
const H1: &[&[u8]] = &[b"http/1.1"];
const HOUR: Duration = Duration::from_secs(3600);
/// A hang guard on the real clock (TEST-5 (a)). The slowest whole run measured under 16 busy loops on 4 cores
/// (4x nproc) was 0.25 s, so 60 s is far beyond 10x.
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

    fn one_permit() -> HttpLimits {
        HttpLimits {
            max_connections: 1,
            ..HttpLimits::default()
        }
    }

    fn trust(&self) -> &[u8] {
        self.pki.ca_pem.as_bytes()
    }

    async fn refused(&self, client: &TestClient) -> TlsHandshakeError {
        refused_at(self.addr, client).await
    }

    /// A raw TCP client that writes `bytes` (maybe none), half-closes, then reads until the server closes. Returns
    /// only once the server has given up on the socket, so the next connection needs the permit back.
    async fn raw(&self, bytes: &[u8]) {
        let mut tcp = TcpStream::connect(self.addr).await.unwrap();
        tokio::time::timeout(GUARD, async {
            let _ = tcp.write_all(bytes).await;
            let _ = tcp.shutdown().await;
            let mut b = [0u8; 256];
            loop {
                match tcp.read(&mut b).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        })
        .await
        .expect("the server never closed a raw socket (a leaked permit?)");
    }

    async fn health(&self, client: &TestClient) -> (String, Option<KxGroup>) {
        health_at(self.addr, client).await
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

async fn refused_at(addr: SocketAddr, client: &TestClient) -> TlsHandshakeError {
    let tcp = TcpStream::connect(addr).await.unwrap();
    match tokio::time::timeout(GUARD, client.connect(tcp))
        .await
        .expect("the handshake hung: the server never answered (a leaked permit?)")
    {
        Ok(_) => panic!("the handshake succeeded"),
        Err(e) => e,
    }
}

async fn health_at(addr: SocketAddr, client: &TestClient) -> (String, Option<KxGroup>) {
    let tcp = TcpStream::connect(addr).await.unwrap();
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

/// With one permit, each way a TLS handshake can fail gives the permit back: a TLS 1.2-only client, a client that
/// does not trust the server, a client expecting another name, a pure ML-KEM-768 client, a socket closed before any
/// `ClientHello`, and a socket that sends non-TLS bytes. Each later connection needs the permit the earlier one held,
/// and the hybrid client at the end is served with the hybrid.
#[tokio::test(flavor = "multi_thread")]
async fn every_handshake_failure_cause_gives_back_the_only_permit() {
    let srv = Server::start(Server::one_permit()).await;
    let stranger = Pki::new();
    let causes = [
        TestClient::tls12_only(srv.trust(), NAME)
            .unwrap()
            .with_alpn(H1),
        TestClient::hybrid_first(stranger.ca_pem.as_bytes(), NAME)
            .unwrap()
            .with_alpn(H1),
        TestClient::hybrid_first(srv.trust(), NAME)
            .unwrap()
            .with_server_name("other.invalid")
            .unwrap()
            .with_alpn(H1),
        TestClient::pure_mlkem768(srv.trust(), NAME)
            .unwrap()
            .with_alpn(H1),
    ];
    for client in &causes {
        let _ = srv.refused(client).await;
    }
    srv.raw(b"").await;
    srv.raw(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n").await;
    srv.raw(&[0x16, 0x03, 0x01, 0xff, 0xff, 0x01]).await;
    // Repeat the whole list once more: a leak that only shows on the second use of a slot is caught too.
    for client in &causes {
        let _ = srv.refused(client).await;
    }
    let good = TestClient::hybrid_first(srv.trust(), NAME)
        .unwrap()
        .with_alpn(H1);
    let (line, group) = srv.health(&good).await;
    assert!(line.starts_with("HTTP/1.1 200"), "{line}");
    assert_eq!(group, Some(KxGroup::X25519Mlkem768));
    let stats = srv.stop().await;
    assert_eq!(stats.open(), 0, "a connection is still counted");
    assert_eq!(stats.peak(), 1, "more than one connection with one permit");
}

/// A hello-retry is two client flights on one connection: it still needs only the one permit, and it lands on
/// the hybrid. A refused pure ML-KEM-768 client between two retries does not disturb the next one.
#[tokio::test(flavor = "multi_thread")]
async fn a_hello_retry_fits_in_one_permit_and_survives_a_refusal_in_between() {
    let srv = Server::start(Server::one_permit()).await;
    let retry = TestClient::hybrid_first_x25519_share(srv.trust(), NAME)
        .unwrap()
        .with_alpn(H1);
    let bad = TestClient::pure_mlkem768(srv.trust(), NAME)
        .unwrap()
        .with_alpn(H1);
    for _ in 0..2 {
        let (line, group) = srv.health(&retry).await;
        assert!(line.starts_with("HTTP/1.1 200"), "{line}");
        assert_eq!(group, Some(KxGroup::X25519Mlkem768));
        match srv.refused(&bad).await {
            TlsHandshakeError::Refused { cause } if cause.contains("HandshakeFailure") => {}
            other => panic!("not the handshake-failure alert: {other:?}"),
        }
    }
    let stats = srv.stop().await;
    assert_eq!(stats.open(), 0);
}

/// Many group-limited clients at once, interleaved, each get their own group (or the refusal): no handshake state
/// leaks from one connection into another. Every client is joined; no ordering is assumed.
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_mixed_clients_each_get_their_own_group() {
    let srv = Server::start(HttpLimits::default()).await;
    let trust = srv.trust().to_vec();
    let mut set = JoinSet::new();
    for i in 0..40usize {
        let addr = srv.addr;
        let kind = i % 5;
        let client = match kind {
            0 => TestClient::hybrid_first(&trust, NAME),
            1 => TestClient::x25519_only(&trust, NAME),
            2 => TestClient::secp256r1_only(&trust, NAME),
            3 => TestClient::hybrid_first_x25519_share(&trust, NAME),
            _ => TestClient::pure_mlkem768(&trust, NAME),
        }
        .unwrap()
        .with_alpn(H1);
        set.spawn(async move {
            let got = if kind == 4 {
                match refused_at(addr, &client).await {
                    TlsHandshakeError::Refused { cause } if cause.contains("HandshakeFailure") => {
                        None
                    }
                    other => panic!("client {i}: not the handshake-failure alert: {other:?}"),
                }
            } else {
                let (line, group) = health_at(addr, &client).await;
                assert!(line.starts_with("HTTP/1.1 200"), "client {i}: {line}");
                group
            };
            (kind, got)
        });
    }
    let all = tokio::time::timeout(GUARD, set.join_all())
        .await
        .expect("a client hung");
    for (kind, got) in all {
        let want = match kind {
            0 | 3 => Some(KxGroup::X25519Mlkem768),
            1 => Some(KxGroup::X25519),
            2 => Some(KxGroup::Secp256r1),
            _ => None,
        };
        assert_eq!(got, want, "client kind {kind}");
    }
    let stats = srv.stop().await;
    assert_eq!(stats.open(), 0);
}
