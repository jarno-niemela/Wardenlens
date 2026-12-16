//! Adversary round 1 for #702: the stall wrapper under TLS (handshake writes, slow readers), the
//! h2-only connection after ALPN `h2` against the plain prior-knowledge h2 (ADR 0008 section 4),
//! and body integrity through the vectored write path over TLS. Paused clock over in-memory
//! pipes; synthetic certificates only.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::Router;
use axum::body::Body;
use axum::routing::get;
use hyper::Request;
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::io::{AsyncRead, AsyncWrite, DuplexStream, Join, ReadBuf};
use tokio::time::Instant;
use wardenlens_tls::{ServerIdentity, ServerTlsConfig, TlsAcceptor};

use super::super::tls::tests::Pki;
use super::*;
use http::{ABORT_GRACE, HEADER_READ_TIMEOUT};

const HOUR: Duration = Duration::from_secs(3600);
const PIPE: usize = 16 * 1024;
const BIG: usize = 4 * 1024 * 1024;
/// A body that fits h2's 400 KiB send buffer, so hyper ends it before most of it is sent.
const MID: usize = 200 * 1024;
const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

/// A body no two adjacent 251-byte windows of which are equal: a lost, doubled or reordered
/// chunk shows.
fn pattern() -> Vec<u8> {
    (0..BIG)
        .map(|i| u8::try_from(i % 251).unwrap() ^ u8::try_from((i / 251) % 256).unwrap())
        .collect()
}

fn router() -> Router {
    Router::new()
        .route("/api/v1/health", get(|| async { "ok" }))
        .route("/big", get(|| async { pattern() }))
        .route("/mid", get(|| async { vec![7u8; MID] }))
}

/// A pipe listener for any stream type, TLS when it has an acceptor.
struct Pipes<S> {
    rx: mpsc::UnboundedReceiver<S>,
    acceptor: Option<TlsAcceptor>,
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send + 'static> Accept for Pipes<S> {
    type Stream = S;

    async fn accept(&mut self) -> io::Result<S> {
        match self.rx.recv().await {
            Some(s) => Ok(s),
            None => std::future::pending().await,
        }
    }

    fn acceptor(&self) -> Option<TlsAcceptor> {
        self.acceptor.clone()
    }
}

struct Svc<S> {
    pki: Pki,
    feed: mpsc::UnboundedSender<S>,
    stats: ConnectionStats,
    stop: CancelToken,
    task: JoinHandle<()>,
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send + 'static> Svc<S> {
    fn start(limits: HttpLimits, tls: bool) -> Self {
        let pki = Pki::new();
        let acceptor = tls.then(|| {
            let leaf = pki.leaf();
            ServerTlsConfig::new(
                &ServerIdentity::from_pem(leaf.cert_pem.as_bytes(), leaf.key_pem.as_bytes())
                    .unwrap(),
            )
            .unwrap()
            .acceptor()
        });
        let (feed, rx) = mpsc::unbounded_channel();
        let stats = ConnectionStats::default();
        let stop = CancelToken::new();
        let task = tokio::spawn(http::serve(
            Pipes { rx, acceptor },
            router(),
            limits,
            stats.clone(),
            stop.clone(),
        ));
        Self {
            pki,
            feed,
            stats,
            stop,
            task,
        }
    }

    async fn until_open(&self, open: usize, step: Duration) {
        tokio::time::timeout(HOUR * 2, async {
            while self.stats.open() != open {
                tokio::time::sleep(step).await;
            }
        })
        .await
        .expect("the open count never reached the expected value");
    }

    async fn stop(self) {
        self.stop.cancel();
        tokio::time::timeout(HOUR, self.task)
            .await
            .expect("serve never returned")
            .unwrap();
    }
}

impl Svc<DuplexStream> {
    fn connect(&self) -> DuplexStream {
        let (client, server) = tokio::io::duplex(PIPE);
        self.feed.send(server).unwrap();
        client
    }
}

/// A read side that never yields a byte and never wakes: a peer that does not read.
struct NeverRead;

impl AsyncRead for NeverRead {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Poll::Pending
    }
}

fn h2_frame(ty: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let len = u32::try_from(payload.len()).unwrap();
    let mut f = len.to_be_bytes()[1..].to_vec();
    f.push(ty);
    f.push(flags);
    f.extend_from_slice(&stream.to_be_bytes());
    f.extend_from_slice(payload);
    f
}

