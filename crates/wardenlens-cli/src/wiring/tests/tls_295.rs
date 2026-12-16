//! The TLS listener through the real accept loop (#295, ADR 0009 section 8.5): HTTPS on a real
//! socket, a plain-HTTP request on the TLS port, ALPN, and the handshake under the accept loop's
//! bounds (header timeout, the 256-connection cap, the drain) on a paused clock over in-memory
//! pipes. Synthetic certificates only; everything is on loopback.

use std::io;

use axum::Router;
use axum::body::Body;
use axum::routing::get;
use hyper::{Request, StatusCode, Version};
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::io::DuplexStream;
use tokio::time::Instant;
use wardenlens_tls::{ServerIdentity, ServerTlsConfig, TlsAcceptor};

use super::super::tls::tests::{Pki, write_pair};
use super::super::tls::{Hangup, TlsListener, load};
use super::*;
use http::{HEADER_READ_TIMEOUT, MAX_CONNECTIONS};

/// Longer than any test runs on the virtual clock.
const HOUR: Duration = Duration::from_secs(3600);
/// A hang guard on the real clock (TEST-5 (a)): only a hang reaches it.
const GUARD: Duration = Duration::from_secs(60);
const PIPE: usize = 16 * 1024;

fn router() -> Router {
    Router::new().route("/api/v1/health", get(|| async { "ok" }))
}

/// A hangup source that never fires.
struct NeverHup;

impl Hangup for NeverHup {
    async fn hangup(&mut self) {
        std::future::pending::<()>().await;
    }
}

/// A real TLS listener on a loopback socket, with the certificate files of a fresh PKI.
async fn tls_listener(pki: &Pki, dir: &Path) -> (TlsListener, SocketAddr) {
    let files = write_pair(dir, &pki.leaf());
    let loaded = load(&files).unwrap();
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = tcp.local_addr().unwrap();
    let listener = TlsListener::start(tcp, loaded, files, (HOUR, NeverHup)).unwrap();
    (listener, addr)
}

struct Served {
    stats: ConnectionStats,
    stop: CancelToken,
    task: JoinHandle<()>,
}

impl Served {
    fn start<L: Accept>(listener: L, limits: HttpLimits) -> Self {
        let stats = ConnectionStats::default();
        let stop = CancelToken::new();
        let task = tokio::spawn(http::serve(
            listener,
            router(),
            limits,
            stats.clone(),
            stop.clone(),
        ));
        Self { stats, stop, task }
    }

    async fn stop(self) -> Duration {
        let from = Instant::now();
        self.stop.cancel();
        tokio::time::timeout(HOUR, self.task)
            .await
            .expect("serve never returned")
            .unwrap();
        from.elapsed()
    }
}

/// Reads to EOF within the real-clock hang guard; what was read (a reset counts as EOF).
async fn read_all<R: AsyncReadExt + Unpin>(r: &mut R) -> Vec<u8> {
    let mut out = Vec::new();
    tokio::time::timeout(GUARD, async {
        let mut b = [0u8; 1024];
        loop {
            match r.read(&mut b).await {
                Ok(0) | Err(_) => break,
                Ok(n) => out.extend_from_slice(&b[..n]),
            }
        }
    })
    .await
    .expect("the connection was never closed");
    out
}

