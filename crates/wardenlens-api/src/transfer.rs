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
//! 3. the **global cap** of that class: `503` with `Retry-After: 1` (the download's answer since
//!    ADR 0004).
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
//! * **Three failed periods, a stall.** Each aborts the **connection** through the handle the
//!   accept loop put in the request (R9: hyper stops polling a body that waits for h2 capacity,
//!   so dropping the sender cannot end it) and keeps the slot until the connection is gone.
//! * **Stall.** A chunk the client does not take within the idle timeout aborts the connection.
//! * **Slow-reader floor.** Any accepted byte resets the idle timeout, so a reader taking one chunk
//!   every 29 s would hold a slot for hours. In every [`FLOOR_WINDOW`] the reader must take at
//!   least [`FLOOR_BYTES`] (or everything that is left, when that is less), about 8.5 KiB/s;
//!   a window that falls short aborts the connection. The first window can be met by what hyper's
//!   buffers absorb, so a hold is cut within two windows. **Residual:** a reader exactly at the
//!   floor holds a slot for `size / floor` (a 512 MiB clip: about 17 hours); the caps (per principal
//!   and global, per class) and the per-connection budget bound how many, not how long.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::FromRequestParts;
use axum::http::header::RETRY_AFTER;
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until, timeout, timeout_at};

use crate::auth::Caller;
use crate::connection::{ConnectionControl, MediaGuard};
use crate::error::coded_response;
use crate::revalidation::{self, Ended, LookupStart, Revalidate, Revalidation, Watch};
use crate::slots::{Refusal, Slot, Slots};

/// The window of the slow-reader floor.
pub(crate) const FLOOR_WINDOW: Duration = Duration::from_secs(30);
/// What a reader must take in each window: 256 KiB (about 8.5 KiB/s).
pub(crate) const FLOOR_BYTES: u64 = 256 * 1024;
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
}

