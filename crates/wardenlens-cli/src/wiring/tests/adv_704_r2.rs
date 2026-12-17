//! Adversary round 2 for #704: the keep-alive judgement (`track::unresponsive`) against peers
//! that never acknowledge a `PING`. Paused clock over in-memory pipes; synthetic certificates.
//!
//! hyper (1.12) sends its next keep-alive `PING` only after the previous one's `PONG`; with its
//! own timeout at a day, `unresponsive` is the only judge, and a byte from the peer clears its
//! question. These tests check the ADR 0008 section 4 sentence "a quiet open stream (nothing to
//! write) is cut 10 s after its first unanswered `PING`, 30 s after the last byte from the peer
//! at most".

use std::io;

use axum::Router;
use axum::routing::get;
use tokio::io::DuplexStream;
use tokio::time::Instant;
use wardenlens_tls::{ServerIdentity, ServerTlsConfig, TlsAcceptor};

use super::super::tls::tests::Pki;
use super::*;

const HOUR: Duration = Duration::from_secs(3600);
const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
/// The ADR's bound after the last byte from the peer (20 s interval + 10 s), plus a second.
const AFTER_LAST_BYTE: Duration = Duration::from_secs(31);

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

fn hello(path: &str) -> Vec<u8> {
    let mut v = PREFACE.to_vec();
    v.extend(h2_frame(4, 0, 0, &[]));
    v.extend(h2_frame(4, 1, 0, &[]));
    let mut block = vec![0x82, 0x86, 0x04, u8::try_from(path.len()).unwrap()];
    block.extend_from_slice(path.as_bytes());
    block.extend_from_slice(&[0x01, 4]);
    block.extend_from_slice(b"test");
    v.extend(h2_frame(1, 0x5, 1, &block));
    v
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

/// What the peer does when it reads a server `PING` request: never the `PONG`.
#[derive(Clone, Copy, Debug)]
enum OnPing {
    /// One connection-level `WINDOW_UPDATE` (+1) after the first `PING`, then silence for ever:
    /// a peer whose last frame crossed the `PING` and then died, or a hostile one.
    OneByteThenSilence,
    /// Nothing at all (the control: cut at the bound).
    Nothing,
}

/// Opens `/hang`, reads and parses everything the server writes, reacts to `PING` requests as
/// `on_ping` says. Returns (time from the peer's last byte to the close, whether a PING was seen).
async fn quiet_stream<S: AsyncReadExt + AsyncWriteExt + Unpin>(
    s: &mut S,
    on_ping: OnPing,
) -> (Duration, bool) {
    s.write_all(&hello("/hang")).await.unwrap();
    s.flush().await.unwrap();
    let mut last_byte = Instant::now();
    let mut buf: Vec<u8> = Vec::new();
    let mut pinged = false;
    let closed = tokio::time::timeout(HOUR * 48, async {
        let mut b = [0u8; 4096];
        loop {
            match s.read(&mut b).await {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&b[..n]),
            }
            while buf.len() >= 9 {
                let len = usize::try_from(u32::from_be_bytes([0, buf[0], buf[1], buf[2]])).unwrap();
                if buf.len() < 9 + len {
                    break;
                }
                let (ty, flags) = (buf[3], buf[4]);
                buf.drain(..9 + len);
                if ty == 6 && flags & 1 == 0 && !pinged {
                    pinged = true;
                    if let OnPing::OneByteThenSilence = on_ping {
                        let wu = h2_frame(8, 0, 0, &1u32.to_be_bytes());
                        if s.write_all(&wu).await.is_ok() {
                            let _ = s.flush().await;
                            last_byte = Instant::now();
                        }
                    }
                }
            }
        }
    })
    .await;
    assert!(
        closed.is_ok(),
        "{on_ping:?}: still open 48 h after the peer's last byte"
    );
    (last_byte.elapsed(), pinged)
}

async fn run(tls: bool, on_ping: OnPing) -> (Duration, bool) {
    let pki = Pki::new();
    let (feed, stop, task) = start(tls.then_some(&pki));
    let (c, s) = tokio::io::duplex(64 * 1024);
    feed.send(s).unwrap();
    let r = if tls {
        let mut c = pki.client(&[b"h2"]).connect(c).await.unwrap();
        quiet_stream(&mut c, on_ping).await
    } else {
        let mut c = c;
        quiet_stream(&mut c, on_ping).await
    };
    stop.cancel();
    tokio::time::timeout(HOUR, task).await.unwrap().unwrap();
    r
}

/// Control: a peer that answers nothing on a quiet open stream is cut at the bound.
#[tokio::test(start_paused = true)]
async fn control_a_silent_peer_on_a_quiet_stream_is_cut_within_30_s() {
    for tls in [false, true] {
        let (took, pinged) = run(tls, OnPing::Nothing).await;
        assert!(pinged, "tls {tls}: no PING seen");
        assert!(took <= AFTER_LAST_BYTE, "tls {tls}: held {took:?}");
    }
}

/// ADR 0008 section 4: "a quiet open stream ... is cut ... 30 s after the last byte from the
/// peer at most". A peer that sends one frame after the server's `PING` and never the `PONG`
/// clears `unresponsive`'s question, while hyper waits (a day) for the `PONG` before it sends
/// another `PING`: nothing judges the connection again.
#[tokio::test(start_paused = true)]
async fn one_byte_after_an_unanswered_ping_does_not_hold_a_quiet_stream_beyond_the_bound() {
    let mut held = Vec::new();
    for tls in [false, true] {
        let (took, pinged) = run(tls, OnPing::OneByteThenSilence).await;
        assert!(pinged, "tls {tls}: no PING seen");
        held.push((tls, took));
    }
    assert!(
        held.iter().all(|(_, took)| *took <= AFTER_LAST_BYTE),
        "held after the peer's last byte (tls, time): {held:?}"
    );
}
