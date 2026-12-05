//! What a recording download, a clip and a recap share (ADR 0008 sections 4, 6 and 7, ticket
//! #395): one admission and one outflow, so the two routes cannot drift apart.
//!
//! # Admission
//!
//! [`Transfers::admit`] takes, in the order of ADR 0008 section 6 rule 4, after every cheap
//! refusal of the route:
//!
//! 1. the connection's **media-stream budget** (`MediaBudget::try_other`): over it, `503
//!    connection_busy` with `Retry-After: 5`. The guard lives in the response **body** and is
//!    released when hyper drops it. A request with no connection handle (a router driven without
//!    the accept loop) has no connection to count and takes none;
//! 2. the **per-principal cap** of the route's permit class: `429` with `Retry-After: 5`;
//! 3. the **global cap** of that class: `503` with `Retry-After: 5` (ADR 0008 section 7).
//!
//! The caps are the validated core `LiveLimits` of the router's [`LiveSettings`] (one per-connection
//! budget for live, clips, recaps and downloads); a router without live settings uses
//! [`DEFAULT_CAPS`], which a test pins equal to the `LiveLimits` defaults.
//!
//! Downloads and clips are two classes with their own [`Slots`]: eight stalled clips never make a
//! download answer `503`. A refusal drops what the earlier steps took, so it holds nothing. A
//! request with no way to re-validate its credential (no checker or no `LookupStart`) is `503`
//! before anything is taken, as for the live route and the event socket (fail closed).
//!
//! # Outflow
//!
//! [`Outflow`] is what a pump sends its chunks through. It owns the permit class slot, the
//! credential re-validation task (the shared [`crate::revalidation`] logic: every 30 s, a 5 s
//! timeout, three failed periods) and the two bounds on a slow reader:
//!
//! * **Revoke.** A definite revoke ends the pump; the body then fails, so the client sees a
//!   truncated body, never a clean end (ADR 0008 section 6).
//! * **The body's lifetime, not the pump's.** After the last chunk is queued, and after a revoke or
//!   any other end of the pump, [`Outflow::finish`] keeps the class slot until the **body** is
//!   dropped, and cuts (R9) when that does not happen within the idle timeout: a reader that
//!   stops before the last chunk is still bounded, and still counts against the per-principal
//!   cap until then. The [`Lease`] in the body is what `finish` waits for.
//! * **Maximum duration.** A transfer is cut (R9) when it has lasted [`MAX_TRANSFER`] (1 h), however
//!   well the reader keeps up: the worst case a principal can hold is its caps times that.
//! * **Three failed periods, a stall.** Each aborts the **connection** through the handle the
//!   accept loop put in the request (R9: hyper stops polling a body that waits for h2 capacity,
//!   so dropping the sender cannot end it) and keeps the slot until the connection is gone.
//! * **Stall.** A chunk the client does not take within the idle timeout aborts the connection.
//! * **Slow-reader floor.** Any accepted byte resets the idle timeout, so a reader taking one chunk
//!   every 29 s would hold a slot for hours. The time the producer spends reading (a slow disk,
//!   a clip fragment being built) does not count against the reader. In every [`FLOOR_WINDOW`] the reader must take at
//!   least [`FLOOR_BYTES`] (or everything that is left, when that is less), about 8.5 KiB/s;
//!   a window that falls short aborts the connection. The first window can be met by what hyper's
//!   buffers absorb, so a hold is cut within two windows. **Residual:** a reader exactly at the
//!   floor holds a slot until [`MAX_TRANSFER`]; the caps (per principal and global, per class) and
//!   the per-connection budget bound how many.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::FromRequestParts;
use axum::http::header::RETRY_AFTER;
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, sleep_until, timeout, timeout_at};

use crate::auth::Caller;
use crate::connection::{ConnectionControl, MediaGuard};
use crate::error::coded_response;
use crate::live::LiveSettings;
use crate::revalidation::{self, Ended, LookupStart, Revalidate, Revalidation, Watch};
use crate::slots::{Refusal, Slot, Slots};
use wardenlens_core::live::LiveLimits;

