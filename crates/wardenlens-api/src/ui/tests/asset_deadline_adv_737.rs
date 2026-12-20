//! Adversary, #737: the asset deadline guard rides in the response body, but hyper drops a
//! `Full` body as soon as it has taken its only chunk into its write buffer, long before the
//! bytes reach the client. So the 120 s total (ADR 0010 section 5) must still fire for a slow
//! reader that is mid-body after 120 s. Served by real hyper (`axum::serve`, HTTP/1) over an
//! in-memory pipe under a paused clock (TEST-5): no real time.
use std::io;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Extension, Request};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::{UiAssets, UiFile, entry, manifest};
use crate::connection::connection_control;
use crate::ui::serve::serve;

const LIMIT: Duration = Duration::from_secs(120);
/// 2 MiB index: well under the 8 MiB per-file cap the 120 s total is sized for.
const SIZE: usize = 2 * 1024 * 1024;

struct Pipes(mpsc::UnboundedReceiver<DuplexStream>);

impl axum::serve::Listener for Pipes {
    type Io = DuplexStream;
    type Addr = ();

    async fn accept(&mut self) -> (DuplexStream, ()) {
        match self.0.recv().await {
            Some(s) => (s, ()),
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> io::Result<()> {
        Ok(())
    }
}

fn big_ui() -> UiAssets {
    let data = vec![b'a'; SIZE];
    let m = manifest(&[{
        let mut e = entry("index.html", &data);
        e["name"] = "index.html".into();
        e
    }]);
    UiAssets::new(
        &m,
        vec![UiFile {
            name: "index.html".to_owned(),
            raw: Bytes::from(data),
            gzip: None,
        }],
    )
    .unwrap()
}

/// A reader at about 1 KiB/s (a weak phone link) is still mid-body at 130 s: the connection
/// must have been aborted by the 120 s total by then.
#[tokio::test(start_paused = true)]
async fn a_slow_reader_still_mid_body_after_the_deadline_is_aborted() {
    let ui = Arc::new(big_ui());
    let (control, mut end) = connection_control(LIMIT);
    let router = Router::new()
        .fallback({
            let ui = Arc::clone(&ui);
            move |req: Request| {
                let ui = Arc::clone(&ui);
                async move { serve(Some(&ui), &req) }
            }
        })
        .layer(Extension(control));
    let (feed, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let _ = axum::serve(Pipes(rx), router).await;
    });
    let (mut client, server) = tokio::io::duplex(4096);
    feed.send(server).unwrap();

    let t0 = Instant::now();
    let aborted_at = tokio::spawn(async move {
        end.aborted().await;
        t0.elapsed()
    });

    client
        .write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .unwrap();
    let mut got = 0usize;
    let mut b = [0u8; 1024];
    while t0.elapsed() < Duration::from_secs(130) {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let n = client.read(&mut b).await.unwrap();
        assert!(n > 0, "closed early at {:?}", t0.elapsed());
        got += n;
    }
    assert!(got < SIZE, "the reader finished, so the case is void");
    assert!(
        aborted_at.is_finished(),
        "a reader still mid-body ({got} of {SIZE} bytes) at {:?} was never cut by the {LIMIT:?} \
         asset deadline: the guard was dropped when hyper took the body, not when it was sent",
        t0.elapsed()
    );
    let at = aborted_at.await.unwrap();
    assert!(
        at >= LIMIT && at <= LIMIT + Duration::from_secs(2),
        "{at:?}"
    );
}

/// The control: a reader that takes the same asset at a fast rate is not aborted, however long
/// the connection then stays open.
#[tokio::test(start_paused = true)]
async fn a_fast_reader_of_the_same_asset_is_not_aborted() {
    let ui = Arc::new(big_ui());
    let (control, mut end) = connection_control(LIMIT);
    let router = Router::new()
        .fallback({
            let ui = Arc::clone(&ui);
            move |req: Request| {
                let ui = Arc::clone(&ui);
                async move { serve(Some(&ui), &req) }
            }
        })
        .layer(Extension(control));
    let (feed, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let _ = axum::serve(Pipes(rx), router).await;
    });
    let (mut client, server) = tokio::io::duplex(4096);
    feed.send(server).unwrap();
    client
        .write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .unwrap();
    let mut got = Vec::new();
    let mut b = [0u8; 8192];
    // The whole body: everything after the blank line that ends the head.
    let body_len = |got: &[u8]| {
        got.windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map_or(0, |at| got.len() - at - 4)
    };
    while body_len(&got) < SIZE {
        let n = client.read(&mut b).await.unwrap();
        assert!(n > 0, "closed early after {} bytes", got.len());
        got.extend_from_slice(&b[..n]);
    }
    let waited = tokio::time::timeout(LIMIT * 3, end.aborted()).await;
    assert!(waited.is_err(), "a reader that finished was aborted");
}
