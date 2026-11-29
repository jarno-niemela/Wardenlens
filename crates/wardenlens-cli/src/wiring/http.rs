//! The API's accept loop (ADR 0004 section 9): hand-written on `hyper-util`, not `axum::serve`.
//!
//! * `auto::Builder::serve_connection_with_upgrades` (`http1_only` unless `HttpLimits::http2` is
//!   set, which the TLS listener of ADR 0008 will do), a `TokioTimer` (without one hyper's
//!   timeouts do not run) and a `header_read_timeout`. hyper's HTTP/1 server has no separate
//!   idle setting: that timeout also ends an idle keep-alive connection.
//! * A semaphore caps open connections. The permit is acquired **before** `accept`, so excess
//!   connections wait in the kernel backlog and cost no descriptor here. Accept errors (`EMFILE`,
//!   `ECONNABORTED`, ...) are logged and backed off; they never end the loop.
//! * Connection bounds (#344, cross-ADR rulings R3 and R9), for HTTP/1 and HTTP/2 alike:
//!   - the **write stall**: the stream itself fails a write that stays pending past
//!     `write_stall` (`stall`), so a reader that never reads cannot hold a permit, whatever the
//!     response (live, upgraded, download);
//!   - the **h2 idle** bound: an HTTP/2 connection with no open stream for `h2_idle` gets
//!     `GOAWAY` and is closed, and one that sends no request in `header_read_timeout` too
//!     (`track`);
//!   - the **abort handle** (`wardenlens_api::ConnectionControl`, a request extension): `GOAWAY`,
//!     then a hard close after [`ABORT_GRACE`]; also the way a public asset response gets its
//!     total deadline (`asset_deadline`).
//! * Graceful shutdown: on stop the listener is dropped, open connections are asked to finish
//!   (`GOAWAY` on h2) and are waited for up to a grace period, then dropped.

mod exec;
mod stall;
mod track;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::server::conn::auto;
use std::future::Future;
use std::pin::{Pin, pin};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::time::Instant;
use wardenlens_api::connection_control;
use wardenlens_ingest::CancelToken;

use self::exec::TaskSet;
use self::stall::StallIo;
use self::track::{Tracking, idle, tracker};

/// Open connections allowed at once (ADR 0004). A hostile LAN peer can fill them and deny the
/// API, but not recording (accepted residual risk).
pub(crate) const MAX_CONNECTIONS: usize = 256;
/// How long a connection may take to send its request headers; also bounds an idle keep-alive.
pub(crate) const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a write may stay pending before the connection fails (#344, R3).
pub(crate) const WRITE_STALL: Duration = Duration::from_secs(10);
/// How long an HTTP/2 connection may have no open stream (#344, R3).
pub(crate) const H2_IDLE: Duration = Duration::from_secs(30);
/// Total deadline of a public asset response a handler has started (#344, R3).
pub(crate) const ASSET_DEADLINE: Duration = Duration::from_secs(120);
/// From `GOAWAY` to the hard close of an aborted connection (#344, R9).
pub(crate) const ABORT_GRACE: Duration = Duration::from_secs(1);
/// Pause after a failed `accept`.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// The tunable limits; a struct so tests can shrink them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct HttpLimits {
    pub(crate) max_connections: usize,
    pub(crate) header_read_timeout: Duration,
    /// A write pending longer than this fails the connection.
    pub(crate) write_stall: Duration,
    /// An HTTP/2 connection with no open stream this long is closed.
    pub(crate) h2_idle: Duration,
    /// The total deadline of a public asset response (started by its handler).
    pub(crate) asset_deadline: Duration,
    /// Offer HTTP/2 (prior knowledge on this plain listener; ALPN on the TLS one). Off: HTTP/1 only.
    pub(crate) http2: bool,
    /// How long shutdown waits for open requests before dropping them.
    pub(crate) grace: Duration,
}

impl Default for HttpLimits {
    fn default() -> Self {
        Self {
            max_connections: MAX_CONNECTIONS,
            header_read_timeout: HEADER_READ_TIMEOUT,
            write_stall: WRITE_STALL,
            h2_idle: H2_IDLE,
            asset_deadline: ASSET_DEADLINE,
            http2: false,
            grace: Duration::from_secs(5),
        }
    }
}

