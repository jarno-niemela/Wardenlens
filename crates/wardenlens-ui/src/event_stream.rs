//! The event socket's messages and the session rules for them (task #325; ADR 0007 section 9,
//! `crates/wardenlens-api/events-ws.schema.json`). Pure: the wasm side only hands each text frame to [`Session::on_text`]
//! and acts on the [`Step`] it returns, so every rule here is tested natively.
//!
//! What the socket promises, and what this module does with it:
//!
//! * Each frame is one JSON object with `"v": 1` and a `"type"`. A frame of another version, an unknown type, a known type
//!   with a field missing or of the wrong kind, a frame that is not an object, and a frame over [`MAX_TEXT`] bytes are all
//!   `Message::Ignored`: the schema tells clients to ignore what they do not know, and a half-read message is worse than
//!   none.
//! * After `hello` (or `resync`) the server sends the open events as `snapshot` parts, `more` true on all but the last. The
//!   parts are held until the last arrives ([`MAX_SNAPSHOT_EVENTS`] at most), then handed over as one step. Event messages
//!   with a `seq` not above the snapshot's are already in it and are dropped, as are repeats and older ones.
//! * Closed events are never replayed. A `resync`, or a connection that follows an earlier synced one, sets a flag so that
//!   the next snapshot's step tells the page to list again (the events listing with `from`, see `recent::Query::requery`).
//!   The first connection does not: the page has just listed.
//! * `camera_health` and `storage_alert` belong to other parts of the UI and are ignored here.

use serde::Deserialize;

use crate::api::client::ApiError;
use crate::api::types::EventDto;

/// The longest text frame read, bytes. The server sends at most 4 KiB (ADR 0007 section 9); a frame past this is ignored
/// before it is parsed.
pub const MAX_TEXT: usize = 8 * 1024;
/// The most open events a snapshot is allowed to hand over; the rest are dropped.
pub const MAX_SNAPSHOT_EVENTS: usize = 500;
/// The longest wait before reconnecting, milliseconds.
pub const RECONNECT_MAX_MS: u32 = 30_000;
/// The server's `Retry-After: 5` on a refused upgrade (ADR 0007 section 9: `429` over the per-principal cap, `503` over the
/// global cap or a slow credential lookup), milliseconds. A browser cannot read the header, so the page waits at least this
/// long after a connection that never reached a snapshot and after a close the server asked for (see [`Backoff::on_close`]).
pub const RETRY_AFTER_MS: u32 = 5_000;
const RECONNECT_FIRST_MS: u32 = 1_000;
/// How long a connection must stay up after its snapshot before it counts as healthy and the failure count starts over,
/// milliseconds. A snapshot alone proves nothing: a server or proxy that sends `hello` and a snapshot and then closes would
/// otherwise reset the backoff every time and drive a reconnect (and a requery of the whole filter window) once a second.
pub const STABLE_MS: i64 = 10_000;

/// One frame, as far as the Recent page cares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Message {
    /// The first frame of a connection (its `epoch` is required on the wire and not used).
    Hello,
    /// The socket fell behind: replace the view with the snapshot that follows.
    Resync,
    /// A part of the open events.
    Snapshot {
        /// The sequence number of the last transition the snapshot reflects.
        seq: u64,
        /// The events in this part.
        events: Vec<EventDto>,
        /// More parts follow.
        more: bool,
    },
    /// One change to an event, carrying the whole event after it (opened, updated and closed read alike).
    Event {
        /// Its sequence number.
        seq: u64,
        /// The event after the change.
        event: EventDto,
    },
    /// Anything else.
    Ignored,
}

/// Reads one text frame.
pub(crate) fn parse(text: &str) -> Message {
    if text.len() > MAX_TEXT {
        return Message::Ignored;
    }
    read(text).unwrap_or(Message::Ignored)
}

/// A frame as the wire spells it: one parse, tagged by `type`. A type this page does not know is [`Wire::Other`]. Fields the
/// page does not use (`server_time`, `epoch`'s value) are read only as far as their kind is checked, and unknown fields are
/// skipped.
#[derive(Deserialize)]
#[serde(tag = "type")]
enum Wire {
    #[serde(rename = "hello")]
    Hello {
        v: u64,
        #[serde(rename = "epoch")]
        _epoch: String,
    },
    #[serde(rename = "resync")]
    Resync { v: u64 },
    #[serde(rename = "snapshot")]
    Snapshot {
        v: u64,
        seq: u64,
        events: Vec<EventDto>,
        more: bool,
    },
    #[serde(rename = "event")]
    Event {
        v: u64,
        seq: u64,
        #[serde(rename = "change")]
        _change: Change,
        event: EventDto,
    },
    #[serde(other)]
    Other,
}

