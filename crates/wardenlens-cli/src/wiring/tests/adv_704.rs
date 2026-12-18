//! Adversary round 1 for #704: the h2 idle bound against the tail of a body (`watch`). Paused
//! clock over in-memory pipes; a pipe's capacity stands in for the kernel socket buffers (the
//! server's send buffer plus the peer's receive buffer) that sit below h2 on a real TCP
//! connection.

use std::io;

use axum::Router;
use axum::routing::get;
use tokio::io::{AsyncRead, AsyncWrite, DuplexStream};
use tokio::time::Instant;

use super::*;
use http::ABORT_GRACE;

const HOUR: Duration = Duration::from_secs(3600);
const BIG: usize = 4 * 1024 * 1024;
const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

fn pattern() -> Vec<u8> {
    (0..BIG)
        .map(|i| u8::try_from(i % 251).unwrap() ^ u8::try_from((i / 251) % 256).unwrap())
        .collect()
}

fn router() -> Router {
    Router::new()
        .route("/api/v1/health", get(|| async { "ok" }))
        .route("/big", get(|| async { pattern() }))
        .route(
            "/late",
            get(|| async {
                // Nothing for 15 s, then the whole body at once.
                tokio::time::sleep(Duration::from_secs(15)).await;
                vec![5u8; 100 * 1024]
            }),
        )
}

struct Pipes {
    rx: mpsc::UnboundedReceiver<DuplexStream>,
}

impl Accept for Pipes {
    type Stream = DuplexStream;

    async fn accept(&mut self) -> io::Result<DuplexStream> {
        match self.rx.recv().await {
            Some(s) => Ok(s),
            None => std::future::pending().await,
        }
    }
}

struct Svc {
    feed: mpsc::UnboundedSender<DuplexStream>,
    stats: ConnectionStats,
    stop: CancelToken,
    task: JoinHandle<()>,
}

impl Svc {
    fn start() -> Self {
        Self::with(HttpLimits {
            http2: true,
            ..HttpLimits::default()
        })
    }

