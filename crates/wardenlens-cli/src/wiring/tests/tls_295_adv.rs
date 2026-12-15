//! Adversary round 1 for #295: the TLS handshake and what follows it under the accept loop's
//! bounds (paused clock over in-memory pipes), and the plain listener's write path after the
//! change that wraps every stream. Synthetic certificates only.

use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};

use axum::Router;
use axum::routing::get;
use tokio::io::{AsyncRead, AsyncWrite, DuplexStream, ReadBuf};
use tokio::time::Instant;
use wardenlens_tls::{ServerIdentity, ServerTlsConfig, TlsAcceptor};

use super::super::tls::tests::Pki;
use super::*;
use http::{ABORT_GRACE, HEADER_READ_TIMEOUT, WRITE_STALL};

const HOUR: Duration = Duration::from_secs(3600);
const PIPE: usize = 16 * 1024;
const BIG: usize = 8 * 1024 * 1024;

fn router() -> Router {
    Router::new()
        .route("/api/v1/health", get(|| async { "ok" }))
        .route("/big", get(|| async { vec![b'x'; BIG] }))
}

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

struct Svc {
    stats: ConnectionStats,
    stop: CancelToken,
    task: JoinHandle<()>,
}

impl Svc {
    fn start<L: Accept>(listener: L, limits: HttpLimits, router: Router) -> Self {
        let stats = ConnectionStats::default();
        let stop = CancelToken::new();
        let task = tokio::spawn(http::serve(
            listener,
            router,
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

struct Tls {
    pki: Pki,
    feed: mpsc::UnboundedSender<DuplexStream>,
    svc: Svc,
}

impl Tls {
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
            svc: Svc::start(listener, limits, router()),
        }
    }

    fn connect(&self) -> DuplexStream {
        let (client, server) = tokio::io::duplex(PIPE);
        self.feed.send(server).unwrap();
        client
    }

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
}

/// Reads to EOF (a reset counts as EOF) within the paused-clock bound.
async fn drain_to_eof<R: AsyncReadExt + Unpin>(r: &mut R) {
    let mut b = [0u8; 4096];
    tokio::time::timeout(HOUR, async {
        loop {
            match r.read(&mut b).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
    })
    .await
    .expect("never closed");
}

/// ADR 0009 section 8.5 and #344: an `h2` connection that completed the handshake and then sends
/// nothing (not even the preface) is closed within the header timeout and the abort grace.
#[tokio::test(start_paused = true)]
async fn an_h2_client_silent_after_the_handshake_is_closed_at_the_header_timeout() {
    let t = Tls::start(HttpLimits::default());
    let mut tls = t.pki.client(&[b"h2"]).connect(t.connect()).await.unwrap();
    assert_eq!(tls.alpn_protocol(), Some(&b"h2"[..]));
    let from = Instant::now();
    t.until_open(1, Duration::from_millis(10)).await;
    t.until_open(0, Duration::from_millis(100)).await;
    let took = from.elapsed();
    assert!(
        took <= HEADER_READ_TIMEOUT + ABORT_GRACE + Duration::from_secs(1),
        "{took:?}"
    );
    drain_to_eof(&mut tls).await;
    t.svc.stop().await;
}

/// The same with a partial h2 preface, which the h2-only builder (ALPN `h2` negotiated) reads as an unfinished preface.
#[tokio::test(start_paused = true)]
async fn an_h2_client_that_sends_half_the_preface_is_closed_at_the_header_timeout() {
    let t = Tls::start(HttpLimits::default());
    let mut tls = t.pki.client(&[b"h2"]).connect(t.connect()).await.unwrap();
    tls.write_all(b"PRI * HTTP/2").await.unwrap();
    tls.flush().await.unwrap();
    let from = Instant::now();
    t.until_open(0, Duration::from_millis(100)).await;
    let took = from.elapsed();
    assert!(
        took <= HEADER_READ_TIMEOUT + ABORT_GRACE + Duration::from_secs(1),
        "{took:?}"
    );
    drain_to_eof(&mut tls).await;
    t.svc.stop().await;
}

/// Slowloris after the handshake: an `http/1.1` client drips one header byte a second for ever.
/// The header timeout ends it; the connection does not live longer than handshake + header timeout.
#[tokio::test(start_paused = true)]
async fn a_slowloris_after_the_handshake_is_cut_by_the_header_timeout() {
    let t = Tls::start(HttpLimits::default());
    let t0 = Instant::now();
    let mut tls = t
        .pki
        .client(&[b"http/1.1"])
        .connect(t.connect())
        .await
        .unwrap();
    let stats = t.svc.stats.clone();
    let drip = async {
        let line = b"GET /api/v1/health HTTP/1.1\r\nX-Pad: ";
        for b in line.iter().chain(std::iter::repeat(&b'a')) {
            if tls.write_all(&[*b]).await.is_err() || tls.flush().await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
            if stats.open() == 0 {
                break;
            }
        }
    };
    tokio::time::timeout(HOUR, drip).await.unwrap();
    let took = t0.elapsed();
    assert!(
        took <= HEADER_READ_TIMEOUT * 2 + Duration::from_secs(2),
        "a dripping client lived {took:?}"
    );
    t.svc.stop().await;
}

/// A `ClientHello` dripped one byte a second (progress, never complete) is still closed at the
/// header timeout from the connect: the bound is on the whole handshake, not per read.
#[tokio::test(start_paused = true)]
async fn a_dripped_client_hello_is_closed_at_the_header_timeout() {
    let t = Tls::start(HttpLimits::default());
    let mut c = t.connect();
    let t0 = Instant::now();
    // A handshake record header announcing 512 bytes, then a byte a second.
    let stats = t.svc.stats.clone();
    let mut wrote = 0usize;
    let drip = async {
        let mut bytes = vec![
            0x16, 0x03, 0x01, 0x02, 0x00, 0x01, 0x00, 0x01, 0xfc, 0x03, 0x03,
        ];
        bytes.extend(std::iter::repeat_n(0u8, 400));
        for b in bytes {
            if c.write_all(&[b]).await.is_err() {
                break;
            }
            wrote += 1;
            tokio::time::sleep(Duration::from_secs(1)).await;
            if stats.open() == 0 {
                break;
            }
        }
    };
    tokio::time::timeout(HOUR, drip).await.unwrap();
    let took = t0.elapsed();
    assert!(
        took <= HEADER_READ_TIMEOUT + Duration::from_secs(2),
        "{took:?} ({wrote} bytes)"
    );
    t.svc.stop().await;
}

const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

fn h2_frame(ty: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let len = u32::try_from(payload.len()).unwrap();
    let mut f = len.to_be_bytes()[1..].to_vec();
    f.push(ty);
    f.push(flags);
    f.extend_from_slice(&stream.to_be_bytes());
    f.extend_from_slice(payload);
    f
}

/// Preface, `SETTINGS` (`INITIAL_WINDOW_SIZE` 2^31-1), a connection `WINDOW_UPDATE` to the same, and
/// `GET /big` on stream 1: after this the peer reads nothing.
fn h2_big_request() -> Vec<u8> {
    let mut hello = PREFACE.to_vec();
    hello.extend(h2_frame(4, 0, 0, &[0, 4, 0x7f, 0xff, 0xff, 0xff]));
    hello.extend(h2_frame(8, 0, 0, &(0x7fff_ffffu32 - 65_535).to_be_bytes()));
    let mut block = vec![0x82, 0x86, 0x04, 4];
    block.extend_from_slice(b"/big");
    block.extend_from_slice(&[0x01, 4]);
    block.extend_from_slice(b"test");
    hello.extend(h2_frame(1, 0x5, 1, &block));
    hello
}

/// #344's write stall over TLS (R3, kept by ADR 0009 section 8.5): a client that asks for a large
/// body and never reads is cut at the write stall, on `http/1.1` and on `h2`, as it is on the
/// plain listener (the control below). The stall wrapper sits below the TLS layer (since #702), so
/// it sees the bytes the socket actually takes: bytes the TLS layer merely buffers (up to 64 KiB)
/// no longer count as progress. Before #702 the wrapper sat above the TLS layer, buffered bytes
/// re-armed the timer, and on h2 the 10 s stall never fired; the connection lived until the h2
/// keep-alive (20 s + 10 s) ended it. This test fails on that behaviour.
#[tokio::test(start_paused = true)]
async fn a_tls_client_that_never_reads_is_cut_by_the_write_stall() {
    for alpn in [&b"http/1.1"[..], &b"h2"[..]] {
        let t = Tls::start(HttpLimits::default());
        let mut tls = t.pki.client(&[alpn]).connect(t.connect()).await.unwrap();
        if alpn == b"h2" {
            tls.write_all(&h2_big_request()).await.unwrap();
        } else {
            tls.write_all(b"GET /big HTTP/1.1\r\nHost: x\r\n\r\n")
                .await
                .unwrap();
        }
        tls.flush().await.unwrap();
        let from = Instant::now();
        t.until_open(0, Duration::from_millis(250)).await;
        let took = from.elapsed();
        assert!(
            took <= WRITE_STALL + ABORT_GRACE + Duration::from_secs(2),
            "{}: {took:?}",
            String::from_utf8_lossy(alpn)
        );
        drop(tls);
        t.svc.stop().await;
    }
}

/// Control for the test above: the same never-reading h2 peer on the plain listener (prior
/// knowledge): it is cut at the write stall, as #344 made it, so a failure of the test above is
/// specific to the TLS path.
#[tokio::test(start_paused = true)]
async fn control_a_plain_h2_client_that_never_reads_is_cut_by_the_write_stall() {
    let (feed, rx) = mpsc::unbounded_channel();
    let svc = Svc::start(
        PipesPlain { rx },
        HttpLimits {
            http2: true,
            ..HttpLimits::default()
        },
        router(),
    );
    let (mut client, server) = tokio::io::duplex(PIPE);
    feed.send(Vectored {
        inner: server,
        vectored: Arc::new(AtomicUsize::new(0)),
    })
    .unwrap();
    client.write_all(&h2_big_request()).await.unwrap();
    let from = Instant::now();
    tokio::time::timeout(HOUR, async {
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            if svc.stats.open() == 0 && from.elapsed() > Duration::from_secs(1) {
                break;
            }
        }
    })
    .await
    .unwrap();
    let took = from.elapsed();
    assert!(took >= WRITE_STALL, "closed before any stall: {took:?}");
    assert!(
        took <= WRITE_STALL + ABORT_GRACE + Duration::from_secs(2),
        "plain h2: {took:?}"
    );
    drop(client);
    svc.stop().await;
}

/// A TLS 1.2-only client is refused by the listener (ADR 0009 section 8.5) and gets no HTTP.
#[tokio::test(start_paused = true)]
async fn a_tls12_only_client_is_refused() {
    let t = Tls::start(HttpLimits::default());
    let client =
        wardenlens_tls::testing::TestClient::tls12_only(t.pki.ca_pem.as_bytes(), "127.0.0.1")
            .unwrap();
    let r = tokio::time::timeout(HOUR, client.connect(t.connect()))
        .await
        .unwrap();
    assert!(r.is_err(), "a TLS 1.2 client completed a handshake");
    t.until_open(0, Duration::from_millis(10)).await;
    t.svc.stop().await;
}

/// Stop with many handshakes in flight, a few complete h2 connections and an h1 keep-alive:
/// `serve` returns within the grace and nothing stays open.
#[tokio::test(start_paused = true)]
async fn a_stop_with_handshakes_and_served_connections_leaves_nothing_open() {
    let t = Tls::start(HttpLimits {
        grace: Duration::from_secs(5),
        ..HttpLimits::default()
    });
    let mut held = Vec::new();
    for _ in 0..50 {
        let mut c = t.connect();
        c.write_all(&[0x16, 0x03, 0x01]).await.unwrap();
        held.push(c);
    }
    let mut tls_conns = Vec::new();
    for alpn in [&b"h2"[..], &b"http/1.1"[..], &b"h2"[..]] {
        let tls = t.pki.client(&[alpn]).connect(t.connect()).await.unwrap();
        tls_conns.push(tls);
    }
    t.until_open(53, Duration::from_millis(10)).await;
    let stats = t.svc.stats.clone();
    let took = t.svc.stop().await;
    assert!(
        took <= Duration::from_secs(5) + Duration::from_secs(6),
        "{took:?}"
    );
    assert_eq!(stats.open(), 0);
    drop((held, tls_conns));
}

// ---- the plain listener's write path ----

/// A plain in-memory stream that, like a `TcpStream`, supports vectored writes, and counts them.
struct Vectored {
    inner: DuplexStream,
    vectored: Arc<AtomicUsize>,
}

impl AsyncRead for Vectored {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for Vectored {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }
    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        this.vectored.fetch_add(1, Ordering::SeqCst);
        Pin::new(&mut this.inner).poll_write_vectored(cx, bufs)
    }
    fn is_write_vectored(&self) -> bool {
        true
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

struct PipesPlain {
    rx: mpsc::UnboundedReceiver<Vectored>,
}

impl Accept for PipesPlain {
    type Stream = Vectored;

    async fn accept(&mut self) -> io::Result<Vectored> {
        match self.rx.recv().await {
            Some(s) => Ok(s),
            None => std::future::pending().await,
        }
    }
}

/// The plain listener (most deployments: loopback, behind `tailscale serve`) must keep the
/// socket's vectored writes: before #295 hyper saw the `TcpStream`'s `is_write_vectored` through
/// the stall wrapper and queued body chunks; wrapping every stream in a type that does not
/// forward it turns that into a copy of every body byte into hyper's flat buffer.
#[tokio::test(start_paused = true)]
async fn the_plain_listener_keeps_the_sockets_vectored_writes() {
    let (feed, rx) = mpsc::unbounded_channel();
    let svc = Svc::start(PipesPlain { rx }, HttpLimits::default(), router());
    let vectored = Arc::new(AtomicUsize::new(0));
    let (mut client, server) = tokio::io::duplex(BIG * 2);
    feed.send(Vectored {
        inner: server,
        vectored: Arc::clone(&vectored),
    })
    .unwrap();
    client
        .write_all(b"GET /big HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    drain_to_eof(&mut client).await;
    assert!(
        vectored.load(Ordering::SeqCst) > 0,
        "hyper never used a vectored write on the plain listener"
    );
    svc.stop().await;
}