/// The changes an event message names; any other is a message this page does not read.
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Change {
    Opened,
    Updated,
    Closed,
}

fn read(text: &str) -> Option<Message> {
    let (v, message) = match serde_json::from_str::<Wire>(text).ok()? {
        Wire::Hello { v, .. } => (v, Message::Hello),
        Wire::Resync { v } => (v, Message::Resync),
        Wire::Snapshot {
            v,
            seq,
            events,
            more,
        } => (v, Message::Snapshot { seq, events, more }),
        Wire::Event { v, seq, event, .. } => (v, Message::Event { seq, event }),
        Wire::Other => return None,
    };
    (v == 1).then_some(message)
}

/// What the page does after a frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Nothing.
    Nothing,
    /// The snapshot is complete: these events are open now.
    Snapshot {
        /// Every open event of the snapshot, all parts together.
        open: Vec<EventDto>,
        /// List again from the newest card, because the socket may have missed closed events.
        requery: bool,
    },
    /// One live event to show.
    Event(EventDto),
}

/// The state of the socket across connections.
#[derive(Debug, Clone, Default)]
pub struct Session {
    seq: u64,
    synced: bool,
    ever_synced: bool,
    needs_requery: bool,
    parts: Vec<EventDto>,
}

impl Session {
    /// A session that has seen nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// The sequence number of the last transition applied.
    #[cfg(test)]
    pub const fn seq(&self) -> u64 {
        self.seq
    }

    /// Whether a snapshot has completed on this connection, so event messages may be applied.
    #[cfg(test)]
    pub const fn synced(&self) -> bool {
        self.synced
    }

    /// A new connection is being opened: nothing is applied until its snapshot completes, and if an earlier connection had
    /// synced, that snapshot asks for a requery.
    pub fn on_connect(&mut self) {
        self.begin();
        if self.ever_synced {
            self.needs_requery = true;
        }
    }

    fn begin(&mut self) {
        self.synced = false;
        self.seq = 0;
        self.parts.clear();
    }

    /// Handles one text frame.
    pub fn on_text(&mut self, text: &str) -> Step {
        match parse(text) {
            Message::Hello => {
                self.begin();
                Step::Nothing
            }
            Message::Resync => {
                self.begin();
                self.needs_requery = true;
                Step::Nothing
            }
            Message::Snapshot { seq, events, more } => self.on_snapshot(seq, events, more),
            Message::Event { seq, event } => {
                if !self.synced || seq <= self.seq {
                    return Step::Nothing;
                }
                self.seq = seq;
                Step::Event(event)
            }
            Message::Ignored => Step::Nothing,
        }
    }

    fn on_snapshot(&mut self, seq: u64, events: Vec<EventDto>, more: bool) -> Step {
        let room = MAX_SNAPSHOT_EVENTS.saturating_sub(self.parts.len());
        self.parts.extend(events.into_iter().take(room));
        if more {
            return Step::Nothing;
        }
        self.seq = seq;
        self.synced = true;
        self.ever_synced = true;
        Step::Snapshot {
            open: std::mem::take(&mut self.parts),
            requery: std::mem::take(&mut self.needs_requery),
        }
    }
}

/// The close code the browser reports when it saw no close frame, and the one used when it refused to open the socket at all.
pub const CLOSE_NO_FRAME: u16 = 1006;

/// How many closes in a row with [`CLOSE_NO_FRAME`] and no frame run the session re-check (#657, [`Identity::on_retry_close`]).
/// Two: one refusal is as likely a network blip, and the second comes at least the `Retry-After` floor later. A re-check that
/// finds the session valid reconnects through the backoff (`Recovery::ReconnectAfterBackoff`), so consecutive upgrade attempts
/// are always at least the floor apart and two re-checks are at least `REFUSED_RECHECK_AFTER` floors (10 s) apart: a healthy
/// flapping network costs one `GET` of the session per two refused attempts at most.
pub const REFUSED_RECHECK_AFTER: u32 = 2;

