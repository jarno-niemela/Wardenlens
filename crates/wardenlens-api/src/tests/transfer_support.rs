//! What the download and the clip tests of #395 share: a connection handle with an abort flag, a
//! reader that takes one frame per step on the paused clock, and waits on conditions.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::body::Body;
use axum::http::Response;
use http_body_util::BodyExt as _;

use crate::connection::{ConnectionControl, ConnectionEnd, connection_control};

const ASSET: Duration = Duration::from_secs(120);

/// A connection and a flag that says whether a handler aborted it.
pub(super) struct Conn {
    pub(super) control: ConnectionControl,
    end: Option<ConnectionEnd>,
    aborted: Arc<AtomicBool>,
}

impl Conn {
    pub(super) fn new() -> Self {
        let (control, end) = connection_control(ASSET);
        let aborted = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&aborted);
        let mut signal = end.signal();
        drop(tokio::spawn(async move {
            signal.aborted().await;
            flag.store(true, Ordering::SeqCst);
        }));
        Self {
            control,
            end: Some(end),
            aborted,
        }
    }

    pub(super) fn was_aborted(&self) -> bool {
        self.aborted.load(Ordering::SeqCst)
    }

    /// The accept loop lets go of the connection: `ended` fires for every waiter.
    pub(super) fn end(&mut self) {
        drop(self.end.take());
    }
}

/// Lets every ready task, and one round trip of the blocking pool, run, until `done`.
pub(super) async fn until(mut done: impl FnMut() -> bool) {
    for _ in 0..10_000 {
        if done() {
            return;
        }
        tokio::task::spawn_blocking(|| ()).await.unwrap();
        tokio::task::yield_now().await;
    }
    panic!("the condition never held");
}

pub(super) async fn settle() {
    for _ in 0..20 {
        tokio::task::spawn_blocking(|| ()).await.unwrap();
        tokio::task::yield_now().await;
    }
}

/// A body streamed slowly enough to outlive many 30 s periods and fast enough to stay above the
/// floor: one 64 KiB chunk every 4 s is 16 KiB/s.
pub(super) const STEP: Duration = Duration::from_secs(4);
pub(super) const BIG: usize = 3 * 1024 * 1024;

/// What a slow read of a body yields.
pub(super) struct Slow {
    pub(super) got: Vec<u8>,
    pub(super) failed: bool,
    pub(super) elapsed: Duration,
}

/// Reads `resp` one frame per [`STEP`], calling `each` with the elapsed time before every frame.
pub(super) async fn read_slowly(mut resp: Response<Body>, mut each: impl FnMut(Duration)) -> Slow {
    let started = tokio::time::Instant::now();
    let mut got = Vec::new();
    let mut failed = false;
    while let Some(frame) = resp.body_mut().frame().await {
        let Ok(f) = frame else {
            failed = true;
            break;
        };
        got.extend(f.into_data().unwrap());
        settle().await;
        tokio::time::advance(STEP).await;
        each(started.elapsed());
    }
    Slow {
        got,
        failed,
        elapsed: started.elapsed(),
    }
}

/// Reads `resp` above the floor (one frame every 4 s) for `limit - 1` seconds, one clock second at
/// a time, and asserts the connection is not aborted; then one more second and asserts it is.
pub(super) async fn assert_cut_at(resp: &mut Response<Body>, conn: &Conn, limit: u64) {
    for second in 1..limit {
        tokio::time::advance(Duration::from_secs(1)).await;
        settle().await;
        if second % 4 == 0 {
            let frame = resp.body_mut().frame().await.unwrap().unwrap();
            drop(frame);
        }
        assert!(
            !conn.was_aborted(),
            "cut {} s before the limit",
            limit.saturating_sub(second)
        );
    }
    tokio::time::advance(Duration::from_secs(1)).await;
    settle().await;
    assert!(
        conn.was_aborted(),
        "not cut at the maximum duration of {limit} s"
    );
}