/// Connections being served now and the most there have been at once.
#[derive(Debug, Clone, Default)]
pub(crate) struct ConnectionStats {
    open: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
}

impl ConnectionStats {
    /// The highest number of connections served at the same time so far.
    pub(crate) fn peak(&self) -> usize {
        self.peak.load(Ordering::Relaxed)
    }

    fn opened(&self) {
        let now = self.open.fetch_add(1, Ordering::Relaxed).saturating_add(1);
        self.peak.fetch_max(now, Ordering::Relaxed);
    }

    fn closed(&self) {
        self.open.fetch_sub(1, Ordering::Relaxed);
    }

    /// Connections being served now.
    #[cfg(test)]
    pub(crate) fn open(&self) -> usize {
        self.open.load(Ordering::Relaxed)
    }
}

/// Where connections come from. [`TcpListener`] in production; a test wraps one to inject accept
/// errors.
pub(crate) trait Accept: Send + 'static {
    /// The next connection.
    ///
    /// # Errors
    /// The `accept` failure (`EMFILE`, `ECONNABORTED`, ...); the loop logs it and carries on.
    fn accept(&mut self) -> impl Future<Output = std::io::Result<TcpStream>> + Send;
}

impl Accept for TcpListener {
    async fn accept(&mut self) -> std::io::Result<TcpStream> {
        TcpListener::accept(self)
            .await
            .map(|(stream, _peer)| stream)
    }
}

/// Counts the connection as open until dropped, however its task ends (an aborted task too).
struct Counted(ConnectionStats);

impl Counted {
    fn new(stats: &ConnectionStats) -> Self {
        stats.opened();
        Self(stats.clone())
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.closed();
    }
}

/// Serves `router` on `listener` until `stop` is cancelled, then drains.
pub(crate) async fn serve<L: Accept>(
    mut listener: L,
    router: Router,
    limits: HttpLimits,
    stats: ConnectionStats,
    stop: CancelToken,
) {
    let permits = Arc::new(Semaphore::new(limits.max_connections));
    let drain = CancelToken::new();
    let tasks = TaskSet::default();
    let builder = Arc::new(Protocols::new(&limits));
    loop {
        let permit = tokio::select! {
            biased;
            () = stop.cancelled() => break,
            p = Arc::clone(&permits).acquire_owned() => match p {
                Ok(p) => p,
                Err(_) => break,
            },
        };
        let accepted = tokio::select! {
            biased;
            () = stop.cancelled() => break,
            a = listener.accept() => a,
        };
        let stream = match accepted {
            Ok(stream) => stream,
            Err(e) => {
                tracing::warn!(kind = ?e.kind(), "accepting an API connection failed");
                drop(permit);
                tokio::time::sleep(ACCEPT_BACKOFF).await;
                continue;
            }
        };
        let counted = Counted::new(&stats);
        let connection = Connection {
            builder: Arc::clone(&builder),
            router: router.clone(),
            limits,
            drain: drain.clone(),
        };
        tasks.spawn(async move {
            // The permit is released when the connection closes, however it ends.
            let _permit = permit;
            let _counted = counted;
            connection.run(stream).await;
        });
    }
    drop(listener);
    drain.cancel();
    if tokio::time::timeout(limits.grace, tasks.join_all())
        .await
        .is_err()
    {
        tracing::warn!("open API connections did not finish in time; dropping them");
    }
    // Whatever is left is aborted, which closes those sockets.
    tasks.shutdown().await;
}

type Io = TokioIo<StallIo<TcpStream>>;
type H1Conn = http1::UpgradeableConnection<Io, Tracking>;
type AutoConn = auto::UpgradeableConnection<'static, Io, Tracking, TaskSet>;

/// The protocol machinery, configured once.
///
/// HTTP/1 only is **not** `auto::Builder::http1_only`: hyper-util ignores it for
/// `serve_connection_with_upgrades`, which a WebSocket needs, so a loopback listener would
/// silently speak h2 too (ADR 0008 keeps it h1). It uses hyper's HTTP/1 connection directly.
enum Protocols {
    H1(http1::Builder),
    /// The auto builder is made per connection: its executor is the connection's own.
    Auto(HttpLimits),
}