/// How long to wait before reconnect attempt number `failures` (0 for the first), milliseconds: the step is one second,
/// doubling, at most [`RECONNECT_MAX_MS`]. `jitter` is a number of thousandths (0 to 1000, larger is clamped) that scales
/// the delay between half the step and the whole of it, so pages that were cut off together do not return together. The
/// caller draws it (the page uses `Math.random`); it is a parameter so the bounds are testable.
///
/// This is the growing step only; [`Backoff::on_close`] raises it to [`retry_after_floor_ms`] where the server's `Retry-After`
/// applies (a refused upgrade reads as an unsynced close 1006).
///
/// Requery rate: every reconnect that follows a synced one lists the filter window again, and a reconnect never comes sooner
/// than this delay after the close that caused it (at least 500 ms). That bounds the requeries that reconnects cause. It does
/// not bound the ones a `resync` causes: one open connection can send many `resync` and snapshot pairs without closing. Those
/// are bounded only by the page running one requery at a time (and one more after it), not by this backoff.
pub fn reconnect_delay_ms(failures: u32, jitter: u32) -> u32 {
    let step = RECONNECT_FIRST_MS
        .checked_shl(failures.min(16))
        .unwrap_or(RECONNECT_MAX_MS)
        .min(RECONNECT_MAX_MS);
    let half = step / 2;
    half.saturating_add(half.saturating_mul(jitter.min(1000)) / 1000)
}

/// The shortest wait where the server's `Retry-After` applies: [`RETRY_AFTER_MS`] plus up to half as much again, by `jitter`
/// (thousandths, larger is clamped), so pages cut off together still spread out.
pub fn retry_after_floor_ms(jitter: u32) -> u32 {
    let spread = RETRY_AFTER_MS / 2;
    RETRY_AFTER_MS.saturating_add(spread.saturating_mul(jitter.min(1000)) / 1000)
}

/// What a closed socket asks of the page, from the close code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    /// Reconnect after a backoff. `server_asked` says the server closed the socket to ask for time (`1008`, `1011`, `1013`): the
    /// connection is never forgiven, and the wait is at least the server's `Retry-After`. [`Backoff`] decides the rest (whether
    /// the connection synced and stayed up) from its own state.
    Retry {
        /// See above.
        server_asked: bool,
    },
    /// The principal is gone (`4401`, a definite revoke, ADR 0007 section 9): stop, and send the session to login.
    SignedOut,
}

/// The action for a socket that closed with `code` (`1006` when the browser saw no close frame, as on a refused upgrade).
///
/// * `4401`: signed out; reconnecting would only repeat the refusal.
/// * `1011`: "server busy, retrying" (the re-validation failed three periods running): reconnect with backoff, never login.
/// * `1013`: the server asks for a later retry; `1008`: the server refused something the client sent (the client sends
///   nothing in v1, so it is a bug or a proxy). Both reconnect with backoff, never forgiven, and no sooner than the
///   server's `Retry-After`.
/// * `1001` (shutdown) and everything else: reconnect with backoff.
pub const fn close_action(code: u16) -> CloseAction {
    match code {
        4401 => CloseAction::SignedOut,
        1008 | 1011 | 1013 => CloseAction::Retry { server_asked: true },
        _ => CloseAction::Retry {
            server_asked: false,
        },
    }
}

/// What the page shows while it waits to reconnect after a close with `code`: `1011` is "server busy, retrying" (ADR 0007
/// section 9), everything else is plain connecting.
pub const fn state_after_close(code: u16) -> LinkState {
    match code {
        1011 => LinkState::Busy,
        _ => LinkState::Connecting,
    }
}

/// What the page is told about its event link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkState {
    /// Not synced: connecting, or waiting to reconnect.
    Connecting,
    /// A snapshot has arrived on the open connection.
    Live,
    /// The server closed with `1011` ("server busy", its re-validation failing): reconnecting with backoff, until the next
    /// snapshot.
    Busy,
    /// Closed with `4401`: the link has stopped and will not reconnect. The page ends its session, which sends the user to the
    /// login page (it remembers where they were).
    SignedOut,
}

/// What the page does with a `4401` (ADR 0007 W2b), from [`Identity::on_revoke`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Revoke {
    /// The revoked connection was opened under the session the page has now (or the page has no session): end the session
    /// (`SessionState::after_unauthenticated_from`) and stop the link.
    EndSession,
    /// The connection was opened under another token than the page has now. The client cannot tell "the same session with a
    /// rotated CSRF key" (a revoke, `after_refresh` moved the token) from "the same user's newer session" (a sign-in in another
    /// tab moved the cookie, so the revoked session is the old one): re-check the session with the hooked client and let
    /// [`Identity::on_recheck`] decide. The link neither stops nor ends the session meanwhile.
    Recheck,
    /// A re-check is already in flight: do nothing.
    Wait,
}