/// The window of the slow-reader floor.
pub(crate) const FLOOR_WINDOW: Duration = Duration::from_secs(30);
/// What a reader must take in each window: 256 KiB (about 8.5 KiB/s).
pub(crate) const FLOOR_BYTES: u64 = 256 * 1024;
/// The longest a transfer may last (owner ruling 2026-12-05). TODO(#315): a validated config key.
pub(crate) const MAX_TRANSFER: Duration = Duration::from_secs(3600);
/// How long a pump waits for the accept loop to confirm an abort before it lets go of its slot
/// anyway. The accept loop hard-closes one second after an abort, so this bounds a defect.
const ENDED_GRACE: Duration = Duration::from_secs(5);

/// The two permit classes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Class {
    /// `GET /api/v1/recordings/{id}/file`.
    Download,
    /// `/clip` and `/recap`.
    Clip,
}

/// The caps of the two classes and the connection budget (ADR 0008 section 7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Caps {
    /// `api.max_downloads`.
    pub(crate) downloads: usize,
    /// `api.max_downloads_per_principal`.
    pub(crate) downloads_per_principal: usize,
    /// `clip.max_concurrent`.
    pub(crate) clips: usize,
    /// `clip.max_concurrent_per_principal`.
    pub(crate) clips_per_principal: usize,
    /// `live.max_media_streams_per_connection`.
    pub(crate) media_budget: u32,
    /// The longest a transfer may last.
    pub(crate) max_transfer: Duration,
}

/// ADR 0008's defaults: what a router without live settings uses. A test pins every field but
/// `max_transfer` equal to the `LiveLimits` defaults.
pub(crate) const DEFAULT_CAPS: Caps = Caps {
    downloads: 8,
    downloads_per_principal: 4,
    clips: 4,
    clips_per_principal: 2,
    media_budget: 12,
    max_transfer: MAX_TRANSFER,
};

impl Caps {
    /// The caps of validated `limits`; a value that does not fit `usize` is `0` (fail closed).
    pub(crate) fn from_limits(limits: &LiveLimits, max_transfer: Duration) -> Self {
        let cap = |n: u32| usize::try_from(n).unwrap_or(0);
        Self {
            downloads: cap(limits.max_downloads()),
            downloads_per_principal: cap(limits.max_downloads_per_principal()),
            clips: cap(limits.clip_max_concurrent()),
            clips_per_principal: cap(limits.clip_max_concurrent_per_principal()),
            media_budget: limits.max_media_streams_per_connection(),
            max_transfer,
        }
    }
}

/// The counters of both classes.
pub(crate) struct Transfers {
    caps: Caps,
    downloads: Arc<Slots>,
    clips: Arc<Slots>,
}

/// What a request carries about its connection and credential; each is `None` when it carries
/// none (a router driven without the accept loop, or without the authentication layer).
pub(crate) struct Conn {
    control: Option<ConnectionControl>,
    checker: Option<Arc<dyn Revalidate>>,
    lookup_start: Option<LookupStart>,
    /// The router's validated live limits, when it has live settings.
    live: Option<LiveLimits>,
}

impl<S: Sync> FromRequestParts<S> for Conn {
    type Rejection = Infallible;

    fn from_request_parts(
        parts: &mut Parts,
        _state: &S,
    ) -> impl Future<Output = Result<Self, Infallible>> + Send {
        std::future::ready(Ok(Self {
            control: parts.extensions.get::<ConnectionControl>().cloned(),
            checker: parts.extensions.get::<Arc<dyn Revalidate>>().cloned(),
            lookup_start: parts.extensions.get::<LookupStart>().copied(),
            live: parts
                .extensions
                .get::<LiveSettings>()
                .map(LiveSettings::limits),
        }))
    }
}

/// Everything an admitted request holds. The `slot` moves into the blocking open (a blocked open
/// keeps counting against its class even when the client hangs up), the `media` guard goes into
/// the response body and the `seed` becomes the pump's [`Outflow`].
pub(crate) struct Admission {
    pub(crate) slot: Slot,
    pub(crate) media: Option<MediaGuard>,
    pub(crate) seed: Seed,
}

/// What an [`Outflow`] needs besides the slot and the channel.
pub(crate) struct Seed {
    revalidation: Revalidation,
    control: Option<ConnectionControl>,
    max_transfer: Duration,
}

/// What the response body holds, so that it is released when hyper drops the body: the
/// connection's media-stream guard and the signal [`Outflow::finish`] waits for.
pub(crate) struct Lease {
    _media: Option<MediaGuard>,
    _gone: oneshot::Sender<()>,
}

