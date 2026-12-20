//! The per-connection control handle (#344, cross-ADR ruling R9).
//!
//! The accept loop creates one [`ConnectionControl`] per connection and puts a clone in the
//! extensions of every request it serves. A handler, or a body pump, uses it to
//!
//! * **abort the whole connection** ([`ConnectionControl::abort`]): `GOAWAY`, then a hard close
//!   one second later; on HTTP/1 the connection is closed. This is the only reliable way to end
//!   a stalled HTTP/2 stream: hyper stops polling a body that waits for stream capacity, so a
//!   body error, a dropped sender or an application `RST_STREAM` cannot cut it;
//! * **wait until the connection task has ended** ([`ConnectionControl::ended`]), so a pump can
//!   keep its permit until the memory it pinned is certainly released;
//! * **count the media streams of the connection** ([`ConnectionControl::media`], ADR 0008
//!   section 4): the per-connection budget and live sub-cap;
//! * **start the total deadline of a public asset response**
//!   ([`ConnectionControl::start_asset_deadline`]). Live, upgraded and download responses never
//!   start it.
//!
//! The server half, [`ConnectionEnd`], is held by the accept loop only, **inside the connection's
//! release object**, which also holds the permit and the open count. It is released when the last
//! of two handles goes: the IO wrapper's (hyper's, or after an upgrade the upgraded owner's), so
//! after the socket is closed, and the connection task's, so after hyper's connection and the
//! response body it owns are dropped. That is why `ended` means "the socket is closed and the
//! response bodies are freed", also for an HTTP/1 connection that was upgraded (a WebSocket):
//! hyper's connection ends at the `101`, but the socket, the connection permit and this handle
//! live on in the upgraded IO. [`ConnectionControl::abort`] still reaches it: one second after the
//! abort the accept loop **closes the socket itself** (whether or not its owner polls it) and
//! releases the guard by force, so `ended` fires and the permit comes back. After such a forced
//! release, what the upgrade owner itself holds (its own buffers, its live-stream permit) is the
//! owner's to free; its next I/O call fails with `ConnectionAborted`.

mod media;

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{oneshot, watch};

pub(crate) use self::media::{MediaBudget, MediaGuard, MediaRefusal};

/// Both halves of one connection's control channel.
///
/// `asset_deadline` is the total time a public asset response may take once a handler has
/// started it.
#[must_use]
pub fn connection_control(asset_deadline: Duration) -> (ConnectionControl, ConnectionEnd) {
    let (abort_tx, abort_rx) = watch::channel(false);
    let (ended_tx, ended_rx) = watch::channel(());
    (
        ConnectionControl {
            abort: Arc::new(abort_tx),
            ended: ended_rx,
            asset_deadline,
            media: MediaBudget::default(),
            tls: false,
        },
        ConnectionEnd {
            abort: AbortSignal(abort_rx),
            _ended: ended_tx,
        },
    )
}

/// The handler side: a cheap clone is stored in each request's extensions.
#[derive(Debug, Clone)]
pub struct ConnectionControl {
    abort: Arc<watch::Sender<bool>>,
    ended: watch::Receiver<()>,
    asset_deadline: Duration,
    media: MediaBudget,
    tls: bool,
}

impl ConnectionControl {
    /// This handle for a connection that is (`true`) or is not TLS, as the accept loop knows it
    /// from the handshake. A handle starts as plain. `GET /api/v1/live/capabilities` reports it.
    #[must_use]
    pub fn with_tls(mut self, tls: bool) -> Self {
        self.tls = tls;
        self
    }

    /// Whether the connection runs over TLS, as the accept loop's [`ConnectionControl::with_tls`]
    /// said (plain when it never did).
    #[must_use]
    pub fn tls(&self) -> bool {
        self.tls
    }

    /// This connection's media-stream budget (ADR 0008 section 4): shared by every request on
    /// the connection, because every request carries a clone of this handle.
    pub(crate) fn media(&self) -> &MediaBudget {
        &self.media
    }

    /// Asks the accept loop to abort this connection: `GOAWAY`, then a hard close after one
    /// second (HTTP/1: the connection is closed; an upgraded socket is closed by the accept loop
    /// after one second, even if its owner never polls it). Idempotent; it never blocks.
    pub fn abort(&self) {
        self.abort.send_replace(true);
    }

    /// Resolves once the socket is closed and every stream task and response body of the
    /// connection is gone, so what they owned (a pump's body) is freed. After an upgrade it
    /// resolves when the upgraded socket is dropped (or force-closed by an abort or a stop), not
    /// at the `101`. After a *forced* release of an upgraded socket the owner's own memory is the
    /// owner's responsibility.
    pub async fn ended(&self) {
        let mut ended = self.ended.clone();
        // The value never changes: `changed` fails when the server half is dropped.
        while ended.changed().await.is_ok() {}
    }

    /// Starts the total deadline of a public asset response. When the returned guard is still
    /// alive after the deadline, the connection is aborted. Drop the guard when the response
    /// body has ended (put it inside the body so the connection drops it with the body). A body
    /// that is one frame is dropped by hyper as soon as hyper has taken it, long before a slow
    /// reader has the bytes: serve the body in chunks, so the guard lives until the last chunk is
    /// handed to hyper. What hyper has buffered after that is not covered (ADR 0010 section 5).
    ///
    /// Without a Tokio runtime the connection is aborted at once (fail closed).
    #[must_use = "dropping the guard at once ends the deadline"]
    pub fn start_asset_deadline(&self) -> AssetDeadline {
        let (done, finished) = oneshot::channel::<()>();
        let control = self.clone();
        let limit = self.asset_deadline;
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            self.abort();
            return AssetDeadline { _done: done };
        };
        runtime.spawn(async move {
            tokio::select! {
                () = tokio::time::sleep(limit) => control.abort(),
                // The guard was dropped: the response is over in time.
                _ = finished => {}
            }
        });
        AssetDeadline { _done: done }
    }
}