/// One HTTP/1.1 `GET /api/v1/health` over `stream`, `Connection: close`.
async fn health_h1<S: AsyncReadExt + AsyncWriteExt + Unpin>(stream: &mut S) -> String {
    stream
        .write_all(b"GET /api/v1/health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    String::from_utf8_lossy(&read_all(stream).await).into_owned()
}

/// Criterion 1: HTTPS to `/api/v1/health` is `200`, and plain HTTP on the TLS port is closed
/// without a byte of plain-text HTTP.
#[tokio::test(flavor = "multi_thread")]
async fn https_health_is_200_and_plain_http_on_the_tls_port_is_closed() {
    let (pki, dir) = (Pki::new(), tempfile::tempdir().unwrap());
    let (listener, addr) = tls_listener(&pki, dir.path()).await;
    let svc = Served::start(listener, HttpLimits::default());

    let tcp = TcpStream::connect(addr).await.unwrap();
    let mut tls = pki.client(&[b"http/1.1"]).connect(tcp).await.unwrap();
    assert_eq!(tls.alpn_protocol(), Some(&b"http/1.1"[..]));
    let text = health_h1(&mut tls).await;
    assert!(text.starts_with("HTTP/1.1 200"), "{text}");
    assert!(text.ends_with("ok"), "{text}");

    // Plain HTTP, the request line of a browser that forgot the `s`.
    let mut plain = TcpStream::connect(addr).await.unwrap();
    let said = health_h1(&mut plain).await;
    assert!(
        !said.contains("HTTP/"),
        "a plain-text answer on the TLS port: {said:?}"
    );
    assert!(!said.contains("ok"), "{said:?}");

    let stats = svc.stats.clone();
    eventually("every connection is released", || async {
        stats.open() == 0
    })
    .await;
    svc.stop().await;
}

/// Criterion 4: ALPN `h2` and `http/1.1` (ADR 0009 section 8.5), each connection served with the
/// protocol ALPN chose.
#[tokio::test(flavor = "multi_thread")]
async fn alpn_negotiates_h2_and_http11_and_each_is_served_as_chosen() {
    let (pki, dir) = (Pki::new(), tempfile::tempdir().unwrap());
    let (listener, addr) = tls_listener(&pki, dir.path()).await;
    let svc = Served::start(listener, HttpLimits::default());

    // h2 (the default offer is `h2` then `http/1.1`).
    let tcp = TcpStream::connect(addr).await.unwrap();
    let tls = pki
        .client(&[b"h2", b"http/1.1"])
        .connect(tcp)
        .await
        .unwrap();
    assert_eq!(tls.alpn_protocol(), Some(&b"h2"[..]));
    let (mut send, conn) =
        hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(tls))
            .await
            .unwrap();
    let driver = tokio::spawn(conn);
    let request = Request::get("/api/v1/health").body(Body::empty()).unwrap();
    let response = tokio::time::timeout(GUARD, send.send_request(request))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.version(), Version::HTTP_2);
    // The client's h2 state keeps the socket open until both handles are gone.
    drop((response, send));
    driver.abort();

    // http/1.1 only.
    let tcp = TcpStream::connect(addr).await.unwrap();
    let mut tls = pki.client(&[b"http/1.1"]).connect(tcp).await.unwrap();
    assert_eq!(tls.alpn_protocol(), Some(&b"http/1.1"[..]));
    assert!(health_h1(&mut tls).await.starts_with("HTTP/1.1 200"));

    // No ALPN at all: a client that offered none speaks HTTP/1.1.
    let tcp = TcpStream::connect(addr).await.unwrap();
    let mut tls = pki.client(&[]).connect(tcp).await.unwrap();
    assert_eq!(tls.alpn_protocol(), None);
    assert!(health_h1(&mut tls).await.starts_with("HTTP/1.1 200"));

    // A connection that negotiated `http/1.1` is not an h2 connection, whatever it sends next.
    let tcp = TcpStream::connect(addr).await.unwrap();
    let mut tls = pki.client(&[b"http/1.1"]).connect(tcp).await.unwrap();
    tls.write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n")
        .await
        .unwrap();
    let said = read_all(&mut tls).await;
    assert!(
        said.is_empty() || said.starts_with(b"HTTP/1.1 4"),
        "an h2 answer on an http/1.1 connection: {said:?}"
    );

    let stats = svc.stats.clone();
    eventually("every connection is released", || async {
        stats.open() == 0
    })
    .await;
    svc.stop().await;
}