/// ADR 0008's defaults.
pub(crate) const DEFAULT_CAPS: Caps = Caps {
    downloads: 8,
    downloads_per_principal: 4,
    clips: 4,
    clips_per_principal: 2,
    media_budget: 12,
};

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
        let (Some(checker), Some(LookupStart(since))) = (conn.checker.clone(), conn.lookup_start)
        else {
            return Err(Box::new(StatusCode::SERVICE_UNAVAILABLE.into_response()));
        };
        let media =
            match &conn.control {
                Some(c) => Some(c.media().try_other(self.caps.media_budget).map_err(
                    |refusal| {
                        let mut resp =
                            coded_response(StatusCode::SERVICE_UNAVAILABLE, refusal.code());
                        resp.headers_mut()
                            .insert(RETRY_AFTER, HeaderValue::from_static("5"));
                        Box::new(resp)
                    },
                )?),
                None => None,
            };
        let (slots, total, per) = match class {
            Class::Download => (
                &self.downloads,
                self.caps.downloads,
                self.caps.downloads_per_principal,
            ),
            Class::Clip => (&self.clips, self.caps.clips, self.caps.clips_per_principal),
        };
        let slot = slots
            .try_acquire(caller.principal(), total, per)
            .map_err(|refusal| {
                Box::new(match refusal {
                    Refusal::PerPrincipal => {
                        (StatusCode::TOO_MANY_REQUESTS, [(RETRY_AFTER, "5")]).into_response()
                    }
                    Refusal::Global => {
                        (StatusCode::SERVICE_UNAVAILABLE, [(RETRY_AFTER, "1")]).into_response()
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
    /// Starts the credential re-validation and builds the pump's outflow. `total` is the number
    /// of bytes the body will carry; the floor is measured against it.
    pub(crate) fn start(
        self,
        slot: Slot,
        tx: mpsc::Sender<Bytes>,
        idle: Duration,
        total: u64,
    ) -> Outflow {
        Outflow {
            tx,
            idle,
            watch: revalidation::spawn(self.revalidation),
            floor: Floor::new(total, Instant::now()),
            control: self.control,
            _slot: slot,
        }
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
    _slot: Slot,
}

impl Outflow {
    /// Sends one chunk. `false` ends the pump: the client is gone, the credential was revoked, a
    /// period of the re-validation failed for the third time, the chunk waited longer than the idle
    /// timeout or the reader is below the floor (the last three have aborted the connection and
    /// waited, bounded, for it to end). The body then fails: the client sees a truncated body.
    pub(crate) async fn send(&mut self, chunk: Bytes) -> bool {
        let n = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
        let idle_end = Instant::now()
            .checked_add(self.idle)
            .unwrap_or_else(Instant::now);
        let permit = loop {
            let window = self.floor.window_end;
            tokio::select! {
                biased;
                ended = self.watch.ended() => {
                    if ended == Ended::Failed {
                        cut(self.control.as_ref()).await;
                    }
                    return false;
                }
                () = sleep_until(window) => {
                    if !self.floor.met(Instant::now()) {
                        cut(self.control.as_ref()).await;
                        return false;
                    }
                }
                reserved = timeout_at(idle_end, self.tx.reserve()) => match reserved {
                    Ok(Ok(permit)) => break permit,
                    // The body was dropped: the client is gone.
                    Ok(Err(_)) => return false,
                    Err(_) => {
                        cut(self.control.as_ref()).await;
                        return false;
                    }
                },
            }
        };
        permit.send(chunk);
        self.floor.taken(n);
        true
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
#[expect(clippy::arithmetic_side_effects, reason = "test code")]
mod tests {
    use super::*;

    fn at(secs: u64) -> Instant {
        Instant::now() + Duration::from_secs(secs)
    }

    /// The floor over every `(total, taken in the window, window over?)`: a window that is not
    /// over never fails; one that is over fails exactly when fewer than `min(total, floor)` were
    /// taken, and a met window starts the next with `min(remaining, floor)` to take.
    #[tokio::test(start_paused = true)]
    async fn the_floor_is_met_exactly_at_min_of_total_and_floor_bytes() {
        let totals = [
            0,
            1,
            FLOOR_BYTES - 1,
            FLOOR_BYTES,
            FLOOR_BYTES + 1,
            u64::MAX,
        ];
        for total in totals {
            let need = total.min(FLOOR_BYTES);
            for taken in [0, need.saturating_sub(1), need, need.saturating_add(1)] {
                let mut floor = Floor::new(total, Instant::now());
                floor.taken(taken.min(total));
                let got = taken.min(total);
                assert!(
                    floor.met(Instant::now()),
                    "an open window never fails ({total}, {taken})"
                );
                assert_eq!(
                    floor.met(at(30)),
                    got >= need,
                    "total {total}, taken {taken}"
                );
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_met_window_starts_the_next_with_what_is_left() {
        let total = FLOOR_BYTES + 10;
        let mut floor = Floor::new(total, Instant::now());
        floor.taken(FLOOR_BYTES);
        assert!(floor.met(at(30)));
        // 10 bytes are left: the next window needs those 10, no more.
        assert_eq!(floor.need, 10);
        assert!(!floor.met(at(60)), "nothing taken in the second window");
        floor.taken(10);
        assert!(floor.met(at(60)));
    }

    use axum::body::to_bytes;
    use wardenlens_core::user::Role;

    use crate::connection::connection_control;
    use crate::revalidation::{BoxFuture, CheckError, Credential, Verdict};

    struct AlwaysValid;

    impl Revalidate for AlwaysValid {
        fn check(
            self: Arc<Self>,
            _credential: Credential,
        ) -> BoxFuture<'static, Result<Verdict, CheckError>> {
            Box::pin(std::future::ready(Ok(Verdict::Valid)))
        }
    }

    fn caller(n: u8) -> Caller {
        Caller::Token {
            role: Role::Viewer,
            id: format!("t{n}"),
        }
    }

    fn conn(control: Option<&ConnectionControl>) -> Conn {
        Conn {
            control: control.cloned(),
            checker: Some(Arc::new(AlwaysValid)),
            lookup_start: Some(LookupStart(Instant::now())),
        }
    }

    const CAPS: Caps = Caps {
        downloads: 3,
        downloads_per_principal: 1,
        clips: 2,
        clips_per_principal: 1,
        media_budget: 1,
    };

    async fn answer(resp: Response) -> (StatusCode, Option<String>, String) {
        let status = resp.status();
        let retry = resp
            .headers()
            .get(RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let body = to_bytes(resp.into_body(), 1024).await.unwrap();
        (status, retry, String::from_utf8(body.to_vec()).unwrap())
    }

    /// The order of refusals of ADR 0008 section 6 rule 4 over every combination of the three
    /// limits being reached: the connection budget first, then the per-principal cap, then the
    /// global cap; a refusal changes no count of any kind.
    #[tokio::test(start_paused = true)]
    async fn refusals_come_in_the_adr_order_and_hold_nothing() {
        for class in [Class::Download, Class::Clip] {
            let (total, _) = match class {
                Class::Download => (CAPS.downloads, 0),
                Class::Clip => (CAPS.clips, 0),
            };
            for (budget_full, per_full, global_full) in [
                (false, false, false),
                (true, false, false),
                (false, true, false),
                (false, false, true),
                (true, true, false),
                (true, false, true),
                (false, true, true),
                (true, true, true),
            ] {
                let t = Transfers::new(CAPS);
                let (control, _end) = connection_control(Duration::from_secs(120));
                let mut held = Vec::new();
                if budget_full {
                    held.push(control.media().try_other(CAPS.media_budget).unwrap());
                }
                let mut slots = Vec::new();
                if per_full {
                    slots.push(t.admit(class, &conn(None), &caller(0)).ok().unwrap());
                }
                let mut other = 1;
                while global_full && slots.len() < total {
                    slots.push(t.admit(class, &conn(None), &caller(other)).ok().unwrap());
                    other += 1;
                }
                let (open, counts) = (t.open(class), control.media().counts());
                let got = t.admit(class, &conn(Some(&control)), &caller(0));
                let label =
                    format!("{class:?} budget {budget_full} per {per_full} global {global_full}");
                let want = if budget_full {
                    Some((
                        StatusCode::SERVICE_UNAVAILABLE,
                        "5",
                        r#"{"error":"connection_busy"}"#,
                    ))
                } else if per_full {
                    Some((StatusCode::TOO_MANY_REQUESTS, "5", ""))
                } else if global_full {
                    Some((StatusCode::SERVICE_UNAVAILABLE, "1", ""))
                } else {
                    None
                };
                match (got, want) {
                    (Ok(_), None) => {}
                    (Err(resp), Some((status, retry, body))) => {
                        let (s, r, b) = answer(*resp).await;
                        assert_eq!((s, r.as_deref()), (status, Some(retry)), "{label}");
                        if !body.is_empty() {
                            assert_eq!(b, body, "{label}");
                        }
                        assert_eq!(t.open(class), open, "{label}: a refusal took a slot");
                        assert_eq!(
                            control.media().counts(),
                            counts,
                            "{label}: a refusal took a place"
                        );
                    }
                    (Ok(_), Some(_)) => panic!("{label}: admitted"),
                    (Err(_), None) => panic!("{label}: refused"),
                }
            }
        }
    }

    /// Downloads and clips are two permit classes: a full class never refuses the other.
    #[tokio::test(start_paused = true)]
    async fn a_full_class_does_not_refuse_the_other() {
        let caps = Caps {
            downloads_per_principal: 8,
            clips_per_principal: 8,
            ..CAPS
        };
        for (full, other) in [
            (Class::Clip, Class::Download),
            (Class::Download, Class::Clip),
        ] {
            let t = Transfers::new(caps);
            let total = if full == Class::Clip {
                caps.clips
            } else {
                caps.downloads
            };
            let held: Vec<_> = (0..total)
                .map(|_| t.admit(full, &conn(None), &caller(0)).ok().unwrap())
                .collect();
            assert!(
                t.admit(full, &conn(None), &caller(0)).is_err(),
                "{full:?} is full"
            );
            assert!(
                t.admit(other, &conn(None), &caller(0)).is_ok(),
                "{other:?} was refused"
            );
            drop(held);
            assert_eq!(t.open(full), 0);
        }
    }

    /// With no way to re-validate the request is `503` before anything is taken: no checker, no
    /// `LookupStart`, or neither.
    #[tokio::test(start_paused = true)]
    async fn a_request_that_cannot_be_revalidated_is_refused_and_holds_nothing() {
        let t = Transfers::new(CAPS);
        let (control, _end) = connection_control(Duration::from_secs(120));
        for (checker, start) in [(false, true), (true, false), (false, false)] {
            let checker: Option<Arc<dyn Revalidate>> = if checker {
                Some(Arc::new(AlwaysValid))
            } else {
                None
            };
            let c = Conn {
                control: Some(control.clone()),
                checker,
                lookup_start: start.then(|| LookupStart(Instant::now())),
            };
            let resp = t.admit(Class::Download, &c, &caller(0)).err().unwrap();
            assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(t.open(Class::Download), 0);
            assert_eq!(control.media().counts(), (0, 0));
        }
    }

    /// A request with no connection handle takes no place of any budget, and the principal is the
    /// credential's own: another principal is not counted against it.
    #[tokio::test(start_paused = true)]
    async fn no_connection_handle_means_no_budget_guard() {
        let t = Transfers::new(CAPS);
        let a = t
            .admit(Class::Download, &conn(None), &caller(0))
            .ok()
            .unwrap();
        assert!(a.media.is_none());
        assert!(t.admit(Class::Download, &conn(None), &caller(1)).is_ok());
    }
}
