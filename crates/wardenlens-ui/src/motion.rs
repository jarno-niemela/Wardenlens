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
//! **Recap.** The tile's recap is keyed to the camera's latest *eligible* closed event (ADR 0008 section 10: `stopped`,
//! `max_duration` and `source_lost` are; `restart` and `abandoned` are not, and an unknown reason is treated as not) that ended
//! inside the user's window and inside the server's recap window ([`RECAP_SERVER_WINDOW_MS`], the default of
//! `recap.window_secs`; the user's window can be up to 120 minutes). With no such event the tile is amber with its live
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
//! that ended first goes first, then the open one that started first. A camera id over [`MAX_CAMERA_ID_BYTES`] is not held.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use crate::api::types::{CameraDto, EventDto, EventList};
use crate::event_stream::Step;
use crate::timeline::{Notice, rfc3339};

/// The recent-motion window when no preference says otherwise, minutes (the server's default, 10).
pub const DEFAULT_RECENT_MINUTES: u32 = 10;
/// The recap speed when no preference says otherwise (the server's default, 2).
pub const DEFAULT_RECAP_SPEED: u32 = 2;
/// The preference ranges (`Preferences`: minutes 1 to 120, speed 1 to 8); a value outside is clamped.
pub const MINUTES_RANGE: (u32, u32) = (1, 120);
/// The recap speed range.
pub const SPEED_RANGE: (u32, u32) = (1, 8);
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
/// 16,384) is more than a page ever asks for, so the cap is 1,024 and the lowest event id goes first.
pub const MAX_LEDGER_ENTRIES: usize = 1024;
/// How far back the listing reaches: the longest recent-motion window a preference allows (120 minutes), which also covers
/// the hour of the full-screen timeline, so the listing never depends on whether the preferences have arrived.
pub const LIST_SPAN_MS: i64 = 120 * 60_000;

/// The server's recap window, milliseconds: its default `recap.window_secs` (600, ADR 0008 section 10). The page has no way to
/// read the configured value, so an event that ended longer ago than this is not asked for (a server set shorter answers `404`,
/// which is final).
pub const RECAP_SERVER_WINDOW_MS: i64 = 600_000;
/// How long a tile waits before asking for its recap again, milliseconds, after an answer that asking again can change: `425`
/// (the event's recording is not indexed yet, up to 240 s, ADR 0008 section 10) or a busy or failing server. Any other refusal
/// (`404`, `403`, `400`, `422`, `413`) is final for the event and not asked again ([`recap_is_asked_again`]).
pub const RECAP_RETRY_MS: u32 = 30_000;
/// How many times a tile asks again for one event's recap: 8 times 30 s covers the 240 s of the known limitation.
pub const RECAP_RETRIES: u32 = 8;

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

/// The pages of one listing read so far ([`LIST_MAX_PAGES`] of [`LIST_LIMIT`] at most). Pure: the page's async loop reads a page,
/// hands it to [`ListingRead::take`] and follows the answer, so the bound is tested natively.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListingRead {
    pages: u32,
    events: Vec<EventDto>,
    capped: bool,
}

impl ListingRead {
    /// Nothing read yet.
    pub fn new() -> Self {
        Self::default()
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
        next
    }

    /// The number of pages taken.
    pub const fn pages(&self) -> u32 {
        self.pages
    }

