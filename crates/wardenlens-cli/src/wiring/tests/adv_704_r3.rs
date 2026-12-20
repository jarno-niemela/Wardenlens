//! Adversary round 3 for #704: the keep-alive judgement now waits for the ack of the server's own
//! `PING` (`watch` parses the peer's frames). Paused clock over in-memory pipes; synthetic
//! certificates. Each peer below reads and parses everything the server writes and reacts to the
//! server's `PING` requests as its `Peer` says; the tests check the ADR 0008 section 4 bounds:
//! a peer that falls silent without the ack is cut 10 s after the later of the `PING` and its
//! last byte, a peer that chatters without the ack ten minutes after the `PING` (the backstop),
//! and a peer that acks is never cut on a quiet open stream.

use std::collections::VecDeque;
use std::io;

use axum::Router;
use axum::body::Body;
use axum::routing::get;
use hyper::Request;
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::io::DuplexStream;
use tokio::time::Instant;
use wardenlens_tls::{ServerIdentity, ServerTlsConfig, TlsAcceptor};

use super::super::tls::tests::Pki;
use super::*;

const HOUR: Duration = Duration::from_secs(3600);
const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
const BIG: usize = 4 * 1024 * 1024;
/// ADR: silent without the ack, cut 10 s after the later of the `PING` and the last byte. A
/// second of slack.
const AFTER_LAST: Duration = Duration::from_secs(11);
/// ADR: the backstop, ten minutes after the unanswered `PING`; a second of slack.
const BACKSTOP: Duration = Duration::from_secs(601);

struct Pipes {
    rx: mpsc::UnboundedReceiver<DuplexStream>,
    acceptor: Option<TlsAcceptor>,
}

impl Accept for Pipes {
    type Stream = DuplexStream;

    async fn accept(&mut self) -> io::Result<DuplexStream> {
        match self.rx.recv().await {
            Some(s) => Ok(s),
            None => std::future::pending().await,
        }
    }

    fn acceptor(&self) -> Option<TlsAcceptor> {
        self.acceptor.clone()
    }
}

struct Svc {
    feed: mpsc::UnboundedSender<DuplexStream>,
    stats: ConnectionStats,
    stop: CancelToken,
    task: JoinHandle<()>,
}