    fn with(limits: HttpLimits) -> Self {
        let (feed, rx) = mpsc::unbounded_channel();
        let stats = ConnectionStats::default();
        let stop = CancelToken::new();
        let task = tokio::spawn(http::serve(
            Pipes { rx },
            router(),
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
        let (client, server) = tokio::io::duplex(pipe);
        self.feed.send(server).unwrap();
        client
    }

    async fn until_open(&self, open: usize) {
        tokio::time::timeout(HOUR * 2, async {
            while self.stats.open() != open {
                tokio::time::sleep(Duration::from_millis(100)).await;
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

/// Client preface with `SETTINGS_INITIAL_WINDOW_SIZE = window` and the connection window opened
/// all the way, then `GET path` on stream 1.
async fn hello<S: AsyncWrite + Unpin>(s: &mut S, path: &str, window: u32) {
    let mut out = PREFACE.to_vec();
    let mut settings = vec![0, 4];
    settings.extend_from_slice(&window.to_be_bytes());
    out.extend(h2_frame(4, 0, 0, &settings));
    out.extend(h2_frame(8, 0, 0, &(0x7fff_ffffu32 - 65_535).to_be_bytes()));
    out.extend(get_headers(1, path));
    s.write_all(&out).await.unwrap();
    s.flush().await.unwrap();
}

/// A frame parser over what the client reads; answers the server's `PING`s.
#[derive(Default)]
struct Reader {
    frames: Vec<u8>,
    data: usize,
    end_stream: bool,
}

impl Reader {
    async fn take<S: AsyncWrite + Unpin>(&mut self, s: &mut S, bytes: &[u8]) {
        self.frames.extend_from_slice(bytes);
        while self.frames.len() >= 9 {
            let f = &self.frames;
            let len = usize::try_from(u32::from_be_bytes([0, f[0], f[1], f[2]])).unwrap();
            if f.len() < 9 + len {
                break;
            }
            let frame: Vec<u8> = self.frames.drain(..9 + len).collect();
            if frame[3] == 0 {
                self.data += len;
                if frame[4] & 1 == 1 {
                    self.end_stream = true;
                }
            }
            if frame[3] == 6 && frame[4] & 1 == 0 {
                // The server may be gone: a failed ack is the caller's to notice.
                let _ = s.write_all(&h2_frame(6, 1, 0, &frame[9..])).await;
            }
        }
    }
}

/// Reads whatever is there within `within`; `None` at EOF or error.
async fn read_some<S: AsyncRead + Unpin>(
    s: &mut S,
    buf: &mut [u8],
    within: Duration,
) -> Option<usize> {
    match tokio::time::timeout(within, s.read(buf)).await {
        Err(_) => Some(0),
        Ok(Ok(0) | Err(_)) => None,
        Ok(Ok(n)) => Some(n),
    }
}

/// #704 at the next layer down: on a real connection the socket accepts the tail of a body into
/// the kernel's buffers (the server's send buffer, the peer's receive buffer), so h2's last
/// `DATA` write happens while that much is still unread. A steady reader of 8 KiB/s (the rate
/// of the kept #704 test) behind the socket buffering of the tests below (16 to 128 KiB) must
/// not see the connection closed (and, on TCP, its WINDOW_UPDATE/PING-ack answered by a reset
/// that discards the rest) before it has the body.
/// Reads `/big` at 32 KiB every 4 s (8 KiB/s, the kept #704 test's rate) through a pipe of
/// `pipe` bytes; returns `Err` naming when the server closed it before the body was read.
async fn steady_reader(limits: HttpLimits, pipe: usize) -> Result<(), String> {
    let svc = Svc::with(limits);
    let mut s = svc.connect(pipe);
    hello(&mut s, "/big", 0x7fff_ffff).await;
    let mut reader = Reader::default();
    let mut chunk = vec![0u8; 4096];
    let start = Instant::now();
    let mut round = 0usize;
    let mut verdict = Ok(());
    while !reader.end_stream {
        tokio::time::sleep(Duration::from_secs(4)).await;
        let mut this_round = 0usize;
        while this_round < 32 * 1024 && !reader.end_stream {
            let Some(n) = read_some(&mut s, &mut chunk, Duration::from_secs(1)).await else {
                break;
            };
            if n == 0 {
                break;
            }
            this_round += n;
            reader.take(&mut s, &chunk[..n]).await;
        }
        if svc.stats.open() != 1 {
            verdict = Err(format!(
                "pipe {pipe}: closed by {:?} (round {round}) with {} of {BIG} body bytes read",
                start.elapsed(),
                reader.data
            ));
            break;
        }
        round += 1;
        assert!(round < 1000, "never finished");
    }
    drop(s);
    svc.until_open(0).await;
    svc.stop().await;
    verdict
}

fn h2_limits() -> HttpLimits {
    HttpLimits {
        http2: true,
        ..HttpLimits::default()
    }
}

/// #704 on a real socket: the kernel buffers (server send buffer plus the peer's receive buffer,
/// 128 KiB is about Linux's default `tcp_rmem` alone) sit below h2 like the 400 KiB h2 buffer
/// did. A steady 8 KiB/s reader must get the whole body on plain h2.
#[tokio::test(start_paused = true)]
async fn a_steady_reader_is_not_cut_behind_128_kib_of_socket_buffering() {
    steady_reader(h2_limits(), 128 * 1024).await.unwrap();
}

/// The same with the h2 idle bound out of the way (an hour), so that only the keep-alive can cut:
/// the `PING` (20 s interval, 10 s timeout) waits behind the buffered body, as it did behind the
/// TLS buffer before `set_buffer_limit`. Round 1 failed here from 96 KiB of buffering (the
/// buffered bytes exceeding 10 s of the reader's rate); the 16, 64 and 128 KiB pipes must all
/// deliver the whole body.
#[tokio::test(start_paused = true)]
async fn a_steady_reader_behind_128_kib_is_not_cut_by_the_keep_alive_either() {
    let limits = HttpLimits {
        h2_idle: HOUR,
        ..h2_limits()
    };
    steady_reader(limits, 16 * 1024).await.unwrap();
    steady_reader(limits, 64 * 1024).await.unwrap();
    steady_reader(limits, 128 * 1024).await.unwrap();
}

/// The end of a body (#704 r3): the whole 100 KiB body is written at 15 s into a 128 KiB pipe,
/// the keep-alive `PING` at 20 s lands behind it, and the reader (4 KiB/s, from 15 s) reaches
/// the `PING` only at about 40 s. h2 has nothing left to write, the reader sends nothing, and
/// the `PING` is 20 s old at 40 s: judged by `PING` + 10 s it is cut at 30 s mid-body. Judged
/// against `h2_idle` after the last `DATA` write (15 + 30 s) the reader has the whole body.
#[tokio::test(start_paused = true)]
async fn a_steady_reader_is_not_cut_by_a_ping_queued_behind_the_end_of_the_body() {
    let svc = Svc::start();
    let mut s = svc.connect(128 * 1024);
    hello(&mut s, "/late", 0x7fff_ffff).await;
    let mut reader = Reader::default();
    let mut chunk = vec![0u8; 4096];
    let start = Instant::now();
    tokio::time::sleep(Duration::from_secs(15)).await;
    while !reader.end_stream {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let Some(n) = read_some(&mut s, &mut chunk, Duration::from_millis(10)).await else {
            break;
        };
        reader.take(&mut s, &chunk[..n.min(4096)]).await;
        // A closed pipe still lets the client drain what was written: the server's side is the
        // witness.
        assert_eq!(
            svc.stats.open(),
            1,
            "closed by {:?} with {} of {} body bytes read",
            start.elapsed(),
            reader.data,
            100 * 1024
        );
        assert!(start.elapsed() < Duration::from_secs(600), "never finished");
    }
    assert!(
        reader.end_stream,
        "cut after {:?} with {} of {} body bytes read",
        start.elapsed(),
        reader.data,
        100 * 1024
    );
    assert_eq!(reader.data, 100 * 1024);
    drop(s);
    svc.until_open(0).await;
    svc.stop().await;
}

/// The bound on a window drip: the peer grants one byte of stream window at a time after the
/// body ended (hyper dropped it into h2's buffer), each just inside the idle bound. Each grant
/// lets one `DATA` byte out and restarts the clock, so the hold is about one `h2_idle` per body
/// byte, then one more: here the 2-byte `"ok"` holds it ~25 + 25 + 30 s, not for ever.
#[tokio::test(start_paused = true)]
async fn a_one_byte_window_drip_holds_one_idle_bound_per_tail_byte_and_no_more() {
    let svc = Svc::start();
    let mut s = svc.connect(64 * 1024);
    hello(&mut s, "/api/v1/health", 0).await;
    let start = Instant::now();
    let mut reader = Reader::default();
    let mut chunk = vec![0u8; 4096];
    let mut drips = 0;
    loop {
        let Some(n) = read_some(&mut s, &mut chunk, Duration::from_secs(1)).await else {
            break;
        };
        reader.take(&mut s, &chunk[..n]).await;
        let due = Duration::from_secs(25) * (drips + 1);
        if drips < 2 && start.elapsed() >= due {
            let _ = s.write_all(&h2_frame(8, 0, 1, &1u32.to_be_bytes())).await;
            drips += 1;
        }
        assert!(start.elapsed() < Duration::from_secs(600), "held for ever");
    }
    let took = start.elapsed();
    assert_eq!(reader.data, 2, "{took:?}");
    assert!(took >= Duration::from_secs(50) + http::H2_IDLE, "{took:?}");
    assert!(
        took <= Duration::from_secs(50) + http::H2_IDLE + ABORT_GRACE + Duration::from_secs(3),
        "{took:?}"
    );
    svc.until_open(0).await;
    svc.stop().await;
}

/// Baseline for grading the drip: without any response tail at all, a peer that sends a cheap
/// request every 25 s already keeps an h2 connection for as long as it likes (each request is
/// an open stream). The drip adds no new capability over this.
#[tokio::test(start_paused = true)]
async fn a_request_every_25_s_keeps_an_h2_connection_indefinitely() {
    let svc = Svc::start();
    let mut s = svc.connect(64 * 1024);
    hello(&mut s, "/api/v1/health", 65_535).await;
    let mut reader = Reader::default();
    let mut chunk = vec![0u8; 4096];
    let mut next = 3u32;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(600) {
        let at = Instant::now();
        while at.elapsed() < Duration::from_secs(25) {
            let n = read_some(&mut s, &mut chunk, Duration::from_secs(1))
                .await
                .expect("closed while requests kept coming");
            reader.take(&mut s, &chunk[..n]).await;
        }
        s.write_all(&get_headers(next, "/api/v1/health"))
            .await
            .unwrap();
        next += 2;
    }
    assert_eq!(svc.stats.open(), 1);
    drop(s);
    svc.until_open(0).await;
    svc.stop().await;
}

/// Only `DATA` restarts the clock: a peer with no stream that keeps provoking server writes
/// with `SETTINGS` (acked), connection `WINDOW_UPDATE`s, `PRIORITY` and `PING`s is still closed
/// `h2_idle` after its response.
#[tokio::test(start_paused = true)]
async fn control_frame_chatter_with_no_stream_is_still_idle_closed() {
    let svc = Svc::start();
    let mut s = svc.connect(64 * 1024);
    let mut out = PREFACE.to_vec();
    out.extend(h2_frame(4, 0, 0, &[]));
    out.extend(get_headers(1, "/api/v1/health"));
    s.write_all(&out).await.unwrap();
    let start = Instant::now();
    let mut reader = Reader::default();
    let mut chunk = vec![0u8; 4096];
    let mut tick = 0u32;
    loop {
        let Some(n) = read_some(&mut s, &mut chunk, Duration::from_secs(1)).await else {
            break;
        };
        reader.take(&mut s, &chunk[..n]).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        tick += 1;
        let mut chatter = h2_frame(4, 0, 0, &[0, 4, 0, 1, 0, 0]);
        chatter.extend(h2_frame(8, 0, 0, &1u32.to_be_bytes()));
        chatter.extend(h2_frame(2, 0, 7, &[0, 0, 0, 0, 16]));
        chatter.extend(h2_frame(6, 0, 0, &tick.to_be_bytes().repeat(2)));
        if s.write_all(&chatter).await.is_err() {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(600), "held for ever");
    }
    let took = start.elapsed();
    assert_eq!(reader.data, 2);
    assert!(took >= http::H2_IDLE, "{took:?}");
    assert!(
        took <= http::H2_IDLE + ABORT_GRACE + Duration::from_secs(3),
        "{took:?}"
    );
    svc.until_open(0).await;
    svc.stop().await;
}

/// The watcher is on for every connection of the plain auto listener (`Alpn::Unspecified`),
/// HTTP/1 ones too: their bytes pass unchanged, and an h1 keep-alive connection is not
/// affected by its frame parsing of HTTP/1 text.
#[tokio::test(start_paused = true)]
async fn an_h1_response_on_the_auto_listener_passes_byte_exact() {
    let svc = Svc::start();
    let mut s = svc.connect(64 * 1024);
    s.write_all(b"GET /big HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .unwrap();
    let mut got = Vec::new();
    let mut chunk = vec![0u8; 65536];
    let want = pattern();
    loop {
        let n = s.read(&mut chunk).await.unwrap();
        assert!(n > 0, "EOF after {} bytes", got.len());
        got.extend_from_slice(&chunk[..n]);
        if let Some(p) = got.windows(4).position(|w| w == b"\r\n\r\n")
            && got.len() >= p + 4 + BIG
        {
            assert_eq!(&got[p + 4..], &want[..], "the body changed");
            break;
        }
    }
    drop(s);
    svc.until_open(0).await;
    svc.stop().await;
}