/// Keeps the asset deadline running; dropping it cancels the deadline.
#[derive(Debug)]
pub struct AssetDeadline {
    _done: oneshot::Sender<()>,
}

/// The accept loop's half. Dropping it tells every [`ConnectionControl::ended`] waiter.
#[derive(Debug)]
pub struct ConnectionEnd {
    abort: AbortSignal,
    _ended: watch::Sender<()>,
}

impl ConnectionEnd {
    /// Resolves when a handler has called [`ConnectionControl::abort`]. Pending forever when
    /// every handle is gone and none aborted.
    pub async fn aborted(&mut self) {
        self.abort.aborted().await;
    }

    /// A separate view of the abort request, for the task that outlives an upgrade.
    #[must_use]
    pub fn signal(&self) -> AbortSignal {
        self.abort.clone()
    }
}

/// A view of a connection's abort request; cheap to clone.
#[derive(Debug, Clone)]
pub struct AbortSignal(watch::Receiver<bool>);

impl AbortSignal {
    /// Resolves when a handler has called [`ConnectionControl::abort`]; the request is sticky.
    /// Pending forever when every handle is gone and none aborted.
    pub async fn aborted(&mut self) {
        loop {
            if *self.0.borrow_and_update() {
                return;
            }
            if self.0.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: Duration = Duration::from_secs(120);

    #[tokio::test(start_paused = true)]
    async fn abort_wakes_the_server_half_and_is_idempotent() {
        let (control, mut end) = connection_control(LIMIT);
        control.abort();
        control.abort();
        let wait = Duration::from_secs(3600);
        tokio::time::timeout(wait, end.aborted())
            .await
            .expect("the abort never woke the server half");
        // A second wait returns at once: the abort is sticky.
        tokio::time::timeout(wait, end.aborted())
            .await
            .expect("the abort is not sticky");
    }

    /// A handle is plain until the accept loop says otherwise, and its clones agree (every request
    /// of a connection carries a clone).
    #[test]
    fn a_handle_is_plain_until_marked_tls_and_its_clones_agree() {
        let (control, _end) = connection_control(Duration::from_secs(1));
        assert!(!control.tls());
        let tls = control.clone().with_tls(true);
        assert!(tls.tls());
        assert!(tls.clone().tls());
        assert!(!tls.with_tls(false).tls());
        assert!(!control.tls());
    }

    #[tokio::test(start_paused = true)]
    async fn the_server_half_does_not_wake_without_an_abort() {
        let (control, mut end) = connection_control(LIMIT);
        let woke = tokio::time::timeout(Duration::from_secs(3600), end.aborted()).await;
        assert!(woke.is_err());
        drop(control);
        // Every handle gone and no abort: still pending.
        let woke = tokio::time::timeout(Duration::from_secs(3600), end.aborted()).await;
        assert!(woke.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn ended_resolves_only_when_the_server_half_is_dropped() {
        let (control, end) = connection_control(LIMIT);
        let early = tokio::time::timeout(Duration::from_secs(3600), control.ended()).await;
        assert!(early.is_err(), "ended resolved while the connection lived");
        drop(end);
        tokio::time::timeout(Duration::from_secs(3600), control.ended())
            .await
            .expect("ended never resolved");
    }

    #[tokio::test(start_paused = true)]
    async fn an_asset_response_past_its_deadline_aborts_the_connection() {
        let (control, mut end) = connection_control(LIMIT);
        let _guard = control.start_asset_deadline();
        let early = tokio::time::timeout(Duration::from_millis(119_999), end.aborted()).await;
        assert!(early.is_err(), "aborted before the deadline");
        tokio::time::timeout(Duration::from_millis(2), end.aborted())
            .await
            .expect("aborted at the deadline");
    }

    #[tokio::test(start_paused = true)]
    async fn a_finished_asset_response_does_not_abort_the_connection() {
        let (control, mut end) = connection_control(LIMIT);
        drop(control.start_asset_deadline());
        let woke = tokio::time::timeout(LIMIT * 3, end.aborted()).await;
        assert!(woke.is_err(), "a finished response aborted the connection");
    }

    #[tokio::test(start_paused = true)]
    async fn a_response_that_never_starts_the_deadline_is_never_cut() {
        let (_control, mut end) = connection_control(LIMIT);
        let woke = tokio::time::timeout(LIMIT * 3, end.aborted()).await;
        assert!(woke.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_signal_outlives_the_server_half_and_still_sees_the_abort() {
        let (control, end) = connection_control(LIMIT);
        let mut signal = end.signal();
        let wait = Duration::from_secs(3600);
        assert!(
            tokio::time::timeout(wait, signal.aborted()).await.is_err(),
            "a signal fired without an abort"
        );
        drop(end);
        control.abort();
        tokio::time::timeout(wait, signal.aborted())
            .await
            .expect("the abort did not reach the signal");
        // Sticky.
        tokio::time::timeout(wait, signal.aborted())
            .await
            .expect("the signal is not sticky");
    }

    #[test]
    fn starting_the_deadline_without_a_runtime_aborts_at_once() {
        let (control, mut end) = connection_control(LIMIT);
        let _guard = control.start_asset_deadline();
        let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
        else {
            panic!("runtime");
        };
        rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), end.aborted())
                .await
                .expect("fail closed");
        });
    }
}