/// Every frame the server sends in the first second after the client's preface and an empty
/// `SETTINGS`: `(type, flags, stream, payload)`.
async fn server_opening<S: AsyncReadExt + AsyncWriteExt + Unpin>(
    s: &mut S,
) -> Vec<(u8, u8, u32, Vec<u8>)> {
    let mut hello = PREFACE.to_vec();
    hello.extend(h2_frame(4, 0, 0, &[]));
    s.write_all(&hello).await.unwrap();
    s.flush().await.unwrap();
    let mut frames = Vec::new();
    loop {
        let mut head = [0u8; 9];
        match tokio::time::timeout(Duration::from_secs(1), s.read_exact(&mut head)).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => panic!("the connection ended in the opening: {e}"),
            Err(_) => break,
        }
        let len = usize::try_from(u32::from_be_bytes([0, head[0], head[1], head[2]])).unwrap();
        let mut payload = vec![0u8; len];
        s.read_exact(&mut payload).await.unwrap();
        let stream = u32::from_be_bytes([head[5], head[6], head[7], head[8]]) & 0x7fff_ffff;
        frames.push((head[3], head[4], stream, payload));
    }
    frames
}

/// ADR 0008 section 4 on the h2-only connection after ALPN `h2`: the server's opening (its
/// `SETTINGS`, the connection window update, the ack) is byte for byte what the plain listener's
/// prior-knowledge h2 sends, and carries the section's values.
#[tokio::test(start_paused = true)]
async fn the_h2_opening_after_alpn_equals_the_plain_prior_knowledge_opening() {
    let tls_svc = Svc::<DuplexStream>::start(HttpLimits::default(), true);
    let mut tls = tls_svc
        .pki
        .client(&[b"h2"])
        .connect(tls_svc.connect())
        .await
        .unwrap();
    assert_eq!(tls.alpn_protocol(), Some(&b"h2"[..]));
    let over_tls = server_opening(&mut tls).await;

    let plain_svc = Svc::<DuplexStream>::start(
        HttpLimits {
            http2: true,
            ..HttpLimits::default()
        },
        false,
    );
    let mut plain = plain_svc.connect();
    let over_plain = server_opening(&mut plain).await;
    assert_eq!(over_tls, over_plain);

    let settings = &over_tls
        .iter()
        .find(|f| f.0 == 4 && f.1 & 1 == 0)
        .expect("no SETTINGS from the server")
        .3;
    let mut values = std::collections::BTreeMap::new();
    for kv in settings.chunks(6) {
        values.insert(
            u16::from_be_bytes([kv[0], kv[1]]),
            u32::from_be_bytes([kv[2], kv[3], kv[4], kv[5]]),
        );
    }
    // The four values of ADR 0008 section 4 as literals, so a wrong constant fails too.
    assert_eq!(values.get(&3), Some(&16), "{values:?}");
    assert_eq!(values.get(&4), Some(&65_536), "{values:?}");
    assert_eq!(values.get(&5), Some(&32_768), "{values:?}");
    assert_eq!(values.get(&6), Some(&16_384), "{values:?}");
    assert_eq!(values.get(&3), Some(&http::H2_MAX_STREAMS), "{values:?}");
    assert_eq!(values.get(&4), Some(&http::H2_STREAM_WINDOW), "{values:?}");
    assert_eq!(values.get(&5), Some(&http::H2_MAX_FRAME), "{values:?}");
    assert_eq!(
        values.get(&6),
        Some(&http::H2_MAX_HEADER_LIST),
        "{values:?}"
    );
    drop((tls, plain));
    tls_svc.stop().await;
    plain_svc.stop().await;
}

/// #344 under the handshake: the stall wrapper is now below TLS, so a client that sends its
/// `ClientHello` and never reads the server's flight is cut at the write stall, not only at the
/// (here much longer) handshake timeout.
#[tokio::test(start_paused = true)]
async fn a_server_flight_that_is_never_read_is_cut_by_the_write_stall() {
    let stall = Duration::from_secs(2);
    let svc = Svc::<Join<DuplexStream, DuplexStream>>::start(
        HttpLimits {
            write_stall: stall,
            header_read_timeout: Duration::from_secs(60),
            ..HttpLimits::default()
        },
        true,
    );
    // Client to server: a roomy pipe. Server to client: 64 bytes that nobody reads.
    let (up_client, up_server) = tokio::io::duplex(PIPE);
    let (down_client, down_server) = tokio::io::duplex(64);
    svc.feed
        .send(tokio::io::join(up_server, down_server))
        .unwrap();
    let client = svc.pki.client(&[b"h2"]);
    let hello = tokio::spawn(async move {
        let _ = client.connect(tokio::io::join(NeverRead, up_client)).await;
    });
    let from = Instant::now();
    svc.until_open(1, Duration::from_millis(10)).await;
    svc.until_open(0, Duration::from_millis(100)).await;
    let took = from.elapsed();
    assert!(
        took <= stall + Duration::from_secs(1),
        "a never-read server flight held the permit {took:?} (stall {stall:?})"
    );
    hello.abort();
    drop(down_client);
    svc.stop().await;
}

