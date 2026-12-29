//! Motion on the live grid (task #326): which cameras have motion now, which had some lately, and in what order the tiles
//! go. Pure: the wasm side feeds events in (the listing, the event socket's snapshot and its event messages) and reads
//! states and lists out, so every rule here is tested natively with a fixed `now` (TEST-5).
//!
//! * **Active**: the camera has an open event. The tile is outlined red and keeps its live stream.
//! * **Recent**: no open event, and the latest event ended less than the user's window ago (`recent_motion_minutes`).
//!   The tile is outlined amber and loops the camera's recap (ADR 0008 section 10) at the user's recap speed. The window
//!   boundary is exclusive: an event that ended exactly one window ago is idle. An end ahead of `now` (the server's
//!   clock a little ahead of the browser's) counts as recent.
//! * **Idle**: neither.
//!
//! The tile order is active, then recent, then the pinned order, then the registry order ([`crate::tiles::order`]). Within
//! the active and the recent group the newest comes first (the newest open event's start, the latest end); equal times
//! are ordered by camera id, so the order never depends on the arrival order of events.
//!
//! **Merging.** An event's end is final: once an event is known closed no later message reopens it, so a listing that
//! was read before a live close and answers after it cannot undo the close, and a replayed `opened` cannot either.
//!
//! **False alarms** (ADR 0017 section 7, #829). An event judged to be a false alarm is held and counts for nothing: no outline, no
//! place, no recap, no mark on the timeline. An event that arrives live while it is being judged waits for its verdict
//! ([`MotionStore::take_live`], [`MotionStore::reveal`]) and until then is only on the timeline; after the wait it counts as
//! any other, but has no recap. Everything is worked out from the events held, so a tile whose event becomes a false alarm is
//! back where its other events put it, and one whose event turns out real acts as for a new event. The later verdict of two copies
//! wins (`crate::verdict`). A verdict missed while the socket was away is learnt from the listing. That leaves false
//! alarms out, so an event it does not have is looked up among them, and leaves the tile only if it is there
//! ([`MotionStore::take_listing`], [`MotionStore::take_false_alarms`]).
//!
//! **Recap.** The tile's recap is keyed to the camera's latest *eligible* closed event (ADR 0008 section 10: `stopped`,
//! `max_duration` and `source_lost` are; `restart` and `abandoned` are not, and an unknown reason is treated as not) that ended
//! inside the user's window and inside the server's recap window ([`MotionStore::recap_window_ms`]: the server's
//! `recap.window_secs` from the capabilities document, [`RECAP_WINDOW_FALLBACK_MS`] when unknown; the user's window can be up to
//! 120 minutes). With no such event the tile is amber with its live
//! picture and `data-recap="none"`: no recap is asked for.
//!
//! **Recap slots.** At most [`MAX_RECAP_TILES`] tiles hold a recap. The slots go to cameras that are on the grid (the lists are
//! built with [`MotionStore::lists_on`]), have a [`MotionStore::recap_event`] and whose event has not been given up on
//! ([`RecapLedger`]); a tile that cannot hold a recap never takes a slot from one that can.
//!
//! **Retry state per event.** What a tile has learnt about asking for one event's recap (how many times it failed, when it may
//! ask again, that it gave up) is kept per `(camera, event)` in the [`RecapLedger`], not per tile or per slot, so a tile that
//! leaves the top four and comes back keeps its failures, its cooldown and its give-up.
//!
//! **Bounds.** At most [`MAX_CAMERAS`] cameras and [`MAX_EVENTS_PER_CAMERA`] events per camera are held; the closed event
//! that ended first goes first, then the open one that started first; false alarms go before all others. A camera id
//! over [`MAX_CAMERA_ID_BYTES`] is not held.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use crate::api::types::{CameraDto, EventDto, EventList};
use crate::event_stream::Step;
use crate::preferences::Field;
use crate::timeline::{Notice, rfc3339};
use crate::verdict::Verdict;

/// The recent-motion window when no preference says otherwise, minutes (the server's default, 10).
pub const DEFAULT_RECENT_MINUTES: u32 = 10;
/// The recap speed when no preference says otherwise (the server's default, 2).
pub const DEFAULT_RECAP_SPEED: u32 = 2;
/// The range of the recent-motion preference; a value outside is clamped.
pub const MINUTES_RANGE: (u32, u32) = Field::RecentMotionMinutes.range();
/// The range of the recap speed preference; a value outside is clamped.
pub const SPEED_RANGE: (u32, u32) = Field::RecapSpeed.range();
/// The most events held for one camera.
pub const MAX_EVENTS_PER_CAMERA: usize = 32;
/// The most cameras held.
pub const MAX_CAMERAS: usize = 512;
/// The longest camera id held, bytes.
pub const MAX_CAMERA_ID_BYTES: usize = 128;
/// The most tiles that hold a recap at once. A recap is a clip of up to 30 s held in memory (ADR 0008 section 10: about
/// 32 MB at the highest bitrate), so this bounds the page's memory for recaps.
pub const MAX_RECAP_TILES: usize = 4;
/// The page size of the listing, newest first.
pub const LIST_LIMIT: u32 = 100;
/// The most pages the listing reads: `LIST_MAX_PAGES * LIST_LIMIT` (1,000) events, the most the page holds in memory for the
/// two hours of [`LIST_SPAN_MS`]. When the server still has a cursor after the last page, the rest of the window is not read:
/// the cameras whose events are only there load as idle, and the page writes one log line saying so ([`NextPage::Capped`]).
pub const LIST_MAX_PAGES: u32 = 10;
/// The longest cursor the page sends back (the server refuses more than 256 bytes). A longer one ends the listing as capped.
pub const MAX_CURSOR_BYTES: usize = 256;
/// The most `(camera, event)` pairs the [`RecapLedger`] holds: every event the store can hold (512 cameras of 32 events is
/// 16,384) is more than a page ever asks for, so the cap is 1,024 and the least recently written cooldown goes first ([`RecapLedger`]).
pub const MAX_LEDGER_ENTRIES: usize = 1024;
/// How far back the listing reaches: the longest recent-motion window a preference allows (120 minutes), which also covers
/// the hour of the full-screen timeline, so the listing never depends on whether the preferences have arrived.
pub const LIST_SPAN_MS: i64 = 120 * 60_000;