/// The answer of the session re-check that follows [`Revoke::Recheck`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recheck {
    /// The session is valid: the bootstrap answered.
    Active,
    /// The bootstrap answered `401`. The hooked client has already ended the session it was built under.
    Unauthenticated,
    /// The re-check failed for another reason (transport error, `5xx`, an unreadable body).
    Failed,
}

impl Recheck {
    /// Classifies the result of the bootstrap call (`Ok` carries nothing the link needs).
    pub fn from_result<T>(result: &Result<T, ApiError>) -> Self {
        match result {
            Ok(_) => Self::Active,
            Err(ApiError::Unauthenticated) => Self::Unauthenticated,
            Err(_) => Self::Failed,
        }
    }
}

/// What the link does after a re-check, from [`Identity::on_recheck`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    /// The session is still valid and the re-check followed a `4401` ([`RecheckCause::Revoked`]): reconnect now, under the
    /// token the page has now. A `4401` on that connection is [`Revoke::EndSession`] (its token is the current one), so this
    /// cannot loop.
    Reconnect,
    /// The session is still valid and the re-check followed refused upgrades ([`RecheckCause::Refused`], #657): the refusals
    /// were not a revoke (a full server, a proxy, a network that is down), so reconnect through the backoff, which waits at least
    /// the `Retry-After` floor ([`Backoff::on_close`]), as for any other refused upgrade.
    ReconnectAfterBackoff,
    /// The session ended (`401`): stop the link and tell the page [`LinkState::SignedOut`].
    Ended,
    /// The re-check itself failed (or timed out): wait the backoff and run the re-check again. The socket is not reopened: a
    /// revoked session is refused at the upgrade (`401`, which the browser reports as 1006), so a reconnect would show
    /// "connecting" for ever. Only [`Recovery::Reconnect`] reopens the socket.
    Backoff,
}

/// Why a session re-check started (TYPE-1): it decides how an `Active` answer reconnects ([`Identity::on_recheck`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RecheckCause {
    /// A `4401` the page cannot attribute to its current session ([`Revoke::Recheck`]), #653. The socket was open a moment ago
    /// and the server answered it, so a valid session reconnects at once.
    #[default]
    Revoked,
    /// [`REFUSED_RECHECK_AFTER`] refused closes in a row ([`Identity::on_retry_close`]), #657. The server may be refusing for
    /// another reason, so a valid session reconnects after the backoff and its `Retry-After` floor.
    Refused,
}

