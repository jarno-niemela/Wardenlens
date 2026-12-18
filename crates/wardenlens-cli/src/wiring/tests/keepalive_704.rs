//! #704 round 2: the keep-alive judgement (`track::unresponsive`) leaves a *dead* peer's bound
//! intact on an open stream, plain and over TLS. A peer that neither reads nor acknowledges:
//!
//! * with a stream open and the server writing nothing (a long-lived quiet response): the
//!   server's `PING` at 20 s goes unanswered and the connection ends at 30 s (`LIMIT`);
//! * with a large download in flight: its writes stall on the full pipe and the 10 s write stall
//!   ends the connection (`LIMIT` again covers it).
//!
//! Paused clock over in-memory pipes; synthetic certificates only.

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
/// 20 s interval + 10 s keep-alive timeout, and a second of slack.
const LIMIT: Duration = Duration::from_secs(31);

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

/// Preface, SETTINGS, its ACK, and `GET path` on stream 1.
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
    let router = Router::new()
        .route(
            "/hang",
            get(|| async { std::future::pending::<&'static str>().await }),
        )
        .route("/big", get(|| async { vec![7u8; 4 * 1024 * 1024] }));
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

/// Sends the request, then reads and answers nothing (the pipe's buffer fills, or the server has
/// nothing to say) until the server ends the connection. How long that took.
async fn silent_until_closed<S: AsyncReadExt + AsyncWriteExt + Unpin>(
    s: &mut S,
    path: &str,
    read_nothing: bool,
) -> Duration {
    s.write_all(&hello(path)).await.unwrap();
    s.flush().await.unwrap();
    let from = Instant::now();
    if read_nothing {
        // The peer holds the pipe shut: wait for the server to give up and drop its end.
        tokio::time::timeout(HOUR, async {
            loop {
                tokio::time::sleep(Duration::from_millis(100)).await;
                if s.write_all(&[0]).await.is_err() {
                    break;
                }
            }
        })
        .await
        .expect("the connection was never closed");
    } else {
        tokio::time::timeout(HOUR, async {
            let mut b = [0u8; 4096];
            while s.read(&mut b).await.is_ok_and(|n| n > 0) {}
        })
        .await
        .expect("the connection was never closed");
    }
    from.elapsed()
}

async fn run(tls: bool, path: &str, read_nothing: bool) -> Duration {
    let pki = Pki::new();
    let (feed, stop, task) = start(tls.then_some(&pki));
    let (c, s) = tokio::io::duplex(16 * 1024);
    feed.send(s).unwrap();
    let took = if tls {
        let mut c = pki.client(&[b"h2"]).connect(c).await.unwrap();
        silent_until_closed(&mut c, path, read_nothing).await
    } else {
        let mut c = c;
        silent_until_closed(&mut c, path, read_nothing).await
    };
    stop.cancel();
    tokio::time::timeout(HOUR, task).await.unwrap().unwrap();
    took
}

#[tokio::test(start_paused = true)]
async fn a_dead_peer_on_a_quiet_open_stream_is_cut_at_the_keep_alive_bound() {
    for tls in [false, true] {
        // The peer reads its socket (so it sees the PING) and answers nothing.
        let took = run(tls, "/hang", false).await;
        assert!(
            took >= Duration::from_secs(29),
            "tls {tls}: cut early at {took:?}"
        );
        assert!(took <= LIMIT, "tls {tls}: held {took:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_dead_peer_that_reads_nothing_of_a_download_is_cut_within_the_bound() {
    for tls in [false, true] {
        let took = run(tls, "/big", true).await;
        assert!(took <= LIMIT, "tls {tls}: held {took:?}");
    }
}

/// The backstop (`H2_HYPER_KEEP_ALIVE_TIMEOUT`, ten minutes): a peer that goes on sending a byte
/// every 5 s, so that `unresponsive` defers for ever, and never acknowledges the `PING`. Only
/// hyper's own timeout (from the `PING`, whatever else arrives) can end it.
#[tokio::test(start_paused = true)]
async fn a_peer_that_chatters_and_never_acks_is_cut_by_the_backstop() {
    for tls in [false, true] {
        let pki = Pki::new();
        let (feed, stop, task) = start(tls.then_some(&pki));
        let (c, s) = tokio::io::duplex(64 * 1024);
        feed.send(s).unwrap();
        let took = if tls {
            let mut c = pki.client(&[b"h2"]).connect(c).await.unwrap();
            chatter_until_closed(&mut c).await
        } else {
            let mut c = c;
            chatter_until_closed(&mut c).await
        };
        stop.cancel();
        tokio::time::timeout(HOUR, task).await.unwrap().unwrap();
        assert!(
            took >= Duration::from_secs(590),
            "tls {tls}: cut early {took:?}"
        );
        assert!(took <= Duration::from_secs(640), "tls {tls}: held {took:?}");
    }
}

async fn chatter_until_closed<S: AsyncReadExt + AsyncWriteExt + Unpin>(s: &mut S) -> Duration {
    s.write_all(&hello("/hang")).await.unwrap();
    s.flush().await.unwrap();
    let from = Instant::now();
    let wu = h2_frame(8, 0, 0, &1u32.to_be_bytes());
    let mut b = [0u8; 4096];
    tokio::time::timeout(HOUR, async {
        loop {
            tokio::select! {
                () = tokio::time::sleep(Duration::from_secs(5)) => {
                    if s.write_all(&wu).await.is_err() { return; }
                    let _ = s.flush().await;
                }
                r = s.read(&mut b) => if r.map_or(true, |n| n == 0) { return; },
            }
        }
    })
    .await
    .expect("never closed");
    from.elapsed()
}