/// A connection that negotiated `h2` is served h2 only (ADR 0008 section 4 parameters): an HTTP/1
/// request line on it is a protocol error, never answered with an HTTP/1 response.
#[tokio::test(flavor = "multi_thread")]
async fn an_h2_connection_that_sends_an_http1_request_gets_no_http1_answer() {
    let (pki, dir) = (Pki::new(), tempfile::tempdir().unwrap());
    let (listener, addr) = tls_listener(&pki, dir.path()).await;
    let svc = Served::start(listener, HttpLimits::default());
    let tcp = TcpStream::connect(addr).await.unwrap();
    let mut tls = pki.client(&[b"h2"]).connect(tcp).await.unwrap();
    assert_eq!(tls.alpn_protocol(), Some(&b"h2"[..]));
    tls.write_all(b"GET /api/v1/health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let said = read_all(&mut tls).await;
    let text = String::from_utf8_lossy(&said);
    assert!(
        !text.contains("HTTP/1") && !text.contains("ok"),
        "an HTTP/1 answer on an h2 connection: {text:?}"
    );
    let stats = svc.stats.clone();
    eventually("every connection is released", || async {
        stats.open() == 0
    })
    .await;
    svc.stop().await;
}

/// The server ends an HTTP/1 TLS connection (`Connection: close`) with a `close_notify`: the
/// client reads a clean end of stream (`Ok(0)`), not an unexpected EOF.
#[tokio::test(flavor = "multi_thread")]
async fn a_tls_h1_connection_close_ends_with_a_clean_close_notify() {
    let (pki, dir) = (Pki::new(), tempfile::tempdir().unwrap());
    let (listener, addr) = tls_listener(&pki, dir.path()).await;
    let svc = Served::start(listener, HttpLimits::default());
    let tcp = TcpStream::connect(addr).await.unwrap();
    let mut tls = pki.client(&[b"http/1.1"]).connect(tcp).await.unwrap();
    tls.write_all(b"GET /api/v1/health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut buf = Vec::new();
    tokio::time::timeout(GUARD, async {
        let mut chunk = [0u8; 1024];
        loop {
            match tls.read(&mut chunk).await {
                Ok(0) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(e) => panic!("the stream ended without a close_notify: {e}"),
            }
        }
    })
    .await
    .expect("the connection was never closed");
    assert!(String::from_utf8_lossy(&buf).starts_with("HTTP/1.1 200"));
    let stats = svc.stats.clone();
    eventually("every connection is released", || async {
        stats.open() == 0
    })
    .await;
    svc.stop().await;
}

/// Every request over TLS carries the peer of its TCP socket as `ConnectInfo` (the login's
/// throttle and rules read it, ADR 0009 section 5), on HTTP/1.1 and on h2.
#[tokio::test(flavor = "multi_thread")]
async fn requests_over_tls_carry_the_peer_of_their_socket() {
    use axum::extract::{ConnectInfo, Request as AxumRequest};
    let (pki, dir) = (Pki::new(), tempfile::tempdir().unwrap());
    let (listener, addr) = tls_listener(&pki, dir.path()).await;
    let router = Router::new().fallback(|req: AxumRequest| async move {
        req.extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map_or_else(|| "none".to_owned(), |c| c.0.to_string())
    });
    let stats = ConnectionStats::default();
    let stop = CancelToken::new();
    let task = tokio::spawn(http::serve(
        listener,
        router,
        HttpLimits::default(),
        stats.clone(),
        stop.clone(),
    ));
    for alpn in [&b"http/1.1"[..], &b"h2"[..]] {
        let tcp = TcpStream::connect(addr).await.unwrap();
        let mine = tcp.local_addr().unwrap().to_string();
        let tls = pki.client(&[alpn]).connect(tcp).await.unwrap();
        let said = if alpn == b"h2" {
            let (mut send, conn) =
                hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(tls))
                    .await
                    .unwrap();
            let driver = tokio::spawn(conn);
            let request = Request::get("/x").body(Body::empty()).unwrap();
            let response = send.send_request(request).await.unwrap();
            let body = axum::body::to_bytes(Body::new(response.into_body()), 1024)
                .await
                .unwrap();
            drop(send);
            driver.abort();
            String::from_utf8_lossy(&body).into_owned()
        } else {
            let mut tls = tls;
            let text = health_h1(&mut tls).await;
            text.rsplit("\r\n\r\n").next().unwrap_or("").to_owned()
        };
        assert_eq!(said, mine, "{alpn:?}");
    }
    eventually("every connection is released", || async {
        stats.open() == 0
    })
    .await;
    stop.cancel();
    task.await.unwrap();
}

/// What a handler sees of its connection: the control handle's TLS flag and the request's HTTP
/// version, the two facts `GET /api/v1/live/capabilities` reports (#570, ADR 0008 section 8).
fn connection_facts() -> Router {
    use axum::extract::Request as AxumRequest;
    Router::new().fallback(|req: AxumRequest| async move {
        let tls = req
            .extensions()
            .get::<wardenlens_api::ConnectionControl>()
            .map_or("no-handle".to_owned(), |c| c.tls().to_string());
        format!("{tls} {:?}", req.version())
    })
}

/// One `GET /x` over h2 on `io`; the body text.
async fn h2_fact<T>(io: T) -> String
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut send, conn) =
        hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(io))
            .await
            .unwrap();
    let driver = tokio::spawn(conn);
    let response = tokio::time::timeout(
        GUARD,
        send.send_request(Request::get("/x").body(Body::empty()).unwrap()),
    )
    .await
    .unwrap()
    .unwrap();
    let body = axum::body::to_bytes(Body::new(response.into_body()), 1024)
        .await
        .unwrap();
    drop(send);
    driver.abort();
    String::from_utf8_lossy(&body).into_owned()
}

