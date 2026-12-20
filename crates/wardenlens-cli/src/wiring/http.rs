//! The API's accept loop (ADR 0004 section 9): hand-written on `hyper-util`, not `axum::serve`.
//!
//! * hyper's HTTP/1 connection with upgrades, or, when `HttpLimits::http2` is set (the TLS
//!   listener of ADR 0008), `auto::Builder::serve_connection_with_upgrades` with the ADR 0008
//!   section 4 h2 parameters; a `TokioTimer` (without one hyper's timeouts do not run) and a
//!   `header_read_timeout`. hyper's HTTP/1 server has no separate idle setting: that timeout also
//!   ends an idle keep-alive connection.
//! * **TLS** (#295, ADR 0009 section 8.5): a listener with an acceptor (`Accept::acceptor`) has each
//!   connection's task run the handshake (`secure`) before HTTP, holding the connection's permit
//!   and under the header timeout, and ended at once by a stop (the drain); the accept loop itself
//!   never handshakes, so a stalled client delays nobody. A failed handshake (plain HTTP on the TLS
//!   port included) just closes the socket: no byte of plain text is written. The protocol is the
//!   one ALPN chose: `h2` is served by hyper's HTTP/2 connection alone (an HTTP/1 request line on
//!   it is an error, never answered), `http/1.1` or no ALPN by HTTP/1. **Bounds in sequence:** the
//!   handshake gets `header_read_timeout` (10 s), then the first request gets the same again, so a
//!   client that handshakes at once and then says nothing is closed 10 s later (20 s from the
//!   accept at most, plus [`ABORT_GRACE`] for the close). The write stall sits on the TCP socket
//!   *under* TLS (`StallIo` is handed to the handshake), so it measures the peer's socket progress,
//!   not the TLS library's buffer, and covers the handshake's own writes.
//! * A semaphore caps open connections. The permit is acquired **before** `accept`, so excess
//!   connections wait in the kernel backlog and cost no descriptor here. Accept errors (`EMFILE`,
//!   `ECONNABORTED`, ...) are logged and backed off; they never end the loop.
//! * Connection bounds (#344, cross-ADR rulings R3 and R9), for HTTP/1 and HTTP/2 alike:
//!   - the **write stall**: the stream itself fails a write that stays pending past
//!     `write_stall` (`stall`), so a reader that never reads cannot hold a permit, whatever the
//!     response (live, upgraded, download);
//!   - the **h2 idle** bound: an HTTP/2 connection with no open stream for `h2_idle` gets
//!     `GOAWAY` and is closed, and one that sends no request in `header_read_timeout` too
//!     (`track`). A stream ends for it when hyper has polled the body to its end, which is when
//!     h2 has *buffered* the tail (400 KiB, plus the last chunk polled: a single-chunk body is
//!     buffered whole), not sent it: so `DATA` that h2 writes after that restarts the clock too
//!     (`watch`, #704), and only `DATA` does (a `PING` ack must not). TLS buffers at most 16 KiB
//!     of plaintext (`TlsAcceptor::accept`) so that a keep-alive `PING` is not queued behind a
//!     slow reader's whole buffer. **Residuals, bounded by the connection cap** (`MAX_CONNECTIONS`,
//!     ADR 0004 section 9): a peer that sends a cheap request every under-30 s, or grants one byte
//!     of window every under-30 s to a response tail, holds its connection for as long as it
//!     likes (a window drip: about 30 s times the tail's bytes);
//!   - the **h2 keep-alive** (#704): hyper sends the `PING` every `H2_KEEP_ALIVE_INTERVAL`, but
//!     the verdict is `track::unresponsive`'s; hyper's own timeout is a ten-minute backstop. The
//!     peer is dead when `H2_KEEP_ALIVE_TIMEOUT` has passed since the latest of the `PING`'s
//!     *write*, an accepted write and any byte from the peer (only the `PING`'s ack answers it,
//!     `watch` parses the peer's frames for it), or `h2_idle` after the last response `DATA`
//!     write. hyper's timeout counts from the `PING`'s queueing, so a steady slow reader of a
//!     large body, whose `PING` waits behind the buffered body in the kernel's socket buffers
//!     (any size: about 10 s of the reader's rate is enough), was cut though it was reading;
//!   - the **abort handle** (`wardenlens_api::ConnectionControl`, a request extension): `GOAWAY`,
//!     then a hard close after [`ABORT_GRACE`]; also the way a public asset response gets its
//!     total deadline (`asset_deadline`).
//! * **The connection's guard is a release object with two handles** (`Release`): the IO
//!   wrapper's (`stall::StallIo`) and the connection task's. The permit, the open count and the
//!   control handle's server half are released when the last goes: after the socket is closed
//!   *and* after hyper's connection and its response body are dropped (hyper drops its socket
//!   before the body, so the wrapper's handle alone would release too early). After an HTTP/1
//!   upgrade hyper's connection ends at the `101` but the upgraded socket keeps the guard, and
//!   `ConnectionControl::abort` still ends it: after [`ABORT_GRACE`] the task closes the socket
//!   itself (`stall::SocketCell` drops it, whether or not the owner polls it) and releases the guard by
//!   force. Upgraded sockets ignore the graceful drain. The ws ticket takes only the live-stream
//!   permit.
//! * Graceful shutdown: on stop the listener is dropped and open connections are asked to finish
//!   (`GOAWAY` on h2) for up to a grace period. After it every connection task is told to tear
//!   down **in order**: stream tasks aborted and joined (a pump's body freed), the connection
//!   dropped, the socket and guard released, `ended` fired (an upgraded socket is closed and its
//!   guard released by force). `serve` returns only when every connection's guard is released.