impl Protocols {
    fn new(limits: &HttpLimits) -> Self {
        if limits.http2 {
            Self::Auto(*limits)
        } else {
            let mut h1 = http1::Builder::new();
            h1.timer(TokioTimer::new())
                .header_read_timeout(limits.header_read_timeout);
            Self::H1(h1)
        }
    }

    fn serve(&self, io: Io, service: Tracking, exec: TaskSet) -> Conn {
        match self {
            Self::H1(b) => Conn::H1(Box::pin(b.serve_connection(io, service).with_upgrades())),
            Self::Auto(limits) => {
                let mut auto = auto::Builder::new(exec);
                auto.http1()
                    .timer(TokioTimer::new())
                    .header_read_timeout(limits.header_read_timeout);
                // Without a timer hyper's h2 timeouts do not run.
                auto.http2().timer(TokioTimer::new());
                Conn::Auto(Box::pin(
                    auto.serve_connection_with_upgrades(io, service)
                        .into_owned(),
                ))
            }
        }
    }
}

/// One served connection, whichever protocol machinery runs it.
enum Conn {
    H1(Pin<Box<H1Conn>>),
    Auto(Pin<Box<AutoConn>>),
}

impl Conn {
    /// Resolves when the connection has ended; the error is text (the two error types differ).
    async fn finished(&mut self) -> Result<(), String> {
        match self {
            Self::H1(c) => c.as_mut().await.map_err(|e| e.to_string()),
            Self::Auto(c) => c.as_mut().await.map_err(|e| e.to_string()),
        }
    }

    /// Asks for a graceful end: `GOAWAY` on h2, close after the response on h1.
    fn graceful(&mut self) {
        match self {
            Self::H1(c) => c.as_mut().graceful_shutdown(),
            Self::Auto(c) => c.as_mut().graceful_shutdown(),
        }
    }
}

/// What one connection task needs.
struct Connection {
    builder: Arc<Protocols>,
    router: Router,
    limits: HttpLimits,
    drain: CancelToken,
}

impl Connection {
    /// Serves `stream` until it ends: by itself, by the idle bounds, by a handler's abort, or by a
    /// stop. A stop and an abort first ask for a graceful end (`GOAWAY` on h2); an abort and an
    /// idle close then force the close after [`ABORT_GRACE`].
    async fn run(self, stream: TcpStream) {
        let limits = self.limits;
        let (control, mut end) = connection_control(limits.asset_deadline);
        let (activity, watcher) = tracker();
        let io = TokioIo::new(StallIo::new(stream, limits.write_stall));
        let service = Tracking::new(self.router, control, activity);
        let exec = TaskSet::default();
        let mut conn = self.builder.serve(io, service, exec.clone());
        let mut idle = pin!(idle(watcher, limits.header_read_timeout, limits.h2_idle));
        let mut closing = false;
        let mut draining = false;
        let mut force_close_at: Option<Instant> = None;
        let result = loop {
            let forced = async {
                match force_close_at {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                r = conn.finished() => break r,
                why = async {
                    tokio::select! {
                        () = end.aborted() => "aborted by a handler",
                        () = &mut idle => "idle",
                    }
                }, if !closing => {
                    tracing::debug!(why, "closing an API connection");
                    closing = true;
                    force_close_at = Some(Instant::now().checked_add(ABORT_GRACE).unwrap_or_else(Instant::now));
                    conn.graceful();
                }
                () = self.drain.cancelled(), if !draining => {
                    draining = true;
                    conn.graceful();
                }
                () = forced => break Err("closed after the abort grace".to_owned()),
            }
        };
        if let Err(e) = result {
            tracing::debug!(error = %e, "API connection ended with an error");
        }
        // The socket first, then every stream task and what it owns (a pump's body), then the
        // signal that the connection is gone.
        drop(conn);
        exec.shutdown().await;
        drop(end);
    }
}