/// The session identity of the event socket across connections: which token the open connection was made under, and whether a
/// re-check is running. Pure; `EventLink` drives it. The tokens are CSRF tokens, so `Debug` redacts them.
#[derive(Clone, Default)]
pub struct Identity {
    opened_under: Option<String>,
    rechecking: bool,
    /// Why the running (or last) re-check started. Set when a re-check starts from a `4401` or from refused closes, kept over
    /// the retries after a failed answer (the link retries with [`Identity::begin_recheck`]), replaced by the next start.
    cause: RecheckCause,
    /// The page's token when the running (or last) re-check started.
    rechecked_under: Option<String>,
    /// Consecutive closes with [`CLOSE_NO_FRAME`] on connections that received no frame (#657).
    refused: u32,
    /// Whether the open (or last) connection received a frame.
    framed: bool,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity")
            .field(
                "opened_under",
                &self.opened_under.as_ref().map(|_| "<redacted>"),
            )
            .field("rechecking", &self.rechecking)
            .field("cause", &self.cause)
            .field("refused", &self.refused)
            .field("framed", &self.framed)
            .field(
                "rechecked_under",
                &self.rechecked_under.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl Identity {
    /// An identity with no connection yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// The token the open (or last) connection was opened under.
    pub fn opened_under(&self) -> Option<&str> {
        self.opened_under.as_deref()
    }

    /// A connection is opened while the page's token is `token` (`None`: not signed in).
    pub fn on_connect(&mut self, token: Option<&str>) {
        self.opened_under = token.map(str::to_owned);
        self.framed = false;
    }

    /// The open connection received a frame (any text): the server accepted the upgrade, so this close is not a refusal and the
    /// count of earlier refusals ends at it.
    pub fn on_frame(&mut self) {
        self.framed = true;
    }

    /// The connection closed with a code that is not `4401` while the page's token is `now`. Returns whether the link runs the
    /// session re-check now instead of reconnecting after the backoff (#657, ADR 0007 section 9).
    ///
    /// A revoke while the socket is down refuses every upgrade with `401`, which the browser reports as [`CLOSE_NO_FRAME`], so
    /// the close alone cannot tell it from a network that is down. The rule: [`REFUSED_RECHECK_AFTER`] closes in a row, each
    /// with [`CLOSE_NO_FRAME`] on a connection that received no frame, start the re-check (the count starts over at its answer). Any
    /// other close, or a frame, starts the count over; while a re-check runs nothing counts. Each refused close waits at least
    /// the `Retry-After` floor, and a valid answer reconnects after the backoff too (`Recovery::ReconnectAfterBackoff`), so a re-check
    /// runs at most once per `REFUSED_RECHECK_AFTER` of those waits. The close that starts the re-check does not wait or advance
    /// the failure count itself: the link's backoff wait after the answer (`Backoff::on_close`) does, once, so each refused
    /// close grows the count exactly once.
    pub fn on_retry_close(&mut self, code: u16, now: Option<&str>) -> bool {
        if self.rechecking {
            return false;
        }
        if code != CLOSE_NO_FRAME || self.framed {
            self.refused = 0;
            return false;
        }
        self.refused = self.refused.saturating_add(1);
        if self.refused < REFUSED_RECHECK_AFTER {
            return false;
        }
        // The count starts over when the re-check answers (`Identity::on_recheck`); nothing counts while it runs.
        self.cause = RecheckCause::Refused;
        self.begin_recheck(now);
        true
    }

    /// The connection closed with `4401` while the page's token is `now`.
    ///
    /// A page that is not signed in, or whose token is the one the connection was opened under, ends: nothing newer exists
    /// that the revoke could have missed. Any other token is a re-check.
    pub fn on_revoke(&mut self, now: Option<&str>) -> Revoke {
        if self.rechecking {
            return Revoke::Wait;
        }
        match now {
            None => Revoke::EndSession,
            Some(token) if self.opened_under.as_deref() == Some(token) => Revoke::EndSession,
            Some(_) => {
                self.cause = RecheckCause::Revoked;
                self.begin_recheck(now);
                Revoke::Recheck
            }
        }
    }

    /// A re-check starts (the first one, from [`Identity::on_revoke`] or [`Identity::on_retry_close`], which set its
    /// [`RecheckCause`], or a retry after [`Recovery::Backoff`], which keeps it) while the page's token is `now`.
    pub fn begin_recheck(&mut self, now: Option<&str>) {
        self.rechecking = true;
        self.rechecked_under = now.map(str::to_owned);
    }

    /// Whether the page's token `now` is a token the page got after the last re-check started. A `401` answers the session the
    /// re-check was made under, so when this is true after [`Recovery::Ended`] the page may hold a newer sign-in that the `401`
    /// did not end: the link reconnects under `now`, and that connection's own `4401` decides.
    pub fn moved_since_recheck(&self, now: Option<&str>) -> bool {
        now.is_some() && now != self.rechecked_under.as_deref()
    }

    /// The re-check answered.
    pub fn on_recheck(&mut self, result: Recheck) -> Recovery {
        self.rechecking = false;
        self.refused = 0;
        match result {
            Recheck::Active => match self.cause {
                RecheckCause::Revoked => Recovery::Reconnect,
                RecheckCause::Refused => Recovery::ReconnectAfterBackoff,
            },
            Recheck::Unauthenticated => Recovery::Ended,
            Recheck::Failed => Recovery::Backoff,
        }
    }
}

/// What a live tile does at an auth end (a `401`, or the stream's auth end), from [`TileAuthEnd::begin`] (#662).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileAuth {
    /// The connection was opened under the session the page has now (or the page has none): end the session
    /// (`SessionState::after_unauthenticated_from`) and stop the tile.
    EndSession,
    /// The page's token moved on since the connection opened (a same-session CSRF refresh, or another tab's newer sign-in):
    /// re-check the session with the hooked client (`session::recheck_session`) and let [`TileAuthEnd::on_recheck`] decide.
    Recheck,
}

/// What the tile does after a re-check, from [`TileAuthEnd::on_recheck`] (#662).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileNext {
    /// Connect again, under the token the page has now: an auth end of that connection is [`TileAuth::EndSession`], so this
    /// cannot loop.
    Reconnect,
    /// The session is over (the hooked client ended it): stop the tile.
    Over,
    /// The re-check failed: wait a backoff delay, call [`TileAuthEnd::recheck_again`] and re-check.
    Again,
}