mod exec;
mod secure;
mod stall;
mod track;
mod watch;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use hyper::server::conn::{http1, http2};
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::server::conn::auto;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::{Pin, pin};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;
use wardenlens_api::{AbortSignal, ConnectionControl, ConnectionEnd, connection_control};
use wardenlens_ingest::CancelToken;
use wardenlens_tls::TlsAcceptor;

use self::exec::{SharedTasks, TaskSet};
use self::secure::{Alpn, Served};
use self::stall::{SocketCell, StallIo, locked};
use self::track::{Tracking, idle, tracker, unresponsive};
use self::watch::Watched;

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
    /// What a connection is: a `TcpStream` in production, an in-memory pipe in a paused-clock
    /// test.
    type Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static;

    /// The next connection.
    ///
    /// # Errors
    /// The `accept` failure (`EMFILE`, `ECONNABORTED`, ...); the loop logs it and carries on.
    fn accept(&mut self) -> impl Future<Output = std::io::Result<Self::Stream>> + Send;

    /// The peer address of an accepted connection, which every request on it carries as
    /// `ConnectInfo<SocketAddr>` (the login's throttle and its plain-HTTP rule read it, ADR 0009
    /// section 5). `None` for a stream that has none (an in-memory pipe, or a socket whose peer
    /// is already gone): the request then has no `ConnectInfo` and the login fails closed.
    fn peer(stream: &Self::Stream) -> Option<SocketAddr> {
        let _ = stream;
        None
    }

    /// The address this listener is bound to, when it has one: the allowed `Origin` set is
    /// derived from it (ADR 0009 section 4.2). `None` makes the caller use `api.listen`.
    fn local_addr(&self) -> Option<SocketAddr> {
        None
    }

    /// Whether this listener terminates TLS itself (ADR 0009 section 8.7). Plain HTTP unless an
    /// implementation says otherwise; the session routes refuse a login from a non-loopback peer
    /// when it is `false`.
    const TLS: bool = false;

    /// The TLS acceptor of a listener that terminates TLS (ADR 0009 section 8.5), or `None` for
    /// plain HTTP. The handshake is not run by [`Accept::accept`] (it would serialise every
    /// handshake in the accept loop): the connection's own task runs it, holding the permit,
    /// bounded by the header timeout and ended by a stop (`secure`).
    fn acceptor(&self) -> Option<TlsAcceptor> {
        None
    }
}

impl Accept for TcpListener {
    type Stream = TcpStream;

    async fn accept(&mut self) -> std::io::Result<TcpStream> {
        TcpListener::accept(self)
            .await
            .map(|(stream, _peer)| stream)
    }

