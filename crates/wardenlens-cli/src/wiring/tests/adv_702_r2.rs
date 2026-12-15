//! Adversary round 2 for #702: the h2-only builder after ALPN `h2` copies ADR 0008 section 4 by
//! hand; the SETTINGS test reads four of its values. This reads the keep-alive pair (and the
//! timer it needs), which SETTINGS does not carry: a peer with a stream open that stops answering
//! is pinged at 20 s and closed 10 s later, over TLS as on the plain listener. Paused clock over
//! in-memory pipes; synthetic certificates only.

use std::io;

use axum::Router;
use axum::routing::get;
use tokio::io::DuplexStream;
use tokio::time::Instant;
use wardenlens_tls::{ServerIdentity, ServerTlsConfig, TlsAcceptor};

use super::super::tls::tests::Pki;
use super::*;
use http::{H2_KEEP_ALIVE_INTERVAL, H2_KEEP_ALIVE_TIMEOUT};

const HOUR: Duration = Duration::from_secs(3600);
const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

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

fn h2_frame(ty: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let len = u32::try_from(payload.len()).unwrap();
    let mut f = len.to_be_bytes()[1..].to_vec();
    f.push(ty);
    f.push(flags);
    f.extend_from_slice(&stream.to_be_bytes());
    f.extend_from_slice(payload);
    f
}

/// Preface, empty SETTINGS, its ACK, and `GET /hang` on stream 1 (a handler that never answers, so
/// the stream stays open and the h2 idle bound does not apply).
fn hello() -> Vec<u8> {
    let mut v = PREFACE.to_vec();
    v.extend(h2_frame(4, 0, 0, &[]));
    v.extend(h2_frame(4, 1, 0, &[]));
    let mut block = vec![0x82, 0x86, 0x04, 5];
    block.extend_from_slice(b"/hang");
    block.extend_from_slice(&[0x01, 4]);
    block.extend_from_slice(b"test");
    v.extend(h2_frame(1, 0x5, 1, &block));
    v
}

/// Reads frames, answering nothing: (when the first PING came, when the connection ended).
async fn ping_then_close<S: AsyncReadExt + AsyncWriteExt + Unpin>(
    s: &mut S,
) -> (Option<Duration>, Duration) {
    s.write_all(&hello()).await.unwrap();
    s.flush().await.unwrap();
    let from = Instant::now();
    let mut ping = None;
    tokio::time::timeout(HOUR, async {
        loop {
            let mut head = [0u8; 9];
            if s.read_exact(&mut head).await.is_err() {
                break;
            }
            let len = usize::try_from(u32::from_be_bytes([0, head[0], head[1], head[2]])).unwrap();
            let mut payload = vec![0u8; len];
            if s.read_exact(&mut payload).await.is_err() {
                break;
            }
            if head[3] == 6 && head[4] & 1 == 0 && ping.is_none() {
                ping = Some(from.elapsed());
            }
        }
    })
    .await
    .expect("the connection was never closed");
    (ping, from.elapsed())
}

fn start(
    tls: Option<&Pki>,
) -> (
    mpsc::UnboundedSender<DuplexStream>,
    CancelToken,
    JoinHandle<()>,
) {
    let acceptor = tls.map(|pki| {
        let leaf = pki.leaf();
        ServerTlsConfig::new(
            &ServerIdentity::from_pem(leaf.cert_pem.as_bytes(), leaf.key_pem.as_bytes()).unwrap(),
        )
        .unwrap()
        .acceptor()
    });
    let router = Router::new().route(
        "/hang",
        get(|| async { std::future::pending::<&'static str>().await }),
    );
    let (feed, rx) = mpsc::unbounded_channel();
    let stop = CancelToken::new();
    let task = tokio::spawn(http::serve(
        Pipes { rx, acceptor },
        router,
        HttpLimits {
            http2: true,
            ..HttpLimits::default()
        },
        ConnectionStats::default(),
        stop.clone(),
    ));
    (feed, stop, task)
}

fn assert_keep_alive(what: &str, (ping, end): (Option<Duration>, Duration)) {
    let ping = ping.unwrap_or_else(|| panic!("{what}: no PING from the server (ended at {end:?})"));
    let slack = Duration::from_secs(2);
    assert!(
        ping >= H2_KEEP_ALIVE_INTERVAL.checked_sub(slack).unwrap()
            && ping <= H2_KEEP_ALIVE_INTERVAL + slack,
        "{what}: first PING at {ping:?}, not at the 20 s interval"
    );
    let want = H2_KEEP_ALIVE_INTERVAL + H2_KEEP_ALIVE_TIMEOUT;
    assert!(
        end >= want.checked_sub(slack).unwrap() && end <= want + slack,
        "{what}: an unanswered PING closed the connection at {end:?}, not at 20 s + 10 s"
    );
}

/// ADR 0008 section 4 keep-alive on the h2-only connection after ALPN `h2`, against the plain
/// listener's prior-knowledge h2 (the auto builder) as the control.
#[tokio::test(start_paused = true)]
async fn an_unanswered_h2_ping_closes_the_tls_connection_as_it_does_the_plain_one() {
    let (feed, stop, task) = start(None);
    let (mut c, s) = tokio::io::duplex(64 * 1024);
    feed.send(s).unwrap();
    assert_keep_alive("plain prior-knowledge h2", ping_then_close(&mut c).await);
    stop.cancel();
    tokio::time::timeout(HOUR, task).await.unwrap().unwrap();

    let pki = Pki::new();
    let (feed, stop, task) = start(Some(&pki));
    let (c, s) = tokio::io::duplex(64 * 1024);
    feed.send(s).unwrap();
    let mut tls = pki.client(&[b"h2"]).connect(c).await.unwrap();
    assert_eq!(tls.alpn_protocol(), Some(&b"h2"[..]));
    assert_keep_alive("h2 after ALPN over TLS", ping_then_close(&mut tls).await);
    stop.cancel();
    tokio::time::timeout(HOUR, task).await.unwrap().unwrap();
}