/// `GET /big` on `s` (HTTP/1.1, or h2 with the client's windows opened all the way).
async fn ask_big<S: AsyncReadExt + AsyncWriteExt + Unpin>(s: &mut S, h2: bool) {
    if h2 {
        let mut hello = PREFACE.to_vec();
        hello.extend(h2_frame(4, 0, 0, &[0, 4, 0x7f, 0xff, 0xff, 0xff]));
        hello.extend(h2_frame(8, 0, 0, &(0x7fff_ffffu32 - 65_535).to_be_bytes()));
        let mut block = vec![0x82, 0x86, 0x04, 4];
        block.extend_from_slice(b"/big");
        block.extend_from_slice(&[0x01, 4]);
        block.extend_from_slice(b"test");
        hello.extend(h2_frame(1, 0x5, 1, &block));
        s.write_all(&hello).await.unwrap();
    } else {
        s.write_all(b"GET /big HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
    }
    s.flush().await.unwrap();
}

/// Reads `/big` slowly but steadily: 30 rounds of 4 s (120 s, twelve stall periods), each taking
/// 32 KiB, at least two full TLS records, so the socket itself is read every round (a 4 KiB read
/// can be served from the client's buffered record for longer than the stall). An h2 peer answers
/// the server's keep-alive PINGs, as a live one does. Panics naming the round the server cut it;
/// the body (4 MiB) is far from done at the end.
async fn read_slowly<S: AsyncReadExt + AsyncWriteExt + Unpin>(
    s: &mut S,
    h2: bool,
    stats: &ConnectionStats,
    what: &str,
) {
    let mut chunk = vec![0u8; 4096];
    let mut frames = Vec::new();
    let mut total = 0usize;
    let start = Instant::now();
    for round in 0..30 {
        tokio::time::sleep(Duration::from_secs(4)).await;
        let mut this_round = 0usize;
        while this_round < 32 * 1024 {
            let n = match tokio::time::timeout(Duration::from_secs(1), s.read(&mut chunk)).await {
                Err(tokio::time::error::Elapsed { .. }) => {
                    panic!("{what}: nothing to read in round {round}")
                }
                Ok(Err(e)) => panic!(
                    "{what}: cut in round {round}, {:?} after the request, {total} bytes in: {e}",
                    start.elapsed()
                ),
                Ok(Ok(0)) => panic!(
                    "{what}: EOF in round {round}, {:?} after the request",
                    start.elapsed()
                ),
                Ok(Ok(n)) => n,
            };
            this_round += n;
            if h2 {
                frames.extend_from_slice(&chunk[..n]);
                while frames.len() >= 9 {
                    let len =
                        usize::try_from(u32::from_be_bytes([0, frames[0], frames[1], frames[2]]))
                            .unwrap();
                    if frames.len() < 9 + len {
                        break;
                    }
                    let frame: Vec<u8> = frames.drain(..9 + len).collect();
                    if frame[3] == 6 && frame[4] & 1 == 0 {
                        s.write_all(&h2_frame(6, 1, 0, &frame[9..])).await.unwrap();
                        s.flush().await.unwrap();
                    }
                }
            }
        }
        total += this_round;
        assert_eq!(stats.open(), 1, "{what}: released in round {round}");
    }
    assert!(total < BIG, "{total}");
}

/// The other side of the stall rule under TLS: an `http/1.1` client that reads slowly but
/// steadily (32 KiB every 4 s, well inside the stall) makes socket progress and is not cut.
#[tokio::test(start_paused = true)]
async fn a_slow_but_steady_tls_h1_reader_is_not_cut_by_the_write_stall() {
    let svc = Svc::<DuplexStream>::start(HttpLimits::default(), true);
    let mut tls = svc
        .pki
        .client(&[b"http/1.1"])
        .connect(svc.connect())
        .await
        .unwrap();
    ask_big(&mut tls, false).await;
    read_slowly(&mut tls, false, &svc.stats, "tls h1").await;
    drop(tls);
    svc.until_open(0, Duration::from_millis(100)).await;
    svc.stop().await;
}

/// The same reader on h2, over TLS (ALPN) and plain (prior knowledge): the response stream is
/// still open (its 4 MiB body is being sent), so neither the write stall nor the h2 idle bound
/// ("no open stream for 30 s", ADR 0008 section 4) may close the connection.
#[tokio::test(start_paused = true)]
async fn a_slow_but_steady_h2_reader_of_a_large_body_is_not_cut() {
    for tls in [false, true] {
        let svc = Svc::<DuplexStream>::start(
            HttpLimits {
                http2: true,
                ..HttpLimits::default()
            },
            tls,
        );
        if tls {
            let mut s = svc
                .pki
                .client(&[b"h2"])
                .connect(svc.connect())
                .await
                .unwrap();
            ask_big(&mut s, true).await;
            read_slowly(&mut s, true, &svc.stats, "tls h2").await;
        } else {
            let mut s = svc.connect();
            ask_big(&mut s, true).await;
            read_slowly(&mut s, true, &svc.stats, "plain h2").await;
        }
        svc.until_open(0, Duration::from_millis(100)).await;
        svc.stop().await;
    }
}

/// The vectored write path over TLS loses, doubles or reorders nothing: a 4 MiB patterned body
/// arrives byte-exact on `http/1.1` and on `h2` through a 16 KiB pipe.
#[tokio::test(start_paused = true)]
async fn a_big_body_over_tls_arrives_byte_exact_on_h1_and_h2() {
    let expected = pattern();
    for alpn in [&b"http/1.1"[..], &b"h2"[..]] {
        let svc = Svc::<DuplexStream>::start(HttpLimits::default(), true);
        let tls = svc
            .pki
            .client(&[alpn])
            .connect(svc.connect())
            .await
            .unwrap();
        let io = TokioIo::new(tls);
        let request = Request::get("/big")
            .header("host", "x")
            .body(Body::empty())
            .unwrap();
        let body = if alpn == b"h2" {
            let (mut send, conn) = hyper::client::conn::http2::handshake(TokioExecutor::new(), io)
                .await
                .unwrap();
            let driver = tokio::spawn(conn);
            let r = send.send_request(request).await.unwrap();
            let b = tokio::time::timeout(
                HOUR,
                axum::body::to_bytes(Body::new(r.into_body()), usize::MAX),
            )
            .await
            .unwrap()
            .unwrap();
            driver.abort();
            b
        } else {
            let (mut send, conn) = hyper::client::conn::http1::handshake(io).await.unwrap();
            let driver = tokio::spawn(conn);
            let r = send.send_request(request).await.unwrap();
            let b = tokio::time::timeout(
                HOUR,
                axum::body::to_bytes(Body::new(r.into_body()), usize::MAX),
            )
            .await
            .unwrap()
            .unwrap();
            driver.abort();
            b
        };
        assert_eq!(
            body.len(),
            expected.len(),
            "{}",
            String::from_utf8_lossy(alpn)
        );
        assert!(
            body == expected,
            "{}: the body differs",
            String::from_utf8_lossy(alpn)
        );
        svc.until_open(0, Duration::from_millis(100)).await;
        svc.stop().await;
    }
}

/// The documented sequence bound: a client that handshakes at the last moment of the handshake
/// timeout and then says nothing is closed by the first request's header timeout, so no later
/// than 2 x `header_read_timeout` + the abort grace from the accept.
#[tokio::test(start_paused = true)]
async fn a_late_handshake_then_silence_is_closed_within_the_documented_sum() {
    for alpn in [&b"http/1.1"[..], &b"h2"[..]] {
        let svc = Svc::<DuplexStream>::start(HttpLimits::default(), true);
        let pipe = svc.connect();
        let accepted = Instant::now();
        svc.until_open(1, Duration::from_millis(10)).await;
        tokio::time::sleep(Duration::from_secs(8)).await;
        let _tls = svc.pki.client(&[alpn]).connect(pipe).await.unwrap();
        svc.until_open(0, Duration::from_millis(100)).await;
        let took = accepted.elapsed();
        assert!(
            took <= HEADER_READ_TIMEOUT * 2 + ABORT_GRACE + Duration::from_secs(1),
            "{}: {took:?}",
            String::from_utf8_lossy(alpn)
        );
        svc.stop().await;
    }
}

/// `GET path` on h2; `wide` opens the client's windows all the way, otherwise they stay at the
/// protocol default of 65,535 bytes, which the client never raises.
async fn ask_h2<S: AsyncReadExt + AsyncWriteExt + Unpin>(s: &mut S, path: &str, wide: bool) {
    let mut hello = PREFACE.to_vec();
    if wide {
        hello.extend(h2_frame(4, 0, 0, &[0, 4, 0x7f, 0xff, 0xff, 0xff]));
        hello.extend(h2_frame(8, 0, 0, &(0x7fff_ffffu32 - 65_535).to_be_bytes()));
    } else {
        hello.extend(h2_frame(4, 0, 0, &[]));
    }
    let mut block = vec![0x82, 0x86, 0x04, u8::try_from(path.len()).unwrap()];
    block.extend_from_slice(path.as_bytes());
    block.extend_from_slice(&[0x01, 4]);
    block.extend_from_slice(b"test");
    hello.extend(h2_frame(1, 0x5, 1, &block));
    s.write_all(&hello).await.unwrap();
    s.flush().await.unwrap();
}

/// Reads everything the server sends, promptly, answering its `PING`s, and sending a `PING`
/// of its own every `ping_every` when that is set, until the server closes the connection.
/// Returns how long that took and the `DATA` payload bytes received.
async fn read_until_closed<S: AsyncReadExt + AsyncWriteExt + Unpin>(
    s: &mut S,
    ping_every: Option<Duration>,
) -> (Duration, usize) {
    let start = Instant::now();
    let mut chunk = vec![0u8; 8192];
    let mut frames = Vec::new();
    let mut data = 0usize;
    let mut next_ping = ping_every.map(|d| start + d);
    loop {
        assert!(
            start.elapsed() < Duration::from_secs(600),
            "the connection was never closed"
        );
        if let (Some(at), Some(every)) = (next_ping, ping_every)
            && Instant::now() >= at
        {
            s.write_all(&h2_frame(6, 0, 0, b"clientpg")).await.unwrap();
            s.flush().await.unwrap();
            next_ping = Some(at + every);
        }
        let n = match tokio::time::timeout(Duration::from_secs(1), s.read(&mut chunk)).await {
            Err(tokio::time::error::Elapsed { .. }) => continue,
            Ok(Err(_) | Ok(0)) => return (start.elapsed(), data),
            Ok(Ok(n)) => n,
        };
        frames.extend_from_slice(&chunk[..n]);
        while frames.len() >= 9 {
            let len =
                usize::try_from(u32::from_be_bytes([0, frames[0], frames[1], frames[2]])).unwrap();
            if frames.len() < 9 + len {
                break;
            }
            let frame: Vec<u8> = frames.drain(..9 + len).collect();
            if frame[3] == 0 {
                data += len;
            }
            if frame[3] == 6 && frame[4] & 1 == 0 {
                s.write_all(&h2_frame(6, 1, 0, &frame[9..])).await.unwrap();
                s.flush().await.unwrap();
            }
        }
    }
}

/// #704 criterion 1 and 3: a body hyper has finished with (200 KiB, buffered in h2 at once) to a
/// reader whose flow-control window never opens beyond 64 KiB. The rest of it can never go out,
/// so the connection is closed `h2_idle` after the last `DATA` byte that did (a stream that
/// ended is not open), not at once and not for ever, though the peer answers every `PING`.
#[tokio::test(start_paused = true)]
async fn a_tail_that_flow_control_never_lets_out_is_cut_by_the_idle_bound() {
    for tls in [false, true] {
        let svc = Svc::<DuplexStream>::start(
            HttpLimits {
                http2: true,
                ..HttpLimits::default()
            },
            tls,
        );
        let (took, data) = if tls {
            let mut s = svc
                .pki
                .client(&[b"h2"])
                .connect(svc.connect())
                .await
                .unwrap();
            ask_h2(&mut s, "/mid", false).await;
            read_until_closed(&mut s, None).await
        } else {
            let mut s = svc.connect();
            ask_h2(&mut s, "/mid", false).await;
            read_until_closed(&mut s, None).await
        };
        let what = format!("tls {tls}: {took:?}, {data} bytes");
        assert!(data > 0 && data < MID, "{what}");
        assert!(took >= http::H2_IDLE, "{what}");
        assert!(
            took <= http::H2_IDLE + ABORT_GRACE + Duration::from_secs(2),
            "{what}"
        );
        svc.until_open(0, Duration::from_millis(100)).await;
        svc.stop().await;
    }
}

/// #704 criterion 3: a peer with no stream that keeps sending `PING`s (each answered by a `PING`
/// ack written by the server) is still closed `h2_idle` after its last response. Only `DATA`
/// restarts the clock; an ack must not.
#[tokio::test(start_paused = true)]
async fn a_peer_that_only_pings_is_still_idle_closed() {
    let svc = Svc::<DuplexStream>::start(
        HttpLimits {
            http2: true,
            ..HttpLimits::default()
        },
        false,
    );
    let mut s = svc.connect();
    ask_h2(&mut s, "/api/v1/health", true).await;
    let (took, data) = read_until_closed(&mut s, Some(Duration::from_secs(5))).await;
    assert!(data > 0, "the response never came");
    assert!(took >= http::H2_IDLE, "{took:?}");
    assert!(
        took <= http::H2_IDLE + ABORT_GRACE + Duration::from_secs(2),
        "{took:?}"
    );
    svc.until_open(0, Duration::from_millis(100)).await;
    svc.stop().await;
}

/// #704 criterion 4: a reader that reads a little and then stops reading entirely is cut by the
/// write stall (10 s), with the body of 4 MiB far from sent; on h2 plain and over TLS.
#[tokio::test(start_paused = true)]
async fn an_h2_reader_that_stops_reading_is_cut_by_the_write_stall() {
    for tls in [false, true] {
        let svc = Svc::<DuplexStream>::start(
            HttpLimits {
                http2: true,
                ..HttpLimits::default()
            },
            tls,
        );
        let (_secure, _plain);
        let stopped = if tls {
            let mut c = svc
                .pki
                .client(&[b"h2"])
                .connect(svc.connect())
                .await
                .unwrap();
            ask_big(&mut c, true).await;
            read_slowly_for(&mut c, 3).await;
            _secure = c;
            Instant::now()
        } else {
            let mut c = svc.connect();
            ask_big(&mut c, true).await;
            read_slowly_for(&mut c, 3).await;
            _plain = c;
            Instant::now()
        };
        svc.until_open(0, Duration::from_millis(100)).await;
        let took = stopped.elapsed();
        assert!(
            took <= http::WRITE_STALL + ABORT_GRACE + Duration::from_secs(2),
            "tls {tls}: held {took:?} after the reader stopped"
        );
        svc.stop().await;
    }
}

/// Reads 32 KiB a round for `rounds` rounds of 4 s, then returns (the caller stops reading).
async fn read_slowly_for<S: AsyncReadExt + AsyncWriteExt + Unpin>(s: &mut S, rounds: usize) {
    let mut chunk = vec![0u8; 4096];
    for _ in 0..rounds {
        tokio::time::sleep(Duration::from_secs(4)).await;
        let mut got = 0usize;
        while got < 32 * 1024 {
            got += s.read(&mut chunk).await.unwrap();
        }
    }
}

/// #704: the TLS layer queues at most 16 KiB of plaintext (and as much ciphertext) ahead of
/// what the peer has read, so a keep-alive `PING` or any control frame waits behind about 36 KiB
/// of a slow reader's data, not behind the TLS stack's default 64 KiB twice over (which, at 8 KiB/s, is more
/// than the 10 s keep-alive timeout). A client that never reads after the handshake: count what
/// the server's stream accepts before a write stays pending.
#[tokio::test(start_paused = true)]
async fn a_tls_server_stream_queues_a_bounded_amount_ahead_of_a_peer_that_does_not_read() {
    let pki = Pki::new();
    let leaf = pki.leaf();
    let acceptor = ServerTlsConfig::new(
        &ServerIdentity::from_pem(leaf.cert_pem.as_bytes(), leaf.key_pem.as_bytes()).unwrap(),
    )
    .unwrap()
    .acceptor();
    let (client_io, server_io) = tokio::io::duplex(4096);
    let client = pki.client(&[b"h2"]);
    let (server, _client) = tokio::join!(acceptor.accept(server_io), client.connect(client_io));
    let mut server = server.unwrap();
    let chunk = [0u8; 1024];
    let mut accepted = 0usize;
    while let Ok(n) = tokio::time::timeout(Duration::from_millis(50), server.write(&chunk)).await {
        accepted += n.unwrap();
        assert!(accepted < 1 << 20, "never pending");
    }
    assert!(
        accepted <= 40 * 1024,
        "{accepted} bytes queued ahead of a peer that reads nothing"
    );
    assert!(
        accepted >= 16 * 1024,
        "{accepted}: the limit is too small to stream"
    );
}