    fn peer(stream: &TcpStream) -> Option<SocketAddr> {
        stream.peer_addr().ok()
    }

    fn local_addr(&self) -> Option<SocketAddr> {
        TcpListener::local_addr(self).ok()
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

/// What the connection holds on to until the socket is gone: the open count, the permit and the
/// control handle's server half. It sits in a [`Release`], shared by the IO wrapper and the
/// connection task.
struct Guard {
    _counted: Counted,
    _permit: OwnedSemaphorePermit,
    /// Dropped last: `ended` fires once the permit and the count are released too.
    _end: ConnectionEnd,
}

/// What the connection task keeps alive together, in **drop order** (fields drop in declaration
/// order): hyper's connection first (its socket and the response bodies of h1 it owns), then the
/// task's handle of the guard. That order holds on every path, including a task aborted
/// mid-await. **Order against `exec`:** on the normal path the stream tasks of h2 (which own the
/// response bodies there) are aborted and joined first (`exec.shutdown()`), then `live` drops;
/// so the guard is released after the bodies on h1 and h2 alike. The one exception is the path
/// stuck past `TEARDOWN`, where the task is aborted mid-await: the connection still drops before
/// the guard handle, but nothing is promised about the h2 stream bodies.
struct Live<S> {
    conn: Conn<S>,
    _release: Arc<Release>,
}

/// The connection's guard, released exactly once: when the last handle to it is dropped, or by
/// force. Two handles exist on the normal path: the IO wrapper's (it goes when hyper, or an
/// upgraded owner, drops the socket) and the connection task's (it goes after hyper's
/// connection, with the response body it owns, is dropped). So the release (permit, open count,
/// `ended`) always follows the socket's close *and* the body's drop, whatever order hyper drops
/// its fields in.
struct Release {
    guard: Mutex<Option<Guard>>,
}

impl Release {
    fn new(guard: Guard) -> Arc<Self> {
        Arc::new(Self {
            guard: Mutex::new(Some(guard)),
        })
    }

    /// Releases the guard now; later drops are no-ops.
    fn force(&self) {
        let guard = locked(&self.guard).take();
        drop(guard);
    }
}

/// Up to this long, after the grace, the connection tasks have to tear down in order; a task
/// stuck beyond it is aborted without being waited for.
const TEARDOWN: Duration = Duration::from_secs(5);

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
    let force = CancelToken::new();
    let mut tasks = TaskSet::default();
    let acceptor = listener.acceptor();
    // ADR 0009 section 8.5: the TLS listener offers `h2` by ALPN, whatever the caller's limits say.
    let limits = HttpLimits {
        http2: limits.http2 || acceptor.is_some(),
        ..limits
    };
    let protocols = Arc::new(Protocols::new(&limits));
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
        let peer = L::peer(&stream);
        let connection = Connection::new(
            Arc::clone(&protocols),
            router.clone(),
            peer,
            limits,
            drain.clone(),
            force.clone(),
        );
        // The permit and the count belong to the socket (the guard, shared by its IO wrapper and the connection task).
        tasks.spawn(connection.establish(stream, acceptor.clone(), permit, counted));
    }
    drop(listener);
    drain.cancel();
    if !tasks.join_within(limits.grace).await {
        tracing::warn!("open API connections did not finish in time; tearing them down");
        force.cancel();
        if !tasks.join_within(TEARDOWN).await {
            tracing::warn!("API connection tasks did not tear down in time; aborting them");
        }
    }
    // Whatever is left (nothing, unless a task is stuck) is aborted and joined.
    tasks.shutdown().await;
}

/// What hyper reads and writes: the connection's stream (plain, or TLS over the stall wrapper).
type Io<S> = TokioIo<Watched<Served<StallIo<S, Arc<Release>>>>>;
type H1Conn<S> = http1::UpgradeableConnection<Io<S>, Tracking>;
type H2Conn<S> = http2::Connection<Io<S>, Tracking, SharedTasks>;
type AutoConn<S> = auto::UpgradeableConnection<'static, Io<S>, Tracking, SharedTasks>;