/// The accept loop tells each connection's handle whether it is TLS, and the request's version is
/// the one the connection speaks: TLS with ALPN `h2`, TLS with `http/1.1`, a plain listener over
/// HTTP/1.1, and a plain listener over h2 with prior knowledge (#570).
#[tokio::test(flavor = "multi_thread")]
async fn each_connection_reports_its_tls_and_its_http_version() {
    let (pki, dir) = (Pki::new(), tempfile::tempdir().unwrap());
    let (listener, addr) = tls_listener(&pki, dir.path()).await;
    let tls_stats = ConnectionStats::default();
    let tls_stop = CancelToken::new();
    let tls_task = tokio::spawn(http::serve(
        listener,
        connection_facts(),
        HttpLimits::default(),
        tls_stats.clone(),
        tls_stop.clone(),
    ));
    let tcp = TcpStream::connect(addr).await.unwrap();
    let tls = pki.client(&[b"h2"]).connect(tcp).await.unwrap();
    assert_eq!(h2_fact(tls).await, "true HTTP/2.0");
    let tcp = TcpStream::connect(addr).await.unwrap();
    let mut tls = pki.client(&[b"http/1.1"]).connect(tcp).await.unwrap();
    let text = health_h1(&mut tls).await;
    assert_eq!(
        text.rsplit("\r\n\r\n").next(),
        Some("true HTTP/1.1"),
        "{text}"
    );

    let plain = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let plain_addr = plain.local_addr().unwrap();
    let plain_stats = ConnectionStats::default();
    let plain_stop = CancelToken::new();
    let plain_task = tokio::spawn(http::serve(
        plain,
        connection_facts(),
        HttpLimits {
            http2: true,
            ..HttpLimits::default()
        },
        plain_stats.clone(),
        plain_stop.clone(),
    ));
    let mut tcp = TcpStream::connect(plain_addr).await.unwrap();
    let text = health_h1(&mut tcp).await;
    assert_eq!(
        text.rsplit("\r\n\r\n").next(),
        Some("false HTTP/1.1"),
        "{text}"
    );
    let tcp = TcpStream::connect(plain_addr).await.unwrap();
    assert_eq!(h2_fact(tcp).await, "false HTTP/2.0");

    for (stats, stop, task) in [
        (tls_stats, tls_stop, tls_task),
        (plain_stats, plain_stop, plain_task),
    ] {
        eventually("every connection is released", || async {
            stats.open() == 0
        })
        .await;
        stop.cancel();
        task.await.unwrap();
    }
}

/// The listener's server name and the TLS flag: what the session layer reads.
#[test]
fn the_tls_listener_says_it_terminates_tls() {
    const { assert!(<TlsListener as Accept>::TLS) };
    const { assert!(!<TcpListener as Accept>::TLS) };
}

// ---- the handshake under the accept loop's bounds, on a paused clock ----

/// In-memory connections that terminate TLS: the accept loop runs the handshake as it does on a socket.
struct PipesTls {
    rx: mpsc::UnboundedReceiver<DuplexStream>,
    acceptor: TlsAcceptor,
}