impl Svc {
    fn start(pki: Option<&Pki>, limits: HttpLimits) -> Self {
        let acceptor = pki.map(|pki| {
            let leaf = pki.leaf();
            ServerTlsConfig::new(
                &ServerIdentity::from_pem(leaf.cert_pem.as_bytes(), leaf.key_pem.as_bytes())
                    .unwrap(),
            )
            .unwrap()
            .acceptor()
        });
        let router = Router::new()
            .route(
                "/hang",
                get(|| async { std::future::pending::<&'static str>().await }),
            )
            .route("/big", get(|| async { vec![7u8; BIG] }));
        let (feed, rx) = mpsc::unbounded_channel();
        let stats = ConnectionStats::default();
        let stop = CancelToken::new();
        let task = tokio::spawn(http::serve(
            Pipes { rx, acceptor },
            router,
            limits,
            stats.clone(),
            stop.clone(),
        ));
        Self {
            feed,
            stats,
            stop,
            task,
        }
    }

    fn connect(&self, pipe: usize) -> DuplexStream {
        let (c, s) = tokio::io::duplex(pipe);
        self.feed.send(s).unwrap();
        c
    }

    async fn stop(self) {
        self.stop.cancel();
        tokio::time::timeout(HOUR, self.task)
            .await
            .expect("serve never returned")
            .unwrap();
    }
}

fn h2_limits() -> HttpLimits {
    HttpLimits {
        http2: true,
        ..HttpLimits::default()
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

fn get_headers(stream: u32, path: &str) -> Vec<u8> {
    let mut block = vec![0x82, 0x86, 0x04, u8::try_from(path.len()).unwrap()];
    block.extend_from_slice(path.as_bytes());
    block.extend_from_slice(&[0x01, 4]);
    block.extend_from_slice(b"test");
    h2_frame(1, 0x5, stream, &block)
}

/// Preface, SETTINGS (none changed), the ack of the server's, `GET path` on stream 1.
fn hello(path: &str) -> Vec<u8> {
    let mut v = PREFACE.to_vec();
    v.extend(h2_frame(4, 0, 0, &[]));
    v.extend(h2_frame(4, 1, 0, &[]));
    v.extend(get_headers(1, path));
    v
}

fn ack(payload: &[u8]) -> Vec<u8> {
    h2_frame(6, 1, 0, payload)
}

fn window_update(stream: u32, n: u32) -> Vec<u8> {
    h2_frame(8, 0, stream, &n.to_be_bytes())
}

/// How a raw peer reacts on a quiet open stream (`GET /hang`).
#[derive(Clone, Copy, Debug)]
enum Peer {
    /// Acks every `PING` at once: alive, never cut.
    Honest,
    /// Acks every `PING` one byte a second (17 s per ack): alive, never cut.
    AcksByteByByte,
    /// Acks every `PING` in one write together with a `WINDOW_UPDATE` before it and a `PING` of
    /// its own after it: alive, never cut.
    AcksCoalesced,
    /// Answers the first `PING` with an ack of another payload, then silence.
    WrongPayloadAck,
    /// Echoes the first `PING` back as a request (no `ACK` flag), then silence (the server
    /// writes a `PONG`).
    EchoAsRequest,
    /// Sends an ack of the well-known keep-alive payload before any `PING`, then silence.
    PreemptiveAck,
    /// Acks the first `PING`, then never again, and sends a `WINDOW_UPDATE` every 5 s.
    AckOnceThenChatter,
    /// Never acks; sends a `PING` of its own every 9 s.
    OwnPingsEvery9s,
    /// Answers each `PING` with an ack of 9 bytes (the right payload plus one): malformed.
    LongAck,
    /// Answers each `PING` with an ack of 7 bytes (the payload's first seven): malformed.
    ShortAck,
}

#[derive(Debug, Default)]
struct Seen {
    /// Times (from the hello) of the server's `PING` requests.
    pings: Vec<Duration>,
    /// When the peer last wrote.
    last_byte: Duration,
    /// When the server ended the connection; `None` if it was still open at the horizon.
    closed: Option<Duration>,
}

#[expect(
    clippy::too_many_lines,
    reason = "one scripted peer loop; splitting it would scatter its state"
)]
async fn drive<S: AsyncReadExt + AsyncWriteExt + Unpin>(
    s: &mut S,
    peer: Peer,
    horizon: Duration,
) -> Seen {
    let t0 = Instant::now();
    let mut out: VecDeque<(Instant, Vec<u8>)> = VecDeque::new();
    out.push_back((t0, hello("/hang")));
    if let Peer::PreemptiveAck = peer {
        out.push_back((
            t0 + Duration::from_secs(1),
            ack(&[0x3b, 0x7c, 0xdb, 0x7a, 0x0b, 0x87, 0x16, 0xb4]),
        ));
    }
    let mut seen = Seen::default();
    let mut buf: Vec<u8> = Vec::new();
    let mut b = [0u8; 4096];
    let mut next_tick = t0 + Duration::from_secs(5);
    let end = t0 + horizon;
    loop {
        if Instant::now() >= end {
            return seen;
        }
        let wake = out
            .front()
            .map_or(next_tick, |(at, _)| (*at).min(next_tick))
            .min(end);
        tokio::select! {
            () = tokio::time::sleep_until(wake) => {
                let now = Instant::now();
                while out.front().is_some_and(|(at, _)| *at <= now) {
                    let (_, bytes) = out.pop_front().unwrap();
                    if s.write_all(&bytes).await.is_ok() && s.flush().await.is_ok() {
                        seen.last_byte = now - t0;
                    }
                }
                if now >= next_tick {
                    match peer {
                        Peer::AckOnceThenChatter if !seen.pings.is_empty() => {
                            out.push_back((now, window_update(0, 1)));
                        }
                        Peer::OwnPingsEvery9s => out.push_back((now, h2_frame(6, 0, 0, &[9; 8]))),
                        _ => {}
                    }
                    next_tick = now
                        + if let Peer::OwnPingsEvery9s = peer {
                            Duration::from_secs(9)
                        } else {
                            Duration::from_secs(5)
                        };
                }
            }
            r = s.read(&mut b) => {
                match r {
                    Ok(0) | Err(_) => {
                        seen.closed = Some(t0.elapsed());
                        return seen;
                    }
                    Ok(n) => buf.extend_from_slice(&b[..n]),
                }
                let now = Instant::now();
                while buf.len() >= 9 {
                    let len =
                        usize::try_from(u32::from_be_bytes([0, buf[0], buf[1], buf[2]])).unwrap();
                    if buf.len() < 9 + len {
                        break;
                    }
                    let frame: Vec<u8> = buf.drain(..9 + len).collect();
                    if frame[3] != 6 || frame[4] & 1 != 0 {
                        continue;
                    }
                    let payload = frame[9..].to_vec();
                    let first = seen.pings.is_empty();
                    seen.pings.push(now - t0);
                    match peer {
                        Peer::Honest => out.push_back((now, ack(&payload))),
                        Peer::AcksByteByByte => {
                            for (i, byte) in ack(&payload).into_iter().enumerate() {
                                let at = now + Duration::from_secs(u64::try_from(i).unwrap());
                                out.push_back((at, vec![byte]));
                            }
                        }
                        Peer::AcksCoalesced => {
                            let mut v = window_update(0, 1);
                            v.extend(ack(&payload));
                            v.extend(h2_frame(6, 0, 0, &[1; 8]));
                            out.push_back((now, v));
                        }
                        Peer::WrongPayloadAck if first => {
                            let mut p = payload.clone();
                            p[0] ^= 0xff;
                            out.push_back((now, ack(&p)));
                        }
                        Peer::EchoAsRequest if first => {
                            out.push_back((now, h2_frame(6, 0, 0, &payload)));
                        }
                        Peer::AckOnceThenChatter if first => out.push_back((now, ack(&payload))),
                        Peer::LongAck => {
                            let mut p = payload.clone();
                            p.push(0);
                            out.push_back((now, ack(&p)));
                        }
                        Peer::ShortAck => out.push_back((now, ack(&payload[..7]))),
                        _ => {}
                    }
                }
            }
        }
    }
}

async fn run(tls: bool, peer: Peer, horizon: Duration) -> (Seen, usize) {
    let pki = Pki::new();
    let svc = Svc::start(tls.then_some(&pki), h2_limits());
    let c = svc.connect(64 * 1024);
    let seen = if tls {
        let mut c = pki.client(&[b"h2"]).connect(c).await.unwrap();
        drive(&mut c, peer, horizon).await
    } else {
        let mut c = c;
        drive(&mut c, peer, horizon).await
    };
    let open = svc.stats.open();
    svc.stop().await;
    (seen, open)
}

/// A peer that acks, however it frames the ack, is never cut on a quiet open stream: two hours.
#[tokio::test(start_paused = true)]
async fn a_peer_that_acks_every_ping_is_kept_on_a_quiet_stream() {
    for peer in [Peer::Honest, Peer::AcksByteByByte, Peer::AcksCoalesced] {
        for tls in [false, true] {
            let (seen, open) = run(tls, peer, HOUR * 2).await;
            assert_eq!(
                seen.closed, None,
                "{peer:?} tls {tls}: cut, pings at {:?}",
                seen.pings
            );
            assert_eq!(open, 1, "{peer:?} tls {tls}");
            // A PING 20 s after each ack (37 s apart byte by byte): the keep-alive ran all along.
            assert!(seen.pings.len() > 150, "{peer:?} tls {tls}: {seen:?}");
        }
    }
}

/// Bytes that are not the ack of the server's `PING` do not answer it: the peer is cut 10 s after
/// the later of the `PING` and its last byte.
#[tokio::test(start_paused = true)]
async fn bytes_that_are_not_the_ack_do_not_answer_the_ping() {
    for peer in [
        Peer::WrongPayloadAck,
        Peer::EchoAsRequest,
        Peer::PreemptiveAck,
    ] {
        for tls in [false, true] {
            let (seen, _) = run(tls, peer, HOUR).await;
            let closed = seen
                .closed
                .unwrap_or_else(|| panic!("{peer:?} tls {tls}: held an hour: {seen:?}"));
            let first = *seen.pings.first().expect("no PING");
            assert_eq!(seen.pings.len(), 1, "{peer:?} tls {tls}: {seen:?}");
            let from = first.max(seen.last_byte);
            assert!(
                closed <= from + AFTER_LAST,
                "{peer:?} tls {tls}: closed at {closed:?}, PING at {first:?}, last byte at {:?}",
                seen.last_byte
            );
        }
    }
}

/// A peer that keeps sending without the ack is held to the backstop, ten minutes after the
/// unanswered `PING`, and not beyond.
#[tokio::test(start_paused = true)]
async fn a_chattering_peer_without_the_ack_is_cut_by_the_backstop() {
    for peer in [Peer::AckOnceThenChatter, Peer::OwnPingsEvery9s] {
        for tls in [false, true] {
            let (seen, _) = run(tls, peer, HOUR).await;
            let closed = seen
                .closed
                .unwrap_or_else(|| panic!("{peer:?} tls {tls}: held an hour: {seen:?}"));
            let unanswered = *seen.pings.last().expect("no PING");
            assert!(
                closed <= unanswered + BACKSTOP,
                "{peer:?} tls {tls}: closed at {closed:?}, PINGs at {:?}",
                seen.pings
            );
            assert!(
                closed + Duration::from_secs(1) >= unanswered + Duration::from_secs(600),
                "{peer:?} tls {tls}: closed early at {closed:?}, PINGs at {:?}",
                seen.pings
            );
        }
    }
}

/// A malformed ack (length other than 8) is h2's connection error: closed at once, not held.
#[tokio::test(start_paused = true)]
async fn a_malformed_ack_ends_the_connection_promptly() {
    for peer in [Peer::LongAck, Peer::ShortAck] {
        for tls in [false, true] {
            let (seen, _) = run(tls, peer, HOUR).await;
            let closed = seen
                .closed
                .unwrap_or_else(|| panic!("{peer:?} tls {tls}: held an hour: {seen:?}"));
            let first = *seen.pings.first().expect("no PING");
            assert!(closed <= first + AFTER_LAST, "{peer:?} tls {tls}: {seen:?}");
        }
    }
}

/// A real hyper HTTP/2 client (its `h2` acks `PING`s as it reads) on a quiet open stream, on the
/// prior-knowledge listener and over TLS with ALPN `h2`: kept for two hours.
#[tokio::test(start_paused = true)]
async fn a_hyper_client_waiting_on_a_quiet_stream_is_kept_for_hours() {
    for tls in [false, true] {
        let pki = Pki::new();
        let svc = Svc::start(tls.then_some(&pki), h2_limits());
        let c = svc.connect(64 * 1024);
        let (mut send, conn) = if tls {
            let t = pki.client(&[b"h2"]).connect(c).await.unwrap();
            let (send, conn) =
                hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(t))
                    .await
                    .unwrap();
            (send, tokio::spawn(async move { conn.await.is_ok() }))
        } else {
            let (send, conn) =
                hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(c))
                    .await
                    .unwrap();
            (send, tokio::spawn(async move { conn.await.is_ok() }))
        };
        let health = send.send_request(Request::get("/hang").body(Body::empty()).unwrap());
        let r = tokio::time::timeout(HOUR * 2, health).await;
        assert!(r.is_err(), "tls {tls}: the quiet request ended: {r:?}");
        assert_eq!(svc.stats.open(), 1, "tls {tls}: connection cut");
        assert!(!conn.is_finished(), "tls {tls}: client connection ended");
        conn.abort();
        drop(send);
        svc.stop().await;
    }
}