/// The server's recap window when the page does not know it, milliseconds: the default of `recap.window_secs` (600, ADR 0008
/// section 10). The page reads the configured value from `limits.recap_window_secs` of the capabilities document (#618,
/// [`MotionStore::set_recap_window_secs`]) and uses this only while that is missing or invalid, or until the document has
/// answered. An event that ended longer ago than the window is not asked for (a server set shorter answers `404`, which is final).
pub const RECAP_WINDOW_FALLBACK_MS: i64 = 600_000;
/// How long a tile waits before asking for its recap again, milliseconds, after an answer that asking again can change: `425`
/// (the event's recording is not indexed yet, up to 240 s, ADR 0008 section 10) or a busy or failing server. Any other refusal
/// (`404`, `403`, `400`, `422`, `413`) is final for the event and not asked again ([`recap_is_asked_again`]).
pub const RECAP_RETRY_MS: u32 = 30_000;
/// How many times a tile asks again for one event's recap: 8 times 30 s covers the 240 s of the known limitation.
pub const RECAP_RETRIES: u32 = 8;

/// How long a tile waits before it asks for the recap of an event that the socket has just made eligible, milliseconds. The
/// server tells the socket before it writes its store (normally 50 ms before), and the recap is cut from the store: asked at once
/// it would be refused for good, or be that of an older event.
pub const RECAP_SETTLE_MS: u64 = 1_000;

const MS_PER_MINUTE: i64 = 60_000;

/// What a tile shows about motion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Motion {
    /// An event is open.
    Active,
    /// The latest event ended within the window.
    Recent,
    /// Neither.
    Idle,
}

impl Motion {
    /// The value of `data-motion`.
    pub const fn attribute(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Recent => "recent",
            Self::Idle => "idle",
        }
    }
}

/// The recent-motion window in milliseconds for a preference of `minutes`, clamped to the preference's range; 0 (never
/// sent by the server) is the default.
pub fn window_ms(minutes: u32) -> i64 {
    let minutes = if minutes == 0 {
        DEFAULT_RECENT_MINUTES
    } else {
        minutes.clamp(MINUTES_RANGE.0, MINUTES_RANGE.1)
    };
    i64::from(minutes).saturating_mul(MS_PER_MINUTE)
}

/// The recap speed for a preference, clamped to the preference's range; 0 (never sent by the server) is the default.
pub fn recap_speed(speed: u32) -> u32 {
    if speed == 0 {
        DEFAULT_RECAP_SPEED
    } else {
        speed.clamp(SPEED_RANGE.0, SPEED_RANGE.1)
    }
}

/// Whether an event that ended at `end_ms` is recent at `now_ms` for a window of `window_ms`: strictly inside the window.
pub fn is_recent(end_ms: i64, now_ms: i64, window_ms: i64) -> bool {
    now_ms.saturating_sub(end_ms) < window_ms
}

/// How long to wait before asking again for a recap that failed `failures` times in a row (1 for the first), or `None` to
/// stop asking for this event's recap.
pub const fn recap_retry_delay_ms(failures: u32) -> Option<u32> {
    if failures >= 1 && failures <= RECAP_RETRIES {
        Some(RECAP_RETRY_MS)
    } else {
        None
    }
}

/// Whether a recap that came to `notice` is asked for again (after [`RECAP_RETRY_MS`], at most [`RECAP_RETRIES`] times): the
/// event is not indexed yet (`425`), or the server stayed busy or failed after the fetch's own `Retry-After` retries. A `404`,
/// a refusal for good, an oversized clip and a superseded request are final.
pub const fn recap_is_asked_again(notice: Notice) -> bool {
    matches!(notice, Notice::NotIndexed | Notice::Busy | Notice::Failed)
}

/// Whether the server serves a recap of an event that closed for `end_reason` (`EndReason::recap_eligible`, ADR 0008
/// section 10). Anything else, including a reason this page does not know, is not.
pub fn recap_eligible(end_reason: Option<&str>) -> bool {
    matches!(end_reason, Some("stopped" | "max_duration" | "source_lost"))
}

/// What the page does with the next page of the listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NextPage {
    /// Read the page after this cursor.
    Read(String),
    /// The listing is complete (the server has no more).
    Done,
    /// The bound ([`LIST_MAX_PAGES`], or an over-long cursor) stopped the listing with events left unread: the page logs it and
    /// the cameras whose events are only in the unread part load as idle.
    Capped,
}

/// What to do after `pages_read` pages (at least 1) with `next_cursor` the last answer's cursor. Pure, so the bound is tested at
/// -1, exact and +1.
pub fn next_page(pages_read: u32, next_cursor: Option<&str>) -> NextPage {
    match next_cursor {
        None | Some("") => NextPage::Done,
        Some(c) if pages_read >= LIST_MAX_PAGES || c.len() > MAX_CURSOR_BYTES => NextPage::Capped,
        Some(c) => NextPage::Read(c.to_owned()),
    }
}