impl Transfers {
    /// Counters for `caps`.
    pub(crate) fn new(caps: Caps) -> Self {
        Self {
            caps,
            downloads: Arc::default(),
            clips: Arc::default(),
        }
    }

    /// Admits a request of `class` for `caller`, or the refusal to answer with.
    ///
    /// # Errors
    /// The `503` (no way to re-validate, over the budget, over the global cap) or `429` (over the
    /// per-principal cap) to answer with; the refusal holds nothing. Boxed: a `Response` is large
    /// for the `Err` side.
    pub(crate) fn admit(
        &self,
        class: Class,
        conn: &Conn,
        caller: &Caller,
    ) -> Result<Admission, Box<Response>> {
        let caps = conn.live.as_ref().map_or(self.caps, |live| {
            Caps::from_limits(live, self.caps.max_transfer)
        });
        let (Some(checker), Some(LookupStart(since))) = (conn.checker.clone(), conn.lookup_start)
        else {
            return Err(Box::new(StatusCode::SERVICE_UNAVAILABLE.into_response()));
        };
        let media = match &conn.control {
            Some(c) => Some(c.media().try_other(caps.media_budget).map_err(|refusal| {
                let mut resp = coded_response(StatusCode::SERVICE_UNAVAILABLE, refusal.code());
                resp.headers_mut()
                    .insert(RETRY_AFTER, HeaderValue::from_static("5"));
                Box::new(resp)
            })?),
            None => None,
        };
        let (slots, total, per) = match class {
            Class::Download => (
                &self.downloads,
                caps.downloads,
                caps.downloads_per_principal,
            ),
            Class::Clip => (&self.clips, caps.clips, caps.clips_per_principal),
        };
        let slot = slots
            .try_acquire(caller.principal(), total, per)
            .map_err(|refusal| {
                Box::new(match refusal {
                    Refusal::PerPrincipal => {
                        (StatusCode::TOO_MANY_REQUESTS, [(RETRY_AFTER, "5")]).into_response()
                    }
                    Refusal::Global => {
                        (StatusCode::SERVICE_UNAVAILABLE, [(RETRY_AFTER, "5")]).into_response()
                    }
                })
            })?;
        Ok(Admission {
            slot,
            media,
            seed: Seed {
                revalidation: Revalidation {
                    since,
                    credential: caller.credential(),
                    checker,
                },
                control: conn.control.clone(),
                max_transfer: caps.max_transfer,
            },
        })
    }

    /// Slots held in `class` now.
    #[cfg(test)]
    pub(crate) fn open(&self, class: Class) -> usize {
        match class {
            Class::Download => self.downloads.open(),
            Class::Clip => self.clips.open(),
        }
    }
}

impl Seed {
    /// Starts the credential re-validation and builds the pump's outflow and the body's lease.
    /// `total` is the number of bytes the body will carry; the floor is measured against it.
    pub(crate) fn start(
        self,
        slot: Slot,
        media: Option<MediaGuard>,
        tx: mpsc::Sender<Bytes>,
        idle: Duration,
        total: u64,
    ) -> (Outflow, Lease) {
        let now = Instant::now();
        let (gone_tx, gone) = oneshot::channel();
        let flow = Outflow {
            tx,
            idle,
            watch: revalidation::spawn(self.revalidation),
            floor: Floor::new(total, now),
            control: self.control,
            last_sent: now,
            limit: now.checked_add(self.max_transfer).unwrap_or(now),
            cut: false,
            gone,
            _slot: slot,
        };
        (
            flow,
            Lease {
                _media: media,
                _gone: gone_tx,
            },
        )
    }
}

/// The slow-reader floor: in each window the reader must take `need` bytes.
#[derive(Debug)]
struct Floor {
    window_end: Instant,
    got: u64,
    need: u64,
    remaining: u64,
}

impl Floor {
    fn new(total: u64, now: Instant) -> Self {
        Self {
            window_end: now.checked_add(FLOOR_WINDOW).unwrap_or(now),
            got: 0,
            need: total.min(FLOOR_BYTES),
            remaining: total,
        }
    }

    /// The producer spent `gap` reading: that is not the reader's time, so the window waits.
    fn shift(&mut self, gap: Duration) {
        self.window_end = self.window_end.checked_add(gap).unwrap_or(self.window_end);
    }

    /// `n` more bytes were taken by the body.
    fn taken(&mut self, n: u64) {
        self.got = self.got.saturating_add(n);
        self.remaining = self.remaining.saturating_sub(n);
    }