    /// Whether the bound stopped the listing with events left unread.
    pub const fn capped(&self) -> bool {
        self.capped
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
/// Residual: the ledger is per page load; a reload starts every event again, which costs at most the schedule's nine requests
/// per event.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecapLedger {
    attempts: BTreeMap<(String, u64), Attempts>,
    gave_up: BTreeSet<(String, u64)>,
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
            key,
            Attempts {
                failures,
                retry_at: now_ms.saturating_add(u64::from(delay)),
            },
        );
        self.enforce_cap();
        Failure::Retry(delay)
    }

    /// Gives up on `(camera, event)` for good (a recap the browser cannot play, or the schedule is spent).
    pub fn give_up(&mut self, camera: &str, event: u64) {
        let key = (camera.to_owned(), event);
        self.attempts.remove(&key);
        self.gave_up.insert(key);
        self.enforce_cap();
    }

    /// Forgets `(camera, event)`: its recap was fetched.
    pub fn succeeded(&mut self, camera: &str, event: u64) {
        let key = (camera.to_owned(), event);
        self.attempts.remove(&key);
        self.gave_up.remove(&key);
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

    /// Drops the entries with the lowest event id (the oldest events) until at most [`MAX_LEDGER_ENTRIES`] remain.
    fn enforce_cap(&mut self) {
        while self.len() > MAX_LEDGER_ENTRIES {
            let lowest_attempt = self.attempts.keys().min_by_key(|(_, id)| *id).cloned();
            let lowest_gave_up = self.gave_up.iter().min_by_key(|(_, id)| *id).cloned();
            match (lowest_attempt, lowest_gave_up) {
                (Some(a), Some(g)) if a.1 <= g.1 => {
                    self.attempts.remove(&a);
                }
                (Some(a), None) => {
                    self.attempts.remove(&a);
                }
                (_, Some(g)) => {
                    self.gave_up.remove(&g);
                }
                (None, None) => break,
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
        if let Some(held) = events.get_mut(&event.id) {
            if held.ended.is_none() {
                held.ended = event.ended_at;
                held.eligible =
                    event.ended_at.is_some() && recap_eligible(event.end_reason.as_deref());
            }
        } else {
            events.insert(
                event.id,
                Tracked {
                    started: event.started_at,
                    ended: event.ended_at,
                    eligible: event.ended_at.is_some()
                        && recap_eligible(event.end_reason.as_deref()),
                },
            );
            evict(events);
        }
        true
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

    /// Takes what the event socket's session handed over. Returns whether the page must list again: after a snapshot that
    /// dropped an open event, and after one the session flagged (`requery`: the socket may have missed closed events).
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
        if events.values().any(|e| e.ended.is_none()) {
            return Motion::Active;
        }
        match events.values().filter_map(|e| e.ended).max() {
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
            let newest_open = events
                .values()
                .filter(|e| e.ended.is_none())
                .map(|e| e.started)
                .max();
            if let Some(start) = newest_open {
                active.push((Reverse(start), camera));
                continue;
            }
            if let Some(end) = events.values().filter_map(|e| e.ended).max()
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

    /// The events of `camera` that overlap `from_ms..=to_ms`, in start order (then id); an open event ends at `now_ms`.
    pub fn markers(&self, camera: &str, from_ms: i64, to_ms: i64, now_ms: i64) -> Vec<Marker> {
        let Some(events) = self.cameras.get(camera) else {
            return Vec::new();
        };
        // The map is by id, so ties on the start stay in id order.
        let mut out: Vec<Marker> = events
            .iter()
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
    /// window and inside [`RECAP_SERVER_WINDOW_MS`]: the latest end, then the highest id.
    ///
    /// **Latest end here, newest start there.** The server's `/recap` (`wardenlens-api` `clips.rs`) takes the eligible event with
    /// the newest *start* and the page asks for the camera's recap, not for an event. The two picks differ when an event that
    /// started earlier ended later (a long one around a short one). The page keys the recap to the latest end, because that is
    /// what makes the camera recent ([`MotionStore::state`]). What this costs, at most: the loop can show the newest-starting
    /// event's recap while the key names the latest-ending one, and one extra fetch is made when a close changes the key
    /// without changing the server's pick. Both are of the same camera and inside the window; the key is only the trigger of
    /// a fetch, never a claim about the clip's content.
    pub fn recap_event(&self, camera: &str, now_ms: i64, window_ms: i64) -> Option<RecentEvent> {
        let window = window_ms.min(RECAP_SERVER_WINDOW_MS);
        self.cameras
            .get(camera)?
            .iter()
            .filter(|(_, e)| e.eligible)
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

    /// The event whose recap `camera`'s tile should play: `Some` only when the camera is among the first [`MAX_RECAP_TILES`] of
    /// the recent cameras that *can* hold a recap, ranked in the order of `lists.recent`: on the grid (`lists` is built with
    /// [`MotionStore::lists_on`]), with an event [`MotionStore::recap_event`] names, and whose event is not in `gave_up` (the
    /// [`RecapLedger`]'s). An amber tile with no eligible event, a camera that is not a tile and a tile whose recap was refused for
    /// good take no slot, so a camera that can hold a recap is never left without one for them. The id changes when a newer
    /// eligible event closes, which is when the recap is fetched again.
    pub fn recap_key(
        &self,
        camera: &str,
        lists: &Lists,
        gave_up: &BTreeSet<(String, u64)>,
        now_ms: i64,
        window_ms: i64,
    ) -> Option<u64> {
        let mut slots = MAX_RECAP_TILES;
        for candidate in &lists.recent {
            let Some(event) = self.recap_event(candidate, now_ms, window_ms) else {
                continue;
            };
            if gave_up.contains(&(candidate.clone(), event.id)) {
                continue;
            }
            if candidate == camera {
                return Some(event.id);
            }
            slots = slots.saturating_sub(1);
            if slots == 0 {
                return None;
            }
        }
        None
    }
}

/// Drops events until at most [`MAX_EVENTS_PER_CAMERA`] remain: closed before open, then the earliest end (the start for an
/// open one), then the lowest id. A long event that ended last is the one that makes the camera recent, so it goes last.
fn evict(events: &mut BTreeMap<u64, Tracked>) {
    while events.len() > MAX_EVENTS_PER_CAMERA {
        let victim = events
            .iter()
            .min_by_key(|(id, e)| (e.ended.is_none(), e.ended.unwrap_or(e.started), **id))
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

/// The query of one page of the listing that seeds the grid: events that had not ended before `now - LIST_SPAN_MS`, newest first,
/// [`LIST_LIMIT`] a page, after `cursor` when there is one (the previous page's `next_cursor`, passed back as it came). No
/// `kind`, so no upper bound is needed. `None` only if the date cannot be written.
pub fn list_pairs_after(now_ms: i64, cursor: Option<&str>) -> Option<Vec<(&'static str, String)>> {
    let from = now_ms.saturating_sub(LIST_SPAN_MS);
    let mut pairs = vec![("from", rfc3339(from)?), ("limit", LIST_LIMIT.to_string())];
    if let Some(cursor) = cursor {
        pairs.push(("cursor", cursor.to_owned()));
    }
    Some(pairs)
}

/// The query of the first page of the listing ([`list_pairs_after`] with no cursor).
pub fn list_pairs(now_ms: i64) -> Option<Vec<(&'static str, String)>> {
    list_pairs_after(now_ms, None)
}

#[cfg(test)]
#[path = "motion_tests.rs"]
mod tests;