/// One listing read: the query of each page, the pages taken so far ([`LIST_MAX_PAGES`] of [`LIST_LIMIT`] at most) and what to log
/// at its end. Pure: the page's async loop is a thin driver that asks [`ListingRead::query`], sends it, and hands the answer to
/// [`ListingRead::accept`] until that says stop, so the decisions are tested natively.
///
/// The first page's query is built once, from the clock at that moment, and kept: the server binds a cursor to the filter it was
/// issued for (`from` included), so every later page repeats the first page's pairs and adds only the cursor, passed back as it
/// came (as `recent.rs` does). A clock read per page would make page 2 a `400`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListingRead {
    pages: u32,
    events: Vec<EventDto>,
    capped: bool,
    /// The number of the page that failed after at least one page was read.
    failed_page: Option<u32>,
    /// The first page's query, fixed for the whole listing.
    base: Option<Vec<(&'static str, String)>>,
    /// The cursor the last page answered with.
    cursor: Option<String>,
}

impl ListingRead {
    /// Nothing read yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// The query of the next page. The first call reads `now_ms` (see [`list_pairs`]) and fixes the query for the listing; later
    /// calls ignore the clock and add the last page's cursor. `None` only if the date cannot be written (nothing is read).
    pub fn query(&mut self, now_ms: i64) -> Option<Vec<(&'static str, String)>> {
        if self.base.is_none() {
            self.base = Some(list_pairs(now_ms)?);
        }
        let mut pairs = self.base.clone()?;
        if let Some(cursor) = &self.cursor {
            pairs.push(("cursor", cursor.clone()));
        }
        Some(pairs)
    }

    /// Takes one page's answer; `true` means read the next page. A page that failed ends the read and the pages before it are
    /// kept; one that fails after the first is remembered for [`ListingRead::warning`]. The error is not inspected: the client
    /// has handled it (a `401` already ended the session).
    pub fn accept<E>(&mut self, result: Result<EventList, E>) -> bool {
        let Ok(list) = result else {
            if self.pages > 0 {
                self.failed_page = Some(self.pages.saturating_add(1));
            }
            return false;
        };
        matches!(self.take(list), NextPage::Read(_))
    }

    /// Takes one page and says what to read next. The events kept are bounded by the listing's own bound
    /// (`LIST_MAX_PAGES * LIST_LIMIT`), whatever the server sends.
    pub fn take(&mut self, list: EventList) -> NextPage {
        self.pages = self.pages.saturating_add(1);
        let room = usize::try_from(LIST_MAX_PAGES.saturating_mul(LIST_LIMIT))
            .unwrap_or(usize::MAX)
            .saturating_sub(self.events.len());
        self.events.extend(list.events.into_iter().take(room));
        let next = next_page(self.pages, list.next_cursor.as_deref());
        self.capped = next == NextPage::Capped;
        self.cursor = match &next {
            NextPage::Read(c) => Some(c.clone()),
            NextPage::Done | NextPage::Capped => None,
        };
        next
    }

    /// Whether every event of the window was read: the bound left nothing out, and no page failed (its cursor would be left).
    const fn complete(&self) -> bool {
        self.pages > 0 && !self.capped && self.cursor.is_none()
    }

    /// The read that asks for the false alarms of the same time, to look up `omitted` in; `None` when there is nothing to look up.
    pub fn false_alarms(&self, omitted: &BTreeSet<u64>) -> Option<Self> {
        if omitted.is_empty() {
            return None;
        }
        let mut base = self.base.clone()?;
        base.push(("show", "filtered".to_owned()));
        Some(Self {
            base: Some(base),
            ..Self::default()
        })
    }

    /// The number of pages taken.
    pub const fn pages(&self) -> u32 {
        self.pages
    }

    /// Whether the bound stopped the listing with events left unread.
    pub const fn capped(&self) -> bool {
        self.capped
    }

    /// The one console `warn` line the listing's end calls for: the bound was hit, or a page after the first failed (naming it).
    /// A first page that failed is not a warning (the store is left as it is and the next listing tries again).
    pub fn warning(&self) -> Option<String> {
        if let Some(page) = self.failed_page {
            return Some(format!(
                "motion listing: page {page} failed; the pages before it are kept and the cameras whose events are only in the rest show as idle"
            ));
        }
        self.capped.then(|| {
            "motion listing: more events than the page reads; the cameras whose events are only in the rest show as idle"
                .to_owned()
        })
    }

    /// The events to apply: `None` when no page was read (the store is left as it is), else every event of the pages read,
    /// newest first as the pages came.
    pub fn into_result(self) -> Option<Vec<EventDto>> {
        (self.pages > 0).then_some(self.events)
    }

    /// The events read, newest first as the pages came.
    pub fn into_events(self) -> Vec<EventDto> {
        self.events
    }
}

/// What a tile is told about asking for an event's recap ([`RecapLedger::ask`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    /// Ask now.
    Now,
    /// Wait this many milliseconds more (the cooldown the last failure started).
    Wait(u64),
    /// The event was given up on: never ask.
    Never,
}

/// What a failed recap asks of the tile ([`RecapLedger::fail`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// Ask again after this many milliseconds.
    Retry(u32),
    /// Given up on: the event's recap is not asked for again.
    GaveUp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Attempts {
    failures: u32,
    /// The monotonic millisecond count before which the event is not asked for again.
    retry_at: u64,
}