/// The protocol machinery, configured once.
///
/// HTTP/1 only is **not** `auto::Builder::http1_only`: hyper-util ignores it for
/// `serve_connection_with_upgrades`, which a WebSocket needs, so a loopback listener would
/// silently speak h2 too (ADR 0008 keeps it h1). It uses hyper's HTTP/1 connection directly.
struct Protocols {
    h1: http1::Builder,
    /// The auto builder is made per connection (its executor is the connection's own): the limits
    /// it needs, when HTTP/2 is offered at all.
    auto: Option<HttpLimits>,
}

impl Protocols {
    fn new(limits: &HttpLimits) -> Self {
        let mut h1 = http1::Builder::new();
        h1.timer(TokioTimer::new())
            .header_read_timeout(limits.header_read_timeout);
        Self {
            h1,
            auto: limits.http2.then_some(*limits),
        }
    }

    /// The machinery for one connection: HTTP/1 when HTTP/2 is not offered or when ALPN chose
    /// `http/1.1`; **HTTP/2 only** when ALPN chose `h2` (an HTTP/1 request line on it is a
    /// protocol error, never answered); the auto builder (h2 by its preface, else h1) for a
    /// plain listener with prior knowledge (ADR 0008).
    fn serve<S>(&self, io: Io<S>, service: Tracking, exec: SharedTasks, alpn: Alpn) -> Conn<S>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        match (self.auto, alpn) {
            (Some(_), Alpn::H2) => {
                let mut h2 = http2::Builder::new(exec);
                // The same ADR 0008 section 4 parameters as the auto builder's below (hyper's two
                // builders share no trait, and `macro_rules!` is banned here): keep both in step.
                h2.timer(TokioTimer::new())
                    .initial_stream_window_size(H2_STREAM_WINDOW)
                    .initial_connection_window_size(H2_CONNECTION_WINDOW)
                    .adaptive_window(false)
                    .max_concurrent_streams(H2_MAX_STREAMS)
                    .max_frame_size(H2_MAX_FRAME)
                    .max_header_list_size(H2_MAX_HEADER_LIST)
                    .max_pending_accept_reset_streams(H2_MAX_PENDING_RESETS)
                    .max_send_buf_size(H2_SEND_BUF)
                    .keep_alive_interval(H2_KEEP_ALIVE_INTERVAL)
                    .keep_alive_timeout(H2_HYPER_KEEP_ALIVE_TIMEOUT);
                Conn::H2(Box::pin(h2.serve_connection(io, service)))
            }
            (Some(limits), Alpn::Unspecified) => {
                let mut auto = auto::Builder::new(exec);
                auto.http1()
                    .timer(TokioTimer::new())
                    .header_read_timeout(limits.header_read_timeout);
                // Without a timer hyper's h2 timeouts do not run. Receive windows are small because
                // the server receives almost nothing; 16 streams is fixed, not configurable;
                // `max_send_buf_size` is hyper's own default (400 KiB), stated there.
                auto.http2()
                    .timer(TokioTimer::new())
                    .initial_stream_window_size(H2_STREAM_WINDOW)
                    .initial_connection_window_size(H2_CONNECTION_WINDOW)
                    .adaptive_window(false)
                    .max_concurrent_streams(H2_MAX_STREAMS)
                    .max_frame_size(H2_MAX_FRAME)
                    .max_header_list_size(H2_MAX_HEADER_LIST)
                    .max_pending_accept_reset_streams(H2_MAX_PENDING_RESETS)
                    .max_send_buf_size(H2_SEND_BUF)
                    .keep_alive_interval(H2_KEEP_ALIVE_INTERVAL)
                    .keep_alive_timeout(H2_HYPER_KEEP_ALIVE_TIMEOUT);
                Conn::Auto(Box::pin(
                    auto.serve_connection_with_upgrades(io, service)
                        .into_owned(),
                ))
            }
            (None, _) | (Some(_), Alpn::Http1) => Conn::H1(Box::pin(
                self.h1.serve_connection(io, service).with_upgrades(),
            )),
        }
    }
}