    /// `false` when the window is over and the reader fell short; otherwise, when the window is
    /// over, the next one starts.
    fn met(&mut self, now: Instant) -> bool {
        if now < self.window_end {
            return true;
        }
        if self.got < self.need {
            return false;
        }
        self.got = 0;
        self.need = self.remaining.min(FLOOR_BYTES);
        self.window_end = now.checked_add(FLOOR_WINDOW).unwrap_or(now);
        true
    }
}

/// What a pump sends its chunks through; see the module docs. Dropping it releases the slot and
/// stops the re-validation task.
pub(crate) struct Outflow {
    tx: mpsc::Sender<Bytes>,
    idle: Duration,
    watch: Watch,
    floor: Floor,
    control: Option<ConnectionControl>,
    /// When the last chunk was queued (or the transfer began): what lies between that and the next
    /// `send` is the producer's time.
    last_sent: Instant,
    /// When the transfer reaches [`MAX_TRANSFER`].
    limit: Instant,
    /// The connection was aborted: there is nothing left to wait for.
    cut: bool,
    gone: oneshot::Receiver<()>,
    _slot: Slot,
}

impl Outflow {
    /// Sends one chunk. `false` ends the pump: the client is gone, the credential was revoked, a
    /// period of the re-validation failed for the third time, the chunk waited longer than the idle
    /// timeout, the reader is below the floor or the transfer reached its maximum duration (the
    /// last four have aborted the connection and waited, bounded, for it to end). The body then
    /// fails: the client sees a truncated body.
    pub(crate) async fn send(&mut self, chunk: Bytes) -> bool {
        let n = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
        let entered = Instant::now();
        self.floor
            .shift(entered.saturating_duration_since(self.last_sent));
        let idle_end = entered.checked_add(self.idle).unwrap_or(entered);
        let permit = loop {
            let window = self.floor.window_end;
            tokio::select! {
                biased;
                ended = self.watch.ended() => {
                    if ended == Ended::Failed {
                        self.cut = true;
                        cut(self.control.as_ref()).await;
                    }
                    return false;
                }
                () = sleep_until(self.limit) => {
                    self.cut = true;
                    cut(self.control.as_ref()).await;
                    return false;
                }
                () = sleep_until(window) => {
                    if !self.floor.met(Instant::now()) {
                        self.cut = true;
                        cut(self.control.as_ref()).await;
                        return false;
                    }
                }
                reserved = timeout_at(idle_end, self.tx.reserve()) => match reserved {
                    Ok(Ok(permit)) => break permit,
                    // The body was dropped: the client is gone.
                    Ok(Err(_)) => return false,
                    Err(_) => {
                        self.cut = true;
                        cut(self.control.as_ref()).await;
                        return false;
                    }
                },
            }
        };
        permit.send(chunk);
        self.floor.taken(n);
        self.last_sent = Instant::now();
        true
    }

    /// Ends the pump's part and keeps the slot until the **body** is gone. The channel closes, so
    /// the body ends (cleanly after every byte, with an error otherwise); if it is not dropped
    /// within the idle timeout (a reader that stopped, whose h2 stream window is at zero) or the
    /// transfer reaches its maximum duration, the connection is aborted (R9) and the slot is
    /// kept until it has ended. Nothing to wait for after an abort that already happened.
    pub(crate) async fn finish(self) {
        let Self {
            tx,
            idle,
            watch,
            control,
            limit,
            cut: already,
            mut gone,
            _slot,
            ..
        } = self;
        drop((tx, watch));
        if already {
            return;
        }
        let now = Instant::now();
        let by = now.checked_add(idle).unwrap_or(now).min(limit);
        // The sender is dropped with the body: `Err` is the answer.
        if timeout_at(by, &mut gone).await.is_err() {
            cut(control.as_ref()).await;
        }
    }
}

/// Aborts the connection and waits, bounded, until it is gone, so what the stalled body pins is
/// not released before the slot is. Without a handle there is nothing to abort.
async fn cut(control: Option<&ConnectionControl>) {
    let Some(control) = control else { return };
    control.abort();
    // ERR-4: whether it ended or the grace ran out, the slot is released next either way.
    let _ = timeout(ENDED_GRACE, control.ended()).await;
}

#[cfg(test)]
mod tests;