impl Accept for PipesTls {
    type Stream = DuplexStream;
    const TLS: bool = true;

    async fn accept(&mut self) -> io::Result<DuplexStream> {
        match self.rx.recv().await {
            Some(s) => Ok(s),
            None => std::future::pending().await,
        }
    }

    fn acceptor(&self) -> Option<TlsAcceptor> {
        Some(self.acceptor.clone())
    }
}

struct Pipes {
    pki: Pki,
    feed: mpsc::UnboundedSender<DuplexStream>,
    svc: Served,
    t0: Instant,
}

impl Pipes {
    fn start(limits: HttpLimits) -> Self {
        let pki = Pki::new();
        let leaf = pki.leaf();
        let config = ServerTlsConfig::new(
            &ServerIdentity::from_pem(leaf.cert_pem.as_bytes(), leaf.key_pem.as_bytes()).unwrap(),
        )
        .unwrap();
        let (feed, rx) = mpsc::unbounded_channel();
        let listener = PipesTls {
            rx,
            acceptor: config.acceptor(),
        };
        Self {
            pki,
            feed,
            svc: Served::start(listener, limits),
            t0: Instant::now(),
        }
    }

    /// A new client end, queued for the accept loop.
    fn connect(&self) -> DuplexStream {
        let (client, server) = tokio::io::duplex(PIPE);
        self.feed.send(server).unwrap();
        client
    }

    /// A client that has sent the first three bytes of a TLS record and nothing more.
    async fn stalled(&self) -> DuplexStream {
        let mut c = self.connect();
        c.write_all(&[0x16, 0x03, 0x01]).await.unwrap();
        c
    }

    /// Waits (virtual time, in `step`s) until `open` connections are left; the time it took.
    async fn until_open(&self, open: usize, step: Duration) -> Duration {
        let from = Instant::now();
        tokio::time::timeout(HOUR * 2, async {
            while self.svc.stats.open() != open {
                tokio::time::sleep(step).await;
            }
        })
        .await
        .expect("the open count never reached the expected value");
        from.elapsed()
    }

    /// A whole TLS client: handshake, `GET /api/v1/health`; the answer, and when it came. A
    /// client that is never served fails the test on the virtual clock instead of hanging it.
    async fn health(&self) -> (String, Duration) {
        tokio::time::timeout(HOUR, async {
            let mut tls = self
                .pki
                .client(&[b"http/1.1"])
                .connect(self.connect())
                .await
                .unwrap();
            let text = health_h1(&mut tls).await;
            (text, self.t0.elapsed())
        })
        .await
        .expect("the client was never served")
    }
}

/// Criterion 2: a client that stalls mid-handshake is closed within the header timeout (10 s), not
/// before, and frees its connection.
#[tokio::test(start_paused = true)]
async fn a_client_that_stalls_mid_handshake_is_closed_at_the_header_timeout() {
    let p = Pipes::start(HttpLimits::default());
    let mut stalled = p.stalled().await;
    let step = Duration::from_millis(100);
    p.until_open(1, step).await;
    tokio::time::sleep(Duration::from_secs(9)).await;
    assert_eq!(p.svc.stats.open(), 1, "closed before the timeout");
    let took = p.until_open(0, step).await;
    assert!(took <= Duration::from_secs(1) + step, "{took:?}");
    assert!(
        p.t0.elapsed() >= HEADER_READ_TIMEOUT,
        "{:?}",
        p.t0.elapsed()
    );
    // The server's end is gone: the client reads EOF (nothing was sent back).
    assert_eq!(read_all(&mut stalled).await, Vec::<u8>::new());
    p.svc.stop().await;
}