/// When the server closed a flow-controlled reader, and how much body it had read by then.
#[derive(Debug)]
struct Cut {
    at: Duration,
    data: usize,
}

/// A steady reader of a large body whose client grants stream and connection window 32 KiB at a
/// time (h2's default 64 KiB windows, a `WINDOW_UPDATE` once half is consumed) reads `rate`
/// bytes a second through a pipe that holds the whole window. Mid-body, the server is blocked by
/// flow control, not by the socket, so no write progresses while the reader works through the
/// buffered window; its `PING` waits behind it. Returns `Err` with the close time and the body
/// bytes read when the server closed it before `horizon`.
async fn flow_controlled_reader(
    window: u32,
    pipe: usize,
    rate: usize,
    horizon: Duration,
) -> Result<usize, Cut> {
    let svc = Svc::start(
        None,
        HttpLimits {
            h2_idle: HOUR,
            ..h2_limits()
        },
    );
    let mut s = svc.connect(pipe);
    let mut hello = PREFACE.to_vec();
    let mut settings = vec![0, 4];
    settings.extend_from_slice(&window.to_be_bytes());
    hello.extend(h2_frame(4, 0, 0, &settings));
    if window > 65_535 {
        hello.extend(window_update(0, window - 65_535));
    }
    hello.extend(h2_frame(4, 1, 0, &[]));
    hello.extend(get_headers(1, "/big"));
    s.write_all(&hello).await.unwrap();
    let t0 = Instant::now();
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; rate];
    let (mut data, mut ungranted) = (0usize, 0usize);
    let mut verdict = Ok(0);
    while t0.elapsed() < horizon {
        tokio::time::sleep(Duration::from_secs(1)).await;
        // `rate` bytes a second, no more.
        let n = match tokio::time::timeout(Duration::from_millis(1), s.read(&mut chunk)).await {
            Err(_) => 0,
            Ok(Ok(0) | Err(_)) => break,
            Ok(Ok(n)) => n,
        };
        buf.extend_from_slice(&chunk[..n]);
        while buf.len() >= 9 {
            let len = usize::try_from(u32::from_be_bytes([0, buf[0], buf[1], buf[2]])).unwrap();
            if buf.len() < 9 + len {
                break;
            }
            let frame: Vec<u8> = buf.drain(..9 + len).collect();
            match (frame[3], frame[4] & 1) {
                (0, _) => {
                    data += len;
                    ungranted += len;
                }
                (6, 0) => {
                    let _ = s.write_all(&ack(&frame[9..])).await;
                }
                _ => {}
            }
        }
        if ungranted >= usize::try_from(window / 2).unwrap() {
            let g = u32::try_from(ungranted).unwrap();
            let mut v = window_update(0, g);
            v.extend(window_update(1, g));
            let _ = s.write_all(&v).await;
            ungranted = 0;
        }
        if svc.stats.open() != 1 {
            verdict = Err(Cut {
                at: t0.elapsed(),
                data,
            });
            break;
        }
        verdict = Ok(data);
    }
    drop(s);
    svc.stop().await;
    verdict
}