/// A live tile's decision at an auth end, over [`Identity`] (the event socket's rule of #653, reused: a tile has no next call
/// of its own, so it re-checks the session the same way). Pure; `player::auth_ended` drives it. One value per auth end.
#[derive(Debug, Clone, Default)]
pub struct TileAuthEnd {
    identity: Identity,
}

impl TileAuthEnd {
    /// An auth end of a connection opened under `opened_under` while the page's token is `now`. [`TileAuth::Recheck`] has
    /// started the re-check under `now`.
    pub fn begin(opened_under: Option<&str>, now: Option<&str>) -> (Self, TileAuth) {
        let mut identity = Identity::new();
        identity.on_connect(opened_under);
        // A fresh identity is not re-checking, so `Wait` cannot happen; it would only mean "do nothing yet" and a re-check
        // that already runs is the one the caller has.
        let auth = match identity.on_revoke(now) {
            Revoke::EndSession => TileAuth::EndSession,
            Revoke::Recheck | Revoke::Wait => TileAuth::Recheck,
        };
        (Self { identity }, auth)
    }

    /// The re-check answered while the page's token is `now`.
    pub fn on_recheck(&mut self, result: Recheck, now: Option<&str>) -> TileNext {
        match self.identity.on_recheck(result) {
            Recovery::Reconnect | Recovery::ReconnectAfterBackoff => TileNext::Reconnect,
            // The `401` answers the session the re-check was made under: a token newer than that belongs to a newer sign-in
            // it did not end, and the next connection's own auth end decides.
            Recovery::Ended if self.identity.moved_since_recheck(now) => TileNext::Reconnect,
            Recovery::Ended => TileNext::Over,
            Recovery::Backoff => TileNext::Again,
        }
    }

    /// The re-check runs again after [`TileNext::Again`] and its backoff, under the page's token `now`.
    pub fn recheck_again(&mut self, now: Option<&str>) {
        self.identity.begin_recheck(now);
    }
}

/// The reconnect failure count, and the rule that resets it. Pure: the caller passes the time and the jitter.
#[derive(Debug, Clone, Default)]
pub struct Backoff {
    failures: u32,
    /// When the open connection first synced.
    synced_at: Option<i64>,
}

impl Backoff {
    /// A backoff at its first step.
    pub fn new() -> Self {
        Self::default()
    }

    /// A connection is being opened.
    pub fn on_connect(&mut self) {
        self.synced_at = None;
    }

    /// A snapshot completed at `now_ms`. Only the first on a connection counts: a `resync` does not restart the clock.
    pub fn on_snapshot(&mut self, now_ms: i64) {
        self.synced_at.get_or_insert(now_ms);
    }

    /// The connection closed at `now_ms`: the delay before the next attempt, milliseconds.
    ///
    /// The failure count starts over first if the close was not one the server asked for (`server_asked`, see [`CloseAction`]),
    /// the connection reached a snapshot and it stayed up at least [`STABLE_MS`] after it (a clock that went backwards is not
    /// stability). The delay is the jittered step of [`reconnect_delay_ms`], raised to [`retry_after_floor_ms`] when the
    /// connection never reached a snapshot (it was refused, as the browser sees an upgrade answered `429` or `503`, or it
    /// died before `hello`) or the server asked for the close (`1013`): the server's `Retry-After: 5` (ADR 0007 section 9),
    /// which a browser cannot read. A network outage meets this floor too, and that is fine.
    pub fn on_close(&mut self, server_asked: bool, now_ms: i64, jitter: u32) -> u32 {
        let synced = self.synced_at;
        let stable = synced.is_some_and(|at| now_ms.saturating_sub(at) >= STABLE_MS);
        if !server_asked && stable {
            self.failures = 0;
        }
        self.synced_at = None;
        let mut delay = reconnect_delay_ms(self.failures, jitter);
        if server_asked || synced.is_none() {
            delay = delay.max(retry_after_floor_ms(jitter));
        }
        self.failures = self.failures.saturating_add(1);
        delay
    }
}

#[cfg(test)]
#[path = "event_stream_tests.rs"]
mod tests;