/// ADR 0008 section 4: `initial_stream_window_size` 64 KiB.
pub(crate) const H2_STREAM_WINDOW: u32 = 64 * 1024;
/// ADR 0008 section 4: `initial_connection_window_size` 256 KiB.
pub(crate) const H2_CONNECTION_WINDOW: u32 = 256 * 1024;
/// ADR 0008 section 4: `max_concurrent_streams` 16, fixed. The capabilities document reports the
/// same constant (`GET /api/v1/live/capabilities`, ADR 0008 section 8).
pub(crate) const H2_MAX_STREAMS: u32 = wardenlens_core::live::H2_MAX_CONCURRENT_STREAMS;
/// ADR 0008 section 4: `max_frame_size` 32 KiB.
pub(crate) const H2_MAX_FRAME: u32 = 32 * 1024;
/// ADR 0008 section 4: `max_header_list_size` 16 KiB.
pub(crate) const H2_MAX_HEADER_LIST: u32 = 16 * 1024;
/// ADR 0008 section 4: `max_pending_accept_reset_streams` 20.
pub(crate) const H2_MAX_PENDING_RESETS: usize = 20;
/// ADR 0008 section 4: `max_send_buf_size` 400 KiB (hyper 1.12's default, stated).
pub(crate) const H2_SEND_BUF: usize = 400 * 1024;
/// ADR 0008 section 4: `keep_alive_interval` 20 s.
pub(crate) const H2_KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(20);
/// ADR 0008 section 4: `keep_alive_timeout` 10 s, **enforced by `track::unresponsive`**, not by
/// hyper (#704): it counts from the latest of the `PING`'s write, an accepted write and a byte from
/// the peer, which hyper's timeout (from the `PING`'s queueing, whatever the body
/// buffered ahead of it) cannot tell, and so cut a steady slow reader of a large body.
pub(crate) const H2_KEEP_ALIVE_TIMEOUT: Duration = Duration::from_secs(10);
/// What hyper itself is told as `keep_alive_timeout`: a backstop, ten minutes. The judgement is
/// `track::unresponsive`'s (a connection that hears or writes is deferred there for as long as it
/// goes on), so hyper's must not fire first on a steady reader: its `PING` waits behind the bytes
/// in **both ends' socket buffers** (the server's send buffer, autotuned to 4 MiB at most, 16 KiB
/// of TLS plaintext on top; the client's receive buffer, `tcp_rmem` up to 6 MiB) and in flight,
/// about 10 MiB at most. That is no rate bound: a steady reader with more than ten minutes of its
/// rate buffered ahead of the `PING` (below about 17 KiB/s with full buffers) is cut by the
/// backstop (ADR 0008 section 4, residuals). What it bounds is a peer that goes on sending bytes,
/// or accepting writes, and never acknowledges: held ten minutes, not a day.
const H2_HYPER_KEEP_ALIVE_TIMEOUT: Duration = Duration::from_mins(10);

/// One served connection, whichever protocol machinery runs it.
enum Conn<S> {
    H1(Pin<Box<H1Conn<S>>>),
    H2(Pin<Box<H2Conn<S>>>),
    Auto(Pin<Box<AutoConn<S>>>),
}

impl<S> Conn<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    /// Resolves when the connection has ended; the error is text (the two error types differ).
    async fn finished(&mut self) -> Result<(), String> {
        match self {
            Self::H1(c) => c.as_mut().await.map_err(|e| e.to_string()),
            Self::H2(c) => c.as_mut().await.map_err(|e| e.to_string()),
            Self::Auto(c) => c.as_mut().await.map_err(|e| e.to_string()),
        }
    }

    /// Asks for a graceful end: `GOAWAY` on h2, close after the response on h1.
    fn graceful(&mut self) {
        match self {
            Self::H1(c) => c.as_mut().graceful_shutdown(),
            Self::H2(c) => c.as_mut().graceful_shutdown(),
            Self::Auto(c) => c.as_mut().graceful_shutdown(),
        }
    }
}

/// What `establish` wires around the socket before any byte moves: the control handle, the abort
/// signal, the cell the socket lives in and the guard's task-side handle.
struct Wired<S> {
    control: ConnectionControl,
    abort: AbortSignal,
    cell: Arc<SocketCell<S>>,
    release: Arc<Release>,
    forced: std::sync::Weak<Release>,
}