/// ADR 0008 section 4 names this residual (#737): a steady reader cut in the middle of a body.
/// A reader whose socket buffering holds its whole flow-control window, and that grants window
/// once half is consumed, is cut by the keep-alive (`PING` + 10 s, last `DATA` write + 30 s)
/// when half its window is more than about 30 s of its rate: 1 KiB/s behind a 64 KiB window,
/// 16 KiB/s behind 1 MiB. The h2 idle bound is an hour here and plays no part. The test pins the
/// documented cut, so a change of behaviour (better or worse) has to touch the ADR too.
#[tokio::test(start_paused = true)]
async fn a_steady_flow_controlled_reader_is_cut_mid_body_the_documented_residual() {
    for (window, pipe, rate) in [(65_535, 256 * 1024, 1024), (1 << 20, 2 << 20, 16 * 1024)] {
        let verdict = flow_controlled_reader(window, pipe, rate, Duration::from_secs(150)).await;
        let Err(cut) = verdict else {
            panic!("window {window}, rate {rate}: the documented residual no longer holds");
        };
        // Cut mid-body by the keep-alive (last `DATA` write + 30 s, or `PING` 20 s + 10 s), on
        // the paused clock: not at once, not at the horizon.
        assert!(
            cut.at >= Duration::from_secs(25) && cut.at <= Duration::from_secs(45),
            "window {window}, rate {rate}: cut at {:?}, expected about 25-45 s",
            cut.at
        );
        assert!(cut.data > 0, "window {window}, rate {rate}: {cut:?}");
    }
}

/// The control: half the window within 30 s of the reader's rate, kept mid-body.
#[tokio::test(start_paused = true)]
async fn a_flow_controlled_reader_granting_within_30_s_is_kept_mid_body() {
    for (window, pipe, rate) in [(65_535, 256 * 1024, 2048), (1 << 20, 2 << 20, 20 * 1024)] {
        let read = flow_controlled_reader(window, pipe, rate, Duration::from_secs(150))
            .await
            .unwrap();
        assert!(read > 2 * usize::try_from(window).unwrap(), "{read}");
    }
}