/// What the page has learnt about asking for each event's recap, per `(camera, event id)` and bounded by [`MAX_LEDGER_ENTRIES`].
/// The retry decision lives here and not in the tile, so it survives a tile losing and regaining a recap slot. Times are a
/// monotonic millisecond count the caller passes in (`performance.now()`, never the wall clock: P5).
///
/// **Bound.** At the cap the entry being written is never the one dropped (a long event that has just closed has a low id, and
/// its fresh give-up or cooldown is the decision the tile needs next). The victim is a cooldown before a give-up (a cooldown
/// only delays a retry the schedule bounds; a give-up forgotten means asking again for a recap refused for good), and the least
/// recently written of its kind. The page also drops, when it lists, the entries whose event has left the recap window
/// ([`RecapLedger::retain`]), so a give-up for an event that can still be asked for is not crowded out by old ones.
///
/// Residual: the ledger is per page load; a reload starts every event again, which costs at most the schedule's nine requests
/// per event. If more than [`MAX_LEDGER_ENTRIES`] events inside the window fail, the least recently written cooldown (and, with
/// none left, give-up) is forgotten and that event is asked again, which costs at most the schedule's nine requests.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecapLedger {
    attempts: BTreeMap<(String, u64), Attempts>,
    gave_up: BTreeSet<(String, u64)>,
    /// When each entry was last written (a counter, not a time), for the eviction order.
    written: BTreeMap<(String, u64), u64>,
    writes: u64,
}

impl RecapLedger {
    /// An empty ledger.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether to ask for `(camera, event)` at `now_ms` (monotonic).
    pub fn ask(&self, camera: &str, event: u64, now_ms: u64) -> Ask {
        let key = (camera.to_owned(), event);
        if self.gave_up.contains(&key) {
            return Ask::Never;
        }
        match self.attempts.get(&key) {
            Some(a) if a.retry_at > now_ms => Ask::Wait(a.retry_at.saturating_sub(now_ms)),
            _ => Ask::Now,
        }
    }

    /// Puts the next ask for `(camera, event)` off by [`RECAP_SETTLE_MS`]: the socket has just made it eligible. A longer wait
    /// after a failure goes on.
    pub fn defer(&mut self, camera: &str, event: u64, now_ms: u64) {
        let key = (camera.to_owned(), event);
        if self.gave_up.contains(&key) {
            return;
        }
        let attempts = self.attempts.entry(key.clone()).or_default();
        attempts.retry_at = attempts
            .retry_at
            .max(now_ms.saturating_add(RECAP_SETTLE_MS));
        self.touch(&key);
        self.enforce_cap(&key);
    }

    /// Records a failed ask at `now_ms`. `retry` is [`recap_is_asked_again`] of the notice. The failure count is this event's, over
    /// every tile life it has had.
    pub fn fail(&mut self, camera: &str, event: u64, retry: bool, now_ms: u64) -> Failure {
        let key = (camera.to_owned(), event);
        let failures = self
            .attempts
            .get(&key)
            .map_or(0, |a| a.failures)
            .saturating_add(1);
        let delay = if retry {
            recap_retry_delay_ms(failures)
        } else {
            None
        };
        let Some(delay) = delay else {
            self.give_up(camera, event);
            return Failure::GaveUp;
        };
        self.attempts.insert(
            key.clone(),
            Attempts {
                failures,
                retry_at: now_ms.saturating_add(u64::from(delay)),
            },
        );
        self.touch(&key);
        self.enforce_cap(&key);
        Failure::Retry(delay)
    }

    /// Gives up on `(camera, event)` for good (a recap the browser cannot play, or the schedule is spent).
    pub fn give_up(&mut self, camera: &str, event: u64) {
        let key = (camera.to_owned(), event);
        self.attempts.remove(&key);
        self.gave_up.insert(key.clone());
        self.touch(&key);
        self.enforce_cap(&key);
    }

    /// Forgets `(camera, event)`: its recap was fetched.
    pub fn succeeded(&mut self, camera: &str, event: u64) {
        let key = (camera.to_owned(), event);
        self.attempts.remove(&key);
        self.gave_up.remove(&key);
        self.written.remove(&key);
    }

    /// Keeps the entries `keep(camera, event)` says yes to, and drops the rest. The page calls it when it lists, with "the event
    /// is still in the store and inside the recap window" ([`MotionStore::recap_candidate`]).
    pub fn retain(&mut self, mut keep: impl FnMut(&str, u64) -> bool) {
        self.attempts.retain(|(c, id), _| keep(c, *id));
        self.gave_up.retain(|(c, id)| keep(c, *id));
        let (attempts, gave_up) = (&self.attempts, &self.gave_up);
        self.written
            .retain(|k, _| attempts.contains_key(k) || gave_up.contains(k));
    }

    fn touch(&mut self, key: &(String, u64)) {
        self.writes = self.writes.saturating_add(1);
        self.written.insert(key.clone(), self.writes);
    }

    /// The events given up on, for [`MotionStore::recap_key`].
    pub const fn gave_up(&self) -> &BTreeSet<(String, u64)> {
        &self.gave_up
    }

    /// Whether `(camera, event)` was given up on.
    pub fn is_given_up(&self, camera: &str, event: u64) -> bool {
        self.gave_up.contains(&(camera.to_owned(), event))
    }

    /// How many failures `(camera, event)` has had (0 once given up: the count is no longer needed).
    pub fn failures(&self, camera: &str, event: u64) -> u32 {
        self.attempts
            .get(&(camera.to_owned(), event))
            .map_or(0, |a| a.failures)
    }

    /// The number of entries held.
    pub fn len(&self) -> usize {
        self.attempts.len().saturating_add(self.gave_up.len())
    }

    /// Whether nothing is held.
    pub fn is_empty(&self) -> bool {
        self.attempts.is_empty() && self.gave_up.is_empty()
    }