/// Criterion 2: the 256-permit cap holds for handshakes. 256 stalled clients fill it, the 257th
/// is not served until the stalled ones time out, and no more than 256 connections are ever open.
#[tokio::test(start_paused = true)]
async fn stalled_handshakes_hold_the_cap_of_256_and_the_next_client_waits_for_a_permit() {
    assert_eq!(MAX_CONNECTIONS, 256);
    let p = Pipes::start(HttpLimits::default());
    let mut held = Vec::new();
    for _ in 0..MAX_CONNECTIONS {
        held.push(p.stalled().await);
    }
    p.until_open(MAX_CONNECTIONS, Duration::from_millis(10))
        .await;
    let late = tokio::time::timeout(Duration::from_secs(5), p.health()).await;
    assert!(
        late.is_err(),
        "the 257th client was served while the cap was full"
    );
    // The stalled handshakes time out; the 257th is then served, at about the header timeout.
    let (text, at) = p.health().await;
    assert!(text.starts_with("HTTP/1.1 200"), "{text}");
    assert!(at >= HEADER_READ_TIMEOUT, "{at:?}");
    assert!(at < HEADER_READ_TIMEOUT * 2, "{at:?}");
    assert_eq!(p.svc.stats.peak(), MAX_CONNECTIONS);
    drop(held);
    p.svc.stop().await;
}

/// The handshake is not run by the accept loop itself: a stalled client does not delay the next one.
#[tokio::test(start_paused = true)]
async fn a_stalled_handshake_does_not_delay_the_next_client() {
    let p = Pipes::start(HttpLimits::default());
    let _stalled = p.stalled().await;
    let (text, at) = p.health().await;
    assert!(text.starts_with("HTTP/1.1 200"), "{text}");
    assert!(at < Duration::from_secs(1), "{at:?}");
    p.svc.stop().await;
}

/// Graceful shutdown covers in-flight handshakes: a stop ends them at once instead of waiting
/// for the header timeout or the grace.
#[tokio::test(start_paused = true)]
async fn a_stop_ends_an_in_flight_handshake_at_once() {
    let p = Pipes::start(HttpLimits {
        header_read_timeout: HOUR * 10,
        grace: Duration::from_secs(20),
        ..HttpLimits::default()
    });
    let mut stalled = p.stalled().await;
    p.until_open(1, Duration::from_millis(10)).await;
    let stats = p.svc.stats.clone();
    let took = p.svc.stop().await;
    assert!(took < Duration::from_secs(1), "{took:?}");
    assert_eq!(stats.open(), 0);
    assert_eq!(read_all(&mut stalled).await, Vec::<u8>::new());
}

/// A client that finishes the handshake in time is then served under the same limits: the
/// connection count stays at one for it, and the connection is released when it is done.
#[tokio::test(start_paused = true)]
async fn a_completed_handshake_is_served_and_released() {
    let p = Pipes::start(HttpLimits::default());
    let (text, _) = p.health().await;
    assert!(text.starts_with("HTTP/1.1 200"), "{text}");
    p.until_open(0, Duration::from_millis(10)).await;
    assert_eq!(p.svc.stats.peak(), 1);
    p.svc.stop().await;
}

/// Silence after a completed handshake: the connection (and its permit) is released at the
/// header timeout of the first request, 10 s after the handshake. Together with the handshake's
/// own 10 s that is the combined bound of 20 s from the accept (documented in `http`).
#[tokio::test(start_paused = true)]
async fn a_client_silent_after_the_handshake_is_closed_at_the_header_timeout_and_released() {
    // One permit: the health call at the end is served only if the silent client's was released.
    let p = Pipes::start(HttpLimits {
        max_connections: 1,
        ..HttpLimits::default()
    });
    let mut tls = p
        .pki
        .client(&[b"http/1.1"])
        .connect(p.connect())
        .await
        .unwrap();
    let handshaken = Instant::now();
    p.until_open(1, Duration::from_millis(10)).await;
    tokio::time::sleep(Duration::from_secs(9)).await;
    assert_eq!(p.svc.stats.open(), 1, "closed before the header timeout");
    p.until_open(0, Duration::from_millis(100)).await;
    let took = handshaken.elapsed();
    assert!(took >= HEADER_READ_TIMEOUT, "{took:?}");
    assert!(
        took <= HEADER_READ_TIMEOUT + http::ABORT_GRACE + Duration::from_secs(1),
        "{took:?}"
    );
    // The permit is back: another client is served at once.
    let (text, _) = p.health().await;
    assert!(text.starts_with("HTTP/1.1 200"), "{text}");
    assert_eq!(read_all(&mut tls).await, Vec::<u8>::new());
    p.svc.stop().await;
}