/// What one connection task needs.
struct Connection {
    protocols: Arc<Protocols>,
    router: Router,
    /// The peer address, put in every request's extensions as `ConnectInfo`.
    peer: Option<SocketAddr>,
    limits: HttpLimits,
    /// Cancelled when the service stops: end gracefully.
    drain: CancelToken,
    /// Cancelled when the grace ran out: tear down now.
    force: CancelToken,
}

/// The instant [`ABORT_GRACE`] from now. An instant too far ahead to represent is "now": fail
/// closed, never wait for ever (and never busy-loop on a missing deadline).
fn after_grace() -> Instant {
    let now = Instant::now();
    now.checked_add(ABORT_GRACE).unwrap_or(now)
}

/// A deadline that never comes when there is none.
async fn at(deadline: Option<Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

impl Connection {
    fn new(
        protocols: Arc<Protocols>,
        router: Router,
        peer: Option<SocketAddr>,
        limits: HttpLimits,
        drain: CancelToken,
        force: CancelToken,
    ) -> Self {
        Self {
            protocols,
            router,
            peer,
            limits,
            drain,
            force,
        }
    }

    /// Wires the socket (the stall wrapper sits directly on it, under any TLS), runs the TLS
    /// handshake first when the listener has an acceptor, then [`Connection::run`]. The handshake
    /// holds the connection's permit and count, so it is under the cap, and ends by the header
    /// timeout or a stop; a failed or abandoned one just drops them with the socket. The write
    /// stall also covers the handshake's own writes. A plain listener goes straight to `run`.
    async fn establish<S>(
        self,
        stream: S,
        acceptor: Option<TlsAcceptor>,
        permit: OwnedSemaphorePermit,
        counted: Counted,
    ) where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let limits = self.limits;
        let (control, end) = connection_control(limits.asset_deadline);
        let abort = end.signal();
        let cell = SocketCell::new(stream);
        let release = Release::new(Guard {
            _counted: counted,
            _permit: permit,
            _end: end,
        });
        let forced = Arc::downgrade(&release);
        let stalled =
            StallIo::with_guard(Arc::clone(&cell), limits.write_stall, Arc::clone(&release));
        let (served, alpn) = match acceptor {
            None => (Served::Plain(stalled), Alpn::Unspecified),
            Some(acceptor) => {
                let within = limits.header_read_timeout;
                match secure::handshake(&acceptor, stalled, within, &self.drain).await {
                    Ok(served) => {
                        let alpn = served.alpn();
                        (served, alpn)
                    }
                    Err(why) => {
                        tracing::debug!(%why, "closing a connection that did not complete the TLS handshake");
                        return;
                    }
                }
            }
        };
        // Whether this connection is TLS is the accept loop's to say: the handshake ran or it did not
        // (`Alpn::Unspecified` is only ever a plain stream). The capabilities document reports it.
        let wired = Wired {
            control: control.with_tls(alpn != Alpn::Unspecified),
            abort,
            cell,
            release,
            forced,
        };
        self.run(served, alpn, wired).await;
    }

    /// Serves `served` until it ends: by itself, by the idle bounds, by a handler's abort, or by
    /// a stop. A stop and an abort first ask for a graceful end (`GOAWAY` on h2); an abort and an
    /// idle close then force the close after [`ABORT_GRACE`]. Then the teardown runs in order.
    /// After an HTTP/1 upgrade the task lingers while the upgraded socket lives, so that an
    /// abort or a forced stop can still fail its I/O.
    async fn run<S>(self, served: Served<StallIo<S, Arc<Release>>>, alpn: Alpn, wired: Wired<S>)
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let limits = self.limits;
        let Wired {
            control,
            mut abort,
            cell,
            release,
            forced,
        } = wired;
        let (activity, watcher) = tracker();
        // HTTP/2 output is watched for the tail of a body and for keep-alive `PING`s (`watch`). It is
        // on for HTTP/1 too on the plain auto listener, where the protocol is not known yet; that
        // is harmless, see `Watched`.
        let io = TokioIo::new(Watched::new(
            served,
            (limits.http2 && alpn != Alpn::Http1).then(|| Arc::clone(&activity)),
        ));
        let service = Tracking::new(self.router.clone(), control.clone(), activity, self.peer);
        let exec = SharedTasks::new();
        let mut live = Live {
            conn: self.protocols.serve(io, service, exec.clone(), alpn),
            _release: release,
        };
        let mut dead = pin!(unresponsive(
            watcher.clone(),
            H2_KEEP_ALIVE_TIMEOUT,
            limits.h2_idle.min(H2_IDLE),
        ));
        let mut idle = pin!(idle(watcher, limits.header_read_timeout, limits.h2_idle));
        let mut closing = false;
        let mut draining = false;
        let mut force_close_at: Option<Instant> = None;
        let result = loop {
            tokio::select! {
                r = live.conn.finished() => break r,
                why = async {
                    tokio::select! {
                        () = abort.aborted() => "aborted by a handler",
                        () = &mut idle => "idle",
                    }
                }, if !closing => {
                    tracing::debug!(why, "closing an API connection");
                    closing = true;
                    force_close_at = Some(after_grace());
                    live.conn.graceful();
                }
                () = self.drain.cancelled(), if !draining => {
                    draining = true;
                    live.conn.graceful();
                }
                // An HTTP/2 peer that has gone silent: nothing to say goodbye to (hyper's own
                // keep-alive timeout ended the connection the same way).
                () = &mut dead => break Err("the peer did not answer a keep-alive PING".to_owned()),
                () = at(force_close_at) => break Err("closed after the abort grace".to_owned()),
                () = self.force.cancelled() => break Err("torn down after the stop grace".to_owned()),
            }
        };
        if let Err(e) = result {
            tracing::debug!(error = %e, "API connection ended with an error");
        }
        // In order: the stream tasks first (what they own, a pump's body, is freed), then the
        // connection (its socket and, with it, the guard and the `ended` signal).
        exec.shutdown().await;
        // `Live` drops the connection, then this task's handle of the guard. From there the
        // wrapper's handle (hyper's, or an upgraded owner's) is the only strong one: the guard
        // goes with the socket (or by force, through the cell's kill hook).
        drop(live);
        // Only now does a kill also release the guard (an upgraded owner that keeps the socket):
        // a kill inside hyper's poll (the write stall) must not release ahead of the response
        // body, so on the hyper paths the release is the two-handle order above, nothing else.
        // A kill that already happened runs the hook at once.
        cell.set_on_kill(Box::new(move || {
            if let Some(release) = forced.upgrade() {
                release.force();
            }
        }));
        self.linger(&control, abort, force_close_at, &cell).await;
    }

    /// After an upgrade hyper's connection is gone but the socket lives on in the upgraded IO.
    /// Waits until the guard is released (the owner dropped the socket: `ended`). When the
    /// connection is aborted, [`ABORT_GRACE`] later the socket is closed and the guard released
    /// by force, whether or not the owner polls it; a stop that ran out of grace does the same at
    /// once. Returns at once when the socket was closed with the connection. Upgraded sockets
    /// ignore the graceful drain: only an abort or a forced stop ends them early.
    async fn linger<S>(
        &self,
        control: &ConnectionControl,
        mut abort: AbortSignal,
        mut kill_at: Option<Instant>,
        cell: &SocketCell<S>,
    ) {
        let mut ended = pin!(control.ended());
        loop {
            tokio::select! {
                () = &mut ended => return,
                () = abort.aborted(), if kill_at.is_none() => {
                    kill_at = Some(after_grace());
                }
                () = at(kill_at), if kill_at.is_some() => {
                    // The abort grace is over: close the socket, whether or not its owner is
                    // polling it, and release the guard (permit, count, `ended`). What the owner
                    // itself holds is the owner's to free.
                    cell.kill();
                    return;
                }
                () = self.force.cancelled() => {
                    cell.kill();
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn the_abort_deadline_is_exactly_one_grace_ahead() {
        let now = Instant::now();
        assert_eq!(after_grace().duration_since(now), ABORT_GRACE);
        tokio::time::sleep(Duration::from_secs(7)).await;
        assert_eq!(
            after_grace().duration_since(now),
            Duration::from_secs(7) + ABORT_GRACE
        );
    }
}