    /// Drops entries until at most [`MAX_LEDGER_ENTRIES`] remain, never `keep` (the entry just written): the least recently
    /// written cooldown first, then the least recently written give-up.
    fn enforce_cap(&mut self, keep: &(String, u64)) {
        while self.len() > MAX_LEDGER_ENTRIES {
            let oldest = |keys: &mut dyn Iterator<Item = &(String, u64)>| {
                keys.filter(|k| *k != keep)
                    .min_by_key(|k| self.written.get(*k).copied().unwrap_or(0))
                    .cloned()
            };
            if let Some(victim) = oldest(&mut self.attempts.keys()) {
                self.attempts.remove(&victim);
                self.written.remove(&victim);
            } else if let Some(victim) = oldest(&mut self.gave_up.iter()) {
                self.gave_up.remove(&victim);
                self.written.remove(&victim);
            } else {
                break;
            }
        }
    }
}

/// The value of a tile's `data-recap`: the player's status, except that a tile whose event was given up on says `gave-up`
/// (the player has let go of the tile by then, so its own status is `none`, or `failed` for the moment before).
pub fn recap_attribute(status: RecapStatus, given_up: bool) -> &'static str {
    if given_up && matches!(status, RecapStatus::None | RecapStatus::Failed) {
        "gave-up"
    } else {
        status.attribute()
    }
}

/// What a tile that must wait before it asks shows, after `failures` failed asks: a first ask that was put off has not failed.
pub const fn waiting_status(failures: u32) -> RecapStatus {
    if failures == 0 {
        RecapStatus::Loading
    } else {
        RecapStatus::Failed
    }
}

/// Where a tile's recap loop is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecapStatus {
    /// No recap is wanted or held.
    None,
    /// The recap is waiting for its turn or on its way.
    Loading,
    /// The recap loops.
    Playing,
    /// The recap is held but not playing (the tile is out of view, the page is hidden or the full-screen view covers it).
    Paused,
    /// The recap failed in a way asking again can change (not indexed yet, a busy server): the tile keeps its live picture and
    /// asks again after [`RECAP_RETRY_MS`]. An event given up on shows `gave-up` instead ([`recap_attribute`]).
    Failed,
}

impl RecapStatus {
    /// The value of `data-recap`.
    pub const fn attribute(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Loading => "loading",
            Self::Playing => "playing",
            Self::Paused => "paused",
            Self::Failed => "failed",
        }
    }

    /// Whether the recap video is shown (over the live picture): only while it holds a recap.
    pub const fn shows_recap(self) -> bool {
        matches!(self, Self::Playing | Self::Paused)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Tracked {
    started: i64,
    ended: Option<i64>,
    /// Closed for a reason whose recap the server serves ([`recap_eligible`]).
    eligible: bool,
    verdict: Verdict,
    /// It arrived live and waits for its verdict.
    waiting: bool,
}

impl Tracked {
    fn of(event: &EventDto) -> Self {
        Self {
            started: event.started_at,
            ended: event.ended_at,
            eligible: event.ended_at.is_some() && recap_eligible(event.end_reason.as_deref()),
            verdict: Verdict::of(event),
            waiting: false,
        }
    }

    /// Takes another copy of the event: the end is final, the later verdict stays and ends the wait.
    fn take(&mut self, copy: Self) {
        if self.ended.is_none() {
            self.ended = copy.ended;
            self.eligible = copy.eligible;
        }
        self.verdict = self.verdict.later(copy.verdict);
        self.waiting &= self.verdict == Verdict::Pending;
    }

    /// Whether the event counts for the tile.
    const fn counts(&self) -> bool {
        !self.waiting && !self.verdict.is_filtered()
    }

    /// Whether the server cuts a recap of it.
    const fn has_recap(&self) -> bool {
        self.eligible && self.verdict.recap_eligible()
    }
}

/// What the page does after a live event ([`MotionStore::take_live`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Told {
    /// The event now begins to wait for its verdict: call [`MotionStore::reveal`] when the wait is over.
    pub waits: bool,
    /// The event has just become one with a recap: call [`RecapLedger::defer`].
    pub recap: bool,
}

/// One event on the full-screen timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Marker {
    /// The event's id: two events of different kinds can start at the same time, so the start alone is not a key.
    pub id: u64,
    /// Its start, UTC Unix milliseconds.
    pub start: i64,
    /// Its end (`now` while open), UTC Unix milliseconds.
    pub end: i64,
}

/// The events the grid knows, per camera, bounded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MotionStore {
    cameras: BTreeMap<String, BTreeMap<u64, Tracked>>,
    /// The server's recap window, seconds, as the capabilities document gave it (validated by the caller); `None` until known.
    recap_window_secs: Option<u32>,
}

/// The latest closed event of a camera inside the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecentEvent {
    /// Its id.
    pub id: u64,
    /// Its start, UTC Unix milliseconds.
    pub started_at: i64,
    /// Its end, UTC Unix milliseconds.
    pub ended_at: i64,
}

/// The cameras with motion, each list in the order the grid shows them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lists {
    /// Cameras with an open event.
    pub active: Vec<String>,
    /// Cameras with no open event whose latest event ended within the window.
    pub recent: Vec<String>,
}

impl MotionStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the server's recap window from `limits.recap_window_secs` of the capabilities document (#618): `None` (not known, or
    /// not valid) goes back to [`RECAP_WINDOW_FALLBACK_MS`]. A zero is not a window and is treated as `None`.
    pub fn set_recap_window_secs(&mut self, secs: Option<u32>) {
        self.recap_window_secs = secs.filter(|s| *s > 0);
    }

    /// The server's recap window in milliseconds: what the capabilities document said, else [`RECAP_WINDOW_FALLBACK_MS`].
    pub fn recap_window_ms(&self) -> i64 {
        self.recap_window_secs
            .map_or(RECAP_WINDOW_FALLBACK_MS, |s| {
                i64::from(s).saturating_mul(1000)
            })
    }

    /// Takes one event (from the listing or the socket): new events are added, a known event is closed if the message
    /// says so and never reopened. Returns whether the event is held (a camera id out of bounds, or a camera over
    /// the cap, is not).
    pub fn apply(&mut self, event: &EventDto) -> bool {
        let id = event.camera.as_str();
        if id.is_empty() || id.len() > MAX_CAMERA_ID_BYTES {
            return false;
        }
        if !self.cameras.contains_key(id) && self.cameras.len() >= MAX_CAMERAS {
            return false;
        }
        let events = self.cameras.entry(event.camera.clone()).or_default();
        let copy = Tracked::of(event);
        match events.get_mut(&event.id) {
            Some(held) if held.started == copy.started => held.take(copy),
            // Not held, or another event: a server that was set back to an older store gives ids out again.
            _ => {
                events.insert(event.id, copy);
                evict(events);
            }
        }
        true
    }

    /// [`MotionStore::apply`] for an event the socket has just told. One that is being judged and was not known waits: it does not
    /// count until its verdict is there or the page ends the wait. (A snapshot and the listing show such an event at once.)
    pub fn take_live(&mut self, event: &EventDto) -> Told {
        let before = self
            .held_mut(&event.camera, event.id)
            .filter(|held| held.started == event.started_at)
            .copied();
        self.apply(event);
        let Some(held) = self.held_mut(&event.camera, event.id) else {
            return Told::default();
        };
        let waits = before.is_none() && held.verdict == Verdict::Pending;
        held.waiting |= waits;
        Told {
            waits,
            recap: held.has_recap() && !before.is_some_and(|b| b.has_recap()),
        }
    }

    /// The wait of an event for its verdict is over: it counts as it is.
    pub fn reveal(&mut self, camera: &str, event: u64) {
        if let Some(held) = self.held_mut(camera, event) {
            held.waiting = false;
        }
    }

    fn held_mut(&mut self, camera: &str, event: u64) -> Option<&mut Tracked> {
        self.cameras.get_mut(camera)?.get_mut(&event)
    }

    /// The closed events whose verdict is not known yet. Read before a listing is asked for, for [`MotionStore::take_listing`].
    pub fn unjudged_closes(&self) -> BTreeSet<u64> {
        self.cameras
            .values()
            .flatten()
            .filter(|(_, e)| e.ended.is_some() && e.verdict == Verdict::Pending)
            .map(|(id, _)| *id)
            .collect()
    }

    /// Takes what a listing read, all of it or part. `unjudged` is [`MotionStore::unjudged_closes`] from before it was asked for,
    /// `synced` as for [`MotionStore::apply_listing`]. Returns those of them that a complete listing leaves out and that are still
    /// not judged: they may be false alarms, which the listing never has, but also deleted or not stored yet. So they stay as they
    /// are, and the page asks for the false alarms ([`ListingRead::false_alarms`]).
    pub fn take_listing(
        &mut self,
        read: &ListingRead,
        unjudged: &BTreeSet<u64>,
        synced: bool,
    ) -> BTreeSet<u64> {
        self.apply_listing(&read.events, synced);
        if !read.complete() {
            return BTreeSet::new();
        }
        let listed: BTreeSet<u64> = read.events.iter().map(|e| e.id).collect();
        let still = self.unjudged_closes();
        unjudged
            .intersection(&still)
            .copied()
            .filter(|id| !listed.contains(id))
            .collect()
    }

    /// Takes the answer about the events `asked` for ([`MotionStore::take_listing`]): the ones that the server says are false alarms
    /// become that. Only the verdict counts, because a server that does not know the question may answer with other events. An
    /// event that is not in the answer stays as it is.
    pub fn take_false_alarms(&mut self, asked: &BTreeSet<u64>, read: &ListingRead) {
        for event in read.events.iter().filter(|e| asked.contains(&e.id)) {
            let copy = Tracked::of(event);
            if copy.verdict.is_filtered()
                && let Some(held) = self.held_mut(&event.camera, event.id)
                && held.started == copy.started
            {
                held.take(copy);
            }
        }
    }

    /// Takes the open events of a complete snapshot: an event held as open that the snapshot does not list has closed
    /// (or never existed) and is dropped, and the snapshot's events are applied. Returns whether one was dropped, in
    /// which case the page lists again to learn how it ended.
    pub fn apply_snapshot(&mut self, open: &[EventDto]) -> bool {
        let listed: BTreeSet<u64> = open.iter().map(|e| e.id).collect();
        let mut dropped = false;
        for events in self.cameras.values_mut() {
            events.retain(|id, held| {
                let keep = held.ended.is_some() || listed.contains(id);
                dropped |= !keep;
                keep
            });
        }
        self.cameras.retain(|_, events| !events.is_empty());
        for event in open {
            self.apply(event);
        }
        dropped
    }

    /// Takes a page of the events listing. While the socket is `synced` (its snapshot has arrived on this connection) the
    /// socket is the authority on what is open: an event the listing calls open that the socket does not know closed in the
    /// time between the listing's read and the snapshot, and taking it would hold the tile red for ever. Closed events are
    /// always taken. Before the snapshot an open event is taken, and the snapshot drops it if it is not open any more.
    pub fn apply_listing(&mut self, events: &[EventDto], synced: bool) {
        for event in events {
            if synced && event.ended_at.is_none() {
                continue;
            }
            self.apply(event);
        }
    }

    /// Takes what the event socket's session handed over. Returns whether this step alone shows that the page must list again: a
    /// snapshot that dropped an open event, or one the session flagged (`requery`: the socket may have missed closed events). The
    /// live page lists again after every snapshot, because the store cannot tell what was missed before the first one.
    pub fn apply_step(&mut self, step: &Step) -> bool {
        match step {
            Step::Nothing => false,
            Step::Event(event) => {
                self.apply(event);
                false
            }
            Step::Snapshot { open, requery } => self.apply_snapshot(open) || *requery,
        }
    }

    /// The number of cameras held.
    pub fn camera_count(&self) -> usize {
        self.cameras.len()
    }

    /// The number of events held for `camera`.
    pub fn event_count(&self, camera: &str) -> usize {
        self.cameras.get(camera).map_or(0, BTreeMap::len)
    }

    /// What `camera` shows at `now_ms`.
    pub fn state(&self, camera: &str, now_ms: i64, window_ms: i64) -> Motion {
        let Some(events) = self.cameras.get(camera) else {
            return Motion::Idle;
        };
        let counted = || events.values().filter(|e| e.counts());
        if counted().any(|e| e.ended.is_none()) {
            return Motion::Active;
        }
        match counted().filter_map(|e| e.ended).max() {
            Some(end) if is_recent(end, now_ms, window_ms) => Motion::Recent,
            _ => Motion::Idle,
        }
    }

    /// The cameras with motion at `now_ms`, newest first, equal times by camera id; every camera the store holds, on the grid or
    /// not. The grid uses [`MotionStore::lists_on`].
    pub fn lists(&self, now_ms: i64, window_ms: i64) -> Lists {
        self.lists_filtered(now_ms, window_ms, None)
    }

    /// [`MotionStore::lists`] for the cameras in `grid` only (the registry's ids). A camera removed from the registry in the last
    /// two hours is still in the events listing, and must not take a place, or a recap slot, no tile can use.
    pub fn lists_on(&self, now_ms: i64, window_ms: i64, grid: &BTreeSet<String>) -> Lists {
        self.lists_filtered(now_ms, window_ms, Some(grid))
    }

    fn lists_filtered(
        &self,
        now_ms: i64,
        window_ms: i64,
        grid: Option<&BTreeSet<String>>,
    ) -> Lists {
        let mut active: Vec<(Reverse<i64>, &str)> = Vec::new();
        let mut recent: Vec<(Reverse<i64>, &str)> = Vec::new();
        for (camera, events) in &self.cameras {
            if grid.is_some_and(|g| !g.contains(camera)) {
                continue;
            }
            let counted = || events.values().filter(|e| e.counts());
            let newest_open = counted()
                .filter(|e| e.ended.is_none())
                .map(|e| e.started)
                .max();
            if let Some(start) = newest_open {
                active.push((Reverse(start), camera));
                continue;
            }
            if let Some(end) = counted().filter_map(|e| e.ended).max()
                && is_recent(end, now_ms, window_ms)
            {
                recent.push((Reverse(end), camera));
            }
        }
        let sorted = |mut list: Vec<(Reverse<i64>, &str)>| {
            list.sort_unstable();
            list.into_iter()
                .map(|(_, camera)| camera.to_owned())
                .collect()
        };
        Lists {
            active: sorted(active),
            recent: sorted(recent),
        }
    }

    /// The latest closed event of `camera` that ended inside the window (the latest end, then the highest id).
    pub fn recent_event(&self, camera: &str, now_ms: i64, window_ms: i64) -> Option<RecentEvent> {
        self.cameras
            .get(camera)?
            .iter()
            .filter(|(_, e)| e.counts())
            .filter_map(|(id, e)| {
                e.ended.map(|ended_at| RecentEvent {
                    id: *id,
                    started_at: e.started,
                    ended_at,
                })
            })
            .max_by_key(|e| (e.ended_at, e.id))
            .filter(|e| is_recent(e.ended_at, now_ms, window_ms))
    }

    /// Where the full-screen view of `camera` starts when opened without a time: the start of the camera's latest event
    /// when it has no open event and one ended inside the window; `None` is live.
    pub fn fullscreen_start(&self, camera: &str, now_ms: i64, window_ms: i64) -> Option<i64> {
        if self.state(camera, now_ms, window_ms) != Motion::Recent {
            return None;
        }
        self.recent_event(camera, now_ms, window_ms)
            .map(|e| e.started_at)
    }

    /// The events of `camera` that overlap `from_ms..=to_ms`, in start order (then id); an open event ends at `now_ms`. False
    /// alarms are left out; what is being judged is not.
    pub fn markers(&self, camera: &str, from_ms: i64, to_ms: i64, now_ms: i64) -> Vec<Marker> {
        let Some(events) = self.cameras.get(camera) else {
            return Vec::new();
        };
        // The map is by id, so ties on the start stay in id order.
        let mut out: Vec<Marker> = events
            .iter()
            .filter(|(_, e)| !e.verdict.is_filtered())
            .map(|(id, e)| Marker {
                id: *id,
                start: e.started,
                end: e.ended.unwrap_or(now_ms),
            })
            .filter(|m| m.end >= from_ms && m.start <= to_ms)
            .collect();
        out.sort_by_key(|m| (m.start, m.end, m.id));
        out
    }

    /// The event whose recap the server serves for `camera` (its latest eligible closed event) when it ended inside the user's
    /// window and inside [`MotionStore::recap_window_ms`]: the latest end, then the highest id.
    ///
    /// **Latest end here, newest start there.** The server's `/recap` (`wardenlens-api` `clips.rs`) takes the eligible event with
    /// the newest *start* and the page asks for the camera's recap, not for an event. The two picks differ when an event that
    /// started earlier ended later (a long one around a short one). The page keys the recap to the latest end, because that is
    /// what makes the camera recent ([`MotionStore::state`]). What this costs, at most: the loop can show the newest-starting
    /// event's recap while the key names the latest-ending one, and one extra fetch is made when a close changes the key
    /// without changing the server's pick. Both are of the same camera and inside the window; the key is only the trigger of
    /// a fetch, never a claim about the clip's content.
    pub fn recap_event(&self, camera: &str, now_ms: i64, window_ms: i64) -> Option<RecentEvent> {
        let window = window_ms.min(self.recap_window_ms());
        self.cameras
            .get(camera)?
            .iter()
            .filter(|(_, e)| e.has_recap())
            .filter_map(|(id, e)| {
                e.ended.map(|ended_at| RecentEvent {
                    id: *id,
                    started_at: e.started,
                    ended_at,
                })
            })
            .max_by_key(|e| (e.ended_at, e.id))
            .filter(|e| is_recent(e.ended_at, now_ms, window))
    }

    /// The events that hold a recap slot: the first [`MAX_RECAP_TILES`] of the recent cameras that *can* hold a recap, ranked in
    /// the order of `lists.recent`, each with the event [`MotionStore::recap_event`] names. A camera can when it is on the grid
    /// (`lists` is built with [`MotionStore::lists_on`]), has such an event and that event is not in `gave_up` (the
    /// [`RecapLedger`]'s). An amber tile with no eligible event, a camera that is not a tile and a tile whose recap was refused
    /// for good take no slot, so a camera that can hold a recap is never left without one for them. One walk of the list, so the
    /// page computes it once per tick and each tile looks itself up ([`MotionStore::recap_key`] does both for one camera).
    pub fn recap_holders(
        &self,
        lists: &Lists,
        gave_up: &BTreeSet<(String, u64)>,
        now_ms: i64,
        window_ms: i64,
    ) -> BTreeMap<String, u64> {
        let mut holders = BTreeMap::new();
        for candidate in &lists.recent {
            if holders.len() >= MAX_RECAP_TILES {
                break;
            }
            let Some(event) = self.recap_event(candidate, now_ms, window_ms) else {
                continue;
            };
            if gave_up.contains(&(candidate.clone(), event.id)) {
                continue;
            }
            holders.insert(candidate.clone(), event.id);
        }
        holders
    }

    /// The event whose recap `camera`'s tile should play: `Some` only when the camera is one of
    /// [`MotionStore::recap_holders`]. The id changes when a newer eligible event closes, which is when the recap is fetched
    /// again.
    pub fn recap_key(
        &self,
        camera: &str,
        lists: &Lists,
        gave_up: &BTreeSet<(String, u64)>,
        now_ms: i64,
        window_ms: i64,
    ) -> Option<u64> {
        self.recap_holders(lists, gave_up, now_ms, window_ms)
            .get(camera)
            .copied()
    }

    /// Whether the tile of `camera` says its recap was given up on (`data-recap="gave-up"`): only a tile that can hold a recap
    /// ([`Motion::Recent`]) and whose [`MotionStore::recap_event`] is in `gave_up`. A tile that has turned active (new motion) or
    /// idle has no recap loop, so it says nothing of an old give-up.
    pub fn recap_given_up(
        &self,
        camera: &str,
        gave_up: &BTreeSet<(String, u64)>,
        now_ms: i64,
        window_ms: i64,
    ) -> bool {
        self.state(camera, now_ms, window_ms) == Motion::Recent
            && self
                .recap_event(camera, now_ms, window_ms)
                .is_some_and(|e| gave_up.contains(&(camera.to_owned(), e.id)))
    }

    /// Whether `(camera, event)` can still be asked for: the store holds it, closed, with an end the server's recap window
    /// ([`MotionStore::recap_window_ms`]) still covers. The ledger drops the entries for which this is false ([`RecapLedger::retain`]).
    pub fn recap_candidate(&self, camera: &str, event: u64, now_ms: i64) -> bool {
        self.cameras
            .get(camera)
            .and_then(|events| events.get(&event))
            .and_then(|e| e.ended)
            .is_some_and(|end| is_recent(end, now_ms, self.recap_window_ms()))
    }
}

/// Drops events until at most [`MAX_EVENTS_PER_CAMERA`] remain: false alarms before the rest (or wind would push out the event
/// that makes the camera recent), closed before open, then the earliest end (the start for an
/// open one), then the lowest id. A long event that ended last is the one that makes the camera recent, so it goes last.
fn evict(events: &mut BTreeMap<u64, Tracked>) {
    while events.len() > MAX_EVENTS_PER_CAMERA {
        let victim = events
            .iter()
            .min_by_key(|(id, e)| {
                let end = e.ended.unwrap_or(e.started);
                (!e.verdict.is_filtered(), e.ended.is_none(), end, **id)
            })
            .map(|(id, _)| *id);
        match victim {
            Some(id) => {
                events.remove(&id);
            }
            None => break,
        }
    }
}

/// The tile order, as indices into `cameras`: active, then recent (see [`MotionStore::lists`]), then `pinned`, then the
/// registry order ([`crate::tiles::order`]).
pub fn motion_order(
    cameras: &[CameraDto],
    store: &MotionStore,
    now_ms: i64,
    window_ms: i64,
    pinned: &[String],
) -> Vec<usize> {
    let lists = store.lists(now_ms, window_ms);
    crate::tiles::order(cameras, &lists.active, &lists.recent, pinned)
}

/// The query of the first page of the listing that seeds the grid: events that had not ended before `now - LIST_SPAN_MS`, newest
/// first, [`LIST_LIMIT`] a page. No `kind`, so no upper bound is needed. `None` only if the date cannot be written. The later
/// pages repeat it and add the cursor ([`ListingRead::query`]).
pub fn list_pairs(now_ms: i64) -> Option<Vec<(&'static str, String)>> {
    let from = now_ms.saturating_sub(LIST_SPAN_MS);
    Some(vec![
        ("from", rfc3339(from)?),
        ("limit", LIST_LIMIT.to_string()),
    ])
}

#[cfg(test)]
#[path = "motion_tests.rs"]
mod tests;
