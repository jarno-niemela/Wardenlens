//! The Recent page's decisions (task #325): the filter, the request it makes, the list of cards and how a live event
//! joins it, and the text of a card. Pure: no browser, no router, so every rule is tested natively; `recent_page.rs`
//! (wasm only) fetches, listens and draws what this module returns.
//!
//! **What the server demands, and where it is kept.** A `kind` filter needs both `from` and `to`, at most seven days apart,
//! or the server answers `400` (`docs/openapi.json`, `list_events`). A [`Filter`] therefore cannot hold a kind with the
//! range "any time" (the builders move the range, [`Query::new`] refuses it), and the presets are at most seven days. A
//! cursor is bound to the parameters of the page that issued it, so a [`Query`] is built once per load and every later
//! page repeats it unchanged.
//!
//! **Bounds on memory.** At most [`MAX_PAGES`] pages are loaded (`PAGE_LIMIT` events each), and the list never holds more
//! than [`MAX_CARDS`] cards, whatever arrives live; when either cap cuts the list, [`Feed::is_cut`] says so and the page
//! says so too.
//!
//! **A close is never lost.** A live close for an event older than the oldest card while pages remain is not shown (its page
//! brings it), but the page may have been read before the close: [`Feed`] remembers such closes (at most [`MAX_HELD`], one
//! per id) and applies them when a page, a first page or a requery brings the event, so a card that closed never stays
//! "ongoing". Likewise it keeps the ids the socket says are open (from the last snapshot and later messages), so the page can
//! ask for a requery when a first page brings an open card the socket does not know ([`Feed::open_unconfirmed`]).
//!
//! **The socket's first snapshot and the page.** The page and the socket's snapshot race, and an event that opens and closes
//! between the page's read and the snapshot is in neither. So the first snapshot ever asks for a requery whichever comes
//! first (after the page: now; before it: once the page is in, from the page's newest event), and a reconnect snapshot that
//! arrives during a filter change waits for the new page ([`Feed::take_deferred_requery`]) instead of racing it. A requery
//! that fails cuts the list, and a later one that completes lifts that cut ([`Feed::requery_complete`]).
//!
//! **False alarms** (ADR 0017 section 7, #823). Unless the filter asks for them ([`Show::All`]), events judged to be false
//! alarms are kept out of the list by [`Feed::merge`], the one way in, before the card cap is applied, so they never use up a
//! card. Verdicts change, also after the close, and the copies of an event race: the socket tells before the store has written.
//! The later verdict of two copies wins whichever came first (`crate::verdict`). The verdicts that the socket has told, and those
//! of false alarms that are no cards, are remembered (at most [`MAX_JUDGED`]). A page can also leave out an event that was a
//! false alarm when the page was read and is none now: such an event is added from that memory (`Feed::add_told`). The server may
//! have deleted it, so a requery some seconds later looks for it, and it goes once the store is shown to be past it
//! ([`Feed::drop_deleted`]). An event that arrives live while it is being judged waits at most [`PENDING_WAIT_MS`] for its
//! verdict ([`Feed::take_live`], [`Feed::reveal`]). The list itself leaves false alarms out of its pages, but a requery asks for
//! all events: only so does the page learn what became a false alarm, and what the server has deleted since. After a reconnect
//! or a resync it is repeated once ([`Requeries`]), because the first answer can be older than the snapshot.
//!
//! **Times are UTC.** The day and zone helpers of task #310 are not on main yet, so cards show UTC, labelled as such.

use std::collections::BTreeSet;

use crate::api::client::ApiError;
use crate::api::types::{EventDto, EventList};
use crate::routes::playback_path;
use crate::tiles::Load;
use crate::timeline::rfc3339;
use crate::verdict::{Verdict, take_later_verdict};

/// How far past the browser's clock a kind requery reaches: the server's clock may run ahead of the browser's (as
/// `Query::matches_live` already allows), and an event it dates a little ahead must not fall outside `to`.
pub const KIND_REQUERY_SLACK_MS: i64 = 60_000;
/// Events per request. The server accepts 1 to 1,000.
pub const PAGE_LIMIT: u32 = 50;
/// Most pages the list loads before it stops asking for more.
pub const MAX_PAGES: usize = 10;
/// Most cards the list holds: the pages that can be loaded and a hundred live arrivals. Past it the oldest cards go.
pub const MAX_CARDS: usize = 600;
/// How long after its end an event can still close: the longest `hold` a camera may have
/// (`wardenlens_core::events::MAX_HOLD_MS`; `ended_at` is when the motion stopped). A copy, like [`MAX_EVENT_DURATION_MS`].
const LATE_CLOSE_MS: i64 = 60_000;
/// How long a rate-limited deferred open waits for its place: up to 4 pending entries x 10 s (ADR 0007 rule 7 and the
/// `max_open` row of section 5).
const LATE_OPEN_MS: i64 = 40_000;
/// How long after the close the verdict can still change (ADR 0017 section 6).
const LATE_VERDICT_MS: i64 = 30_000;
/// How far before the newest card a requery without lookback counts: an event that ended that long before a newer one began
/// can still have become visible after the page was read, by its late open, its late close and its late verdict, one after the
/// other. Event times are the server's wall-clock arrival stamps (ADR 0007), not camera clocks. A backward step of the server's
/// clock is not covered (#623). Far below a page of events on any ordinary camera, so the requery stays one request.
pub const REQUERY_SLACK_MS: i64 = LATE_OPEN_MS + LATE_CLOSE_MS + LATE_VERDICT_MS;
/// The longest a closed event lasts (`wardenlens_core::events::MAX_EVENT_DURATION_MS`, ADR 0007 section 8), milliseconds.
/// A copy (the UI does not depend on the core crate): it is not in the specification, so no test here reads it from the
/// server; the requery tests pin how it is used.
pub const MAX_EVENT_DURATION_MS: i64 = 3_600_000;
/// The widest `to - from` the server accepts with a `kind`: seven days, milliseconds. A copy of the server's
/// `wardenlens_api::events::MAX_KIND_SPAN`; the contract test `the_recent_page_kinds_and_span_are_the_specifications`
/// reads it back from the `kind` parameter of `docs/openapi.json`.
pub const MAX_KIND_SPAN_MS: i64 = 7 * 24 * 3_600_000;
/// Most live closes remembered for events not listed yet; the oldest remembered go first.
pub const MAX_HELD: usize = 256;
/// Most verdicts remembered. More than a snapshot holds (500 events) and all that one camera's analysis can change at once.
pub const MAX_JUDGED: usize = 1024;
/// Most ids the list remembers as open on the socket; past it the list stops checking (it cannot be sure).
pub const MAX_KNOWN_OPEN: usize = 8192;
/// Most events that wait for their verdict at a time; one more is shown at once.
pub const MAX_WAITING: usize = 64;
/// How long an event that arrives live waits for its verdict before it is shown as it is, milliseconds (ADR 0017 section 7).
pub const PENDING_WAIT_MS: i32 = 1_500;
/// How long after a requery it is repeated, milliseconds: the server's list is normally written 50 ms after the socket was told,
/// later when the store is busy.
pub const REPEAT_REQUERY_MS: i32 = 5_000;
/// How long before an event's start its clip begins, milliseconds.
pub const CLIP_LEAD_MS: i64 = 2_000;

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;

/// The event kinds the filter offers, as the server spells them, with the label shown. The contract test
/// `the_recent_page_kinds_and_span_are_the_specifications` keeps the wire names equal to the `EventDto.kind` enum of
/// `docs/openapi.json`.
pub const KINDS: [(&str, &str); 8] = [
    ("motion", "Motion"),
    ("person", "Person"),
    ("vehicle", "Vehicle"),
    ("animal", "Animal"),
    ("intrusion", "Intrusion"),
    ("line_cross", "Line crossing"),
    ("tamper", "Tamper"),
    ("smart_event", "Smart event"),
];

/// The label of a kind; a kind this page does not know is shown as the text it is (the caller escapes it).
pub fn kind_label(kind: &str) -> String {
    KINDS
        .iter()
        .find(|(wire, _)| *wire == kind)
        .map_or_else(|| kind.to_owned(), |(_, label)| (*label).to_owned())
}

/// How far back the list reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Range {
    /// The last hour.
    LastHour,
    /// The last 24 hours.
    Last24h,
    /// The last 7 days.
    Last7d,
    /// No time bound. Not allowed with a kind (the server needs both bounds then).
    Any,
}

impl Range {
    /// Every range, in the order the menu shows them.
    pub const ALL: [Range; 4] = [Range::LastHour, Range::Last24h, Range::Last7d, Range::Any];

    /// The menu value of the range.
    pub const fn value(self) -> &'static str {
        match self {
            Range::LastHour => "1h",
            Range::Last24h => "24h",
            Range::Last7d => "7d",
            Range::Any => "any",
        }
    }

    /// The range of a menu value; `None` for any other text.
    pub fn from_value(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.value() == value)
    }

    /// The menu label.
    pub const fn label(self) -> &'static str {
        match self {
            Range::LastHour => "Last hour",
            Range::Last24h => "Last 24 hours",
            Range::Last7d => "Last 7 days",
            Range::Any => "Any time",
        }
    }

    /// The span in milliseconds; `None` for [`Range::Any`].
    pub const fn span_ms(self) -> Option<i64> {
        match self {
            Range::LastHour => Some(HOUR_MS),
            Range::Last24h => Some(DAY_MS),
            Range::Last7d => Some(7 * DAY_MS),
            Range::Any => None,
        }
    }
}

/// Which events the list holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Show {
    /// Every event but the false alarms (what the server lists when it is not told).
    #[default]
    Shown,
    /// The false alarms too.
    All,
}

/// What the user chose: a camera, a kind, a range and whether to see false alarms. Built only through the builders, which keep a kind and the range
/// "any time" apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    pub(crate) camera: Option<String>,
    pub(crate) kind: Option<String>,
    pub(crate) range: Range,
    pub(crate) show: Show,
}

impl Default for Filter {
    fn default() -> Self {
        Self {
            camera: None,
            kind: None,
            range: Range::Last24h,
            show: Show::Shown,
        }
    }
}

impl Filter {
    /// The chosen camera id, if any.
    pub fn camera(&self) -> Option<&str> {
        self.camera.as_deref()
    }

    /// The chosen kind, if any.
    pub fn kind(&self) -> Option<&str> {
        self.kind.as_deref()
    }

    /// The chosen range.
    pub const fn range(&self) -> Range {
        self.range
    }

    /// Whether false alarms are listed.
    pub const fn show(&self) -> Show {
        self.show
    }

    /// The filter with or without the false alarms.
    #[must_use]
    pub fn with_show(&self, show: Show) -> Self {
        Self {
            show,
            ..self.clone()
        }
    }

    /// The filter with this camera; `None` or an empty id is every camera.
    #[must_use]
    pub fn with_camera(&self, camera: Option<&str>) -> Self {
        Self {
            camera: camera.filter(|c| !c.is_empty()).map(str::to_owned),
            ..self.clone()
        }
    }

    /// The filter with this kind; a kind the page does not offer is no kind. Choosing a kind while the range is "any time"
    /// moves the range to the last 24 hours, because the server needs both bounds with a kind.
    #[must_use]
    pub fn with_kind(&self, kind: Option<&str>) -> Self {
        let kind = kind
            .and_then(|k| KINDS.iter().find(|(wire, _)| *wire == k))
            .map(|(wire, _)| (*wire).to_owned());
        let range = if kind.is_some() && self.range == Range::Any {
            Range::Last24h
        } else {
            self.range
        };
        Self {
            kind,
            range,
            ..self.clone()
        }
    }

    /// The filter with this range; "any time" is refused while a kind is chosen (the range stays).
    #[must_use]
    pub fn with_range(&self, range: Range) -> Self {
        if range == Range::Any && self.kind.is_some() {
            return self.clone();
        }
        Self {
            range,
            ..self.clone()
        }
    }
}

/// One request of the list as made at a moment: the filter with its bounds turned into times. Built once per load and
/// repeated for every page (a cursor is bound to it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    /// The camera id.
    pub camera: Option<String>,
    /// The kind, as the server spells it.
    pub kind: Option<String>,
    /// Start of the range, UTC Unix milliseconds.
    pub from_ms: Option<i64>,
    /// End of the range, UTC Unix milliseconds.
    pub to_ms: Option<i64>,
    /// Which events are listed.
    pub show: Show,
}

impl Query {
    /// The query of `filter` at `now_ms`. `None` when the request would be refused or could not be written: a kind without
    /// both bounds at most seven days apart, or a bound the date text cannot hold (before 2000 or after 2099).
    pub fn new(filter: &Filter, now_ms: i64) -> Option<Self> {
        let (from_ms, to_ms) = match filter.range.span_ms() {
            Some(span) => (Some(now_ms.saturating_sub(span)), Some(now_ms)),
            None => (None, None),
        };
        Self {
            camera: filter.camera.clone(),
            kind: filter.kind.clone(),
            from_ms,
            to_ms,
            show: filter.show,
        }
        .checked()
    }

    /// `self` if the server would take it and every bound can be written as a date.
    fn checked(self) -> Option<Self> {
        if self.kind.is_some() {
            let (from, to) = (self.from_ms?, self.to_ms?);
            if to.saturating_sub(from) > MAX_KIND_SPAN_MS {
                return None;
            }
        }
        for ms in [self.from_ms, self.to_ms].into_iter().flatten() {
            rfc3339(ms)?;
        }
        Some(self)
    }

    /// The parameters of the request, in the order the server's documentation lists them: only names of
    /// `ops::LIST_EVENTS`, each once. `cursor` is the next page's, from the page before.
    pub fn pairs(&self, cursor: Option<&str>) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        if let Some(camera) = &self.camera {
            out.push(("camera", camera.clone()));
        }
        if let Some(kind) = &self.kind {
            out.push(("kind", kind.clone()));
        }
        if let Some(text) = self.from_ms.and_then(rfc3339) {
            out.push(("from", text));
        }
        if let Some(text) = self.to_ms.and_then(rfc3339) {
            out.push(("to", text));
        }
        out.push(("limit", PAGE_LIMIT.to_string()));
        if self.show == Show::All {
            out.push(("show", "all".to_owned()));
        }
        if let Some(cursor) = cursor {
            out.push(("cursor", cursor.to_owned()));
        }
        out
    }

    /// Whether a live event belongs in the list. The camera and kind must be the filter's, and the event must not have ended
    /// before the range began (an open event has not). There is no upper bound: the server's clock and the browser's differ,
    /// and an event the server dates a little ahead of the browser still belongs on top.
    pub fn matches_live(&self, event: &EventDto) -> bool {
        self.camera.as_ref().is_none_or(|c| *c == event.camera)
            && self.kind.as_ref().is_none_or(|k| *k == event.kind)
            && match (self.from_ms, event.ended_at) {
                (Some(from), Some(end)) => end >= from,
                _ => true,
            }
    }

    /// Whether the server would list `event`, a card of this filter's list, for this query's times.
    fn spans(&self, event: &EventDto) -> bool {
        self.to_ms.is_none_or(|to| event.started_at < to)
            && match (self.from_ms, event.ended_at) {
                (Some(from), Some(end)) => end >= from,
                _ => true,
            }
    }

    /// The query that fetches what a gap in the socket may have missed, from `base_ms`, an hour (the longest event) before it:
    /// the lookback of a reconnect, whose gap can hide an event that opened before the newest card and closed during it.
    /// See [`Query::requery_for`].
    pub fn requery_from(&self, base_ms: Option<i64>, now_ms: i64) -> Option<Self> {
        self.requery_for(base_ms, true, now_ms)
    }

    /// The query that fetches what a gap may have missed: from `base_ms` (`None` is the filter's start, so for the range "any
    /// time" no `from` at all: a gap of any length is covered, up to the page cap), never before the filter's own start,
    /// with no upper bound unless a kind needs one (then `now_ms` plus [`KIND_REQUERY_SLACK_MS`], with the span kept to
    /// seven days).
    ///
    /// `lookback` counts from [`MAX_EVENT_DURATION_MS`] before the base (a reconnect). Without it the gap is only what
    /// happened since the page was read (the first snapshot's, or one that waited for the first page): everything that was
    /// open at the read is a card, so only a short [`REQUERY_SLACK_MS`] is counted back, and an ordinary or busy first
    /// load costs one short request.
    ///
    /// A base that cannot be written as a date (a camera clock far in the future or the past) is dropped for a query that
    /// has no `from` of its own ("any time"): the request then reads from the beginning rather than nothing. `None` only
    /// if no request can be written at all; the caller must then say the list is cut.
    pub fn requery_for(&self, base_ms: Option<i64>, lookback: bool, now_ms: i64) -> Option<Self> {
        let back = if lookback {
            MAX_EVENT_DURATION_MS
        } else {
            REQUERY_SLACK_MS
        };
        self.requery_counting(base_ms.map(|base| base.saturating_sub(back)), now_ms)
            .or_else(|| {
                // An "any time" query with a base outside the dates the UI writes: no `from`.
                (base_ms.is_some() && self.from_ms.is_none())
                    .then(|| self.requery_counting(None, now_ms))
                    .flatten()
            })
    }

    fn requery_counting(&self, from: Option<i64>, now_ms: i64) -> Option<Self> {
        let mut from = from;
        if let Some(start) = self.from_ms {
            from = Some(from.map_or(start, |f| f.max(start)));
        }
        let to = self
            .kind
            .as_ref()
            .map(|_| now_ms.saturating_add(KIND_REQUERY_SLACK_MS));
        if let Some(to) = to {
            // A kind has a `from_ms` (the filter refuses "any time" with one), so `from` is set here; the fallback is only
            // for a query built by hand.
            let wide = to.saturating_sub(MAX_KIND_SPAN_MS);
            from = Some(from.map_or(wide, |f| f.max(wide)).min(to));
        }
        Self {
            camera: self.camera.clone(),
            kind: self.kind.clone(),
            from_ms: from,
            to_ms: to,
            // Whatever the page shows: an event it holds may have become a false alarm in the gap.
            show: Show::All,
        }
        .checked()
    }
}

/// What the page does when a requery's loop ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequeryEnd {
    /// The requery is over and complete (or its filter changed meanwhile).
    Nothing,
    /// The page cap left more on the server: say the list is cut.
    MarkCut,
    /// A page failed: say the list is cut ([`Feed::mark_requery_failed`], which a later complete requery lifts), and keep the
    /// base so the next requery counts from it again.
    MarkCutAndRestoreBase,
}

/// The decision at the end of a requery's loop. A filter that changed meanwhile owns a new list: nothing to say about it.
pub const fn requery_end(cursor_left: bool, errored: bool, generation_matches: bool) -> RequeryEnd {
    match (generation_matches, errored, cursor_left) {
        (true, true, _) => RequeryEnd::MarkCutAndRestoreBase,
        (true, false, true) => RequeryEnd::MarkCut,
        (false, _, _) | (true, false, false) => RequeryEnd::Nothing,
    }
}

/// Which run of the requery this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pass {
    /// A gap, or a card the socket does not confirm, asked for it.
    First,
    /// The repeat of an earlier one.
    Repeat,
}

/// What the page does after a requery ([`Requeries::ended`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterRequery {
    /// Nothing.
    Nothing,
    /// Run again now: one was asked for meanwhile.
    RunAgain,
    /// Repeat it [`REPEAT_REQUERY_MS`] from now, if [`Requeries::is_newest`] still says so of this number then.
    RepeatLater(u64),
}

/// The order of the requeries: one at a time, one more after it for all that were asked for meanwhile, and one repeat some
/// seconds after the last.
///
/// The repeat is for an answer that was older than the snapshot: the server tells the socket before it writes the store, so a
/// verdict that a closed event got just before the snapshot can be missing from both. It follows a reconnect or a resync, and
/// any requery that listed an event whose verdict the server can still change. A repeat is never repeated.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Requeries {
    running: Option<Pass>,
    again: bool,
    repeat: bool,
    number: u64,
}

impl Requeries {
    /// The socket missed something: the next requery is repeated.
    pub const fn missed(&mut self) {
        self.repeat = true;
    }

    /// Asks to run one now. `false` while one runs: it is then run once more after it.
    pub const fn start(&mut self, pass: Pass) -> bool {
        if self.running.is_some() {
            self.again = true;
            return false;
        }
        self.running = Some(pass);
        true
    }

    /// The running one has ended. `unsettled`: it listed an event with a verdict that can still change ([`unsettled`]).
    pub fn ended(&mut self, unsettled: bool) -> AfterRequery {
        if self.running.take() == Some(Pass::First) && unsettled {
            self.repeat = true;
        }
        if std::mem::take(&mut self.again) {
            return AfterRequery::RunAgain;
        }
        if std::mem::take(&mut self.repeat) {
            self.number = self.number.wrapping_add(1);
            return AfterRequery::RepeatLater(self.number);
        }
        AfterRequery::Nothing
    }

    /// Plans a repeat that no requery asked for: its number if it is to run [`REPEAT_REQUERY_MS`] from now. While a requery runs
    /// there is none: [`Requeries::ended`] plans it then.
    pub const fn plan_repeat(&mut self) -> Option<u64> {
        if self.running.is_some() {
            self.repeat = true;
            return None;
        }
        self.number = self.number.wrapping_add(1);
        Some(self.number)
    }

    /// Whether the repeat of this number is the last that was planned; a later one covers it.
    pub const fn is_newest(&self, number: u64) -> bool {
        self.number == number
    }
}

/// Whether `events` hold one that is being judged or was judged a false alarm: only from these can the verdict still change what
/// the list shows.
pub fn unsettled(events: &[EventDto]) -> bool {
    events
        .iter()
        .any(|e| matches!(Verdict::of(e), Verdict::Pending | Verdict::Filtered(_)))
}

/// What the page does when a page after the first could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageFailure {
    /// Say so and offer to try again.
    Say,
    /// Read the list again from its start.
    ReadAgain,
}

/// How often the list may be read again by itself: once after each thing the user does. A server that refuses a cursor again and
/// again would otherwise be asked for ever, also one that answers some pages in between.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rereads {
    used: bool,
}

impl Rereads {
    /// The user changed a filter or asked for more: one more is allowed.
    pub const fn user_acted(&mut self) {
        self.used = false;
    }

    /// The decision after a failed page. The server refuses (`400`) a cursor from before its update, for good, so trying again is
    /// no use and the list is read again.
    pub const fn page_failed(&mut self, error: &ApiError) -> PageFailure {
        match error {
            ApiError::Status(400) if !self.used => {
                self.used = true;
                PageFailure::ReadAgain
            }
            _ => PageFailure::Say,
        }
    }
}

/// The newest-first order of the list: `started_at` descending, then id descending (the server's order).
fn newest_first(a: &EventDto, b: &EventDto) -> std::cmp::Ordering {
    (b.started_at, b.id).cmp(&(a.started_at, a.id))
}

/// The base a pending requery counts from (see `Feed::pending_base`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum PendingBase {
    /// No requery is waiting for a saved base.
    #[default]
    NoneSaved,
    /// The list was empty: count from the filter's start.
    FromFilterStart,
    /// Count from this time (the older of two, when two were saved). `lookback`: an hour before it (a reconnect saved it); else
    /// only the short slack (the gap is what happened since the first page was read).
    From { at: i64, lookback: bool },
}

impl PendingBase {
    /// This base or `base` (`None`: the filter's start), whichever is older.
    fn older(self, base: Option<i64>, lookback: bool) -> Self {
        match (self, base) {
            (Self::FromFilterStart, _) | (_, None) => Self::FromFilterStart,
            (Self::From { at, lookback: old }, Some(new)) => Self::From {
                at: at.min(new),
                lookback: old || lookback,
            },
            (Self::NoneSaved, Some(new)) => Self::From { at: new, lookback },
        }
    }
}

/// The cards, newest first, one per event id, bounded by [`MAX_CARDS`] and [`MAX_PAGES`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Feed {
    cards: Vec<EventDto>,
    next: Option<String>,
    pages: usize,
    cut: bool,
    /// Closes of events that are not listed, the one told longest ago first, one per id; applied when the event is listed: a page
    /// read before one must not show the event as open. At most [`MAX_HELD`], after a [`Feed::restart`] [`MAX_JUDGED`]. Survives a
    /// [`Feed::clear`]: a close is a fact about the event, not about one load.
    held: Vec<EventDto>,
    /// The ids the socket says are open: the last snapshot, then each opened or closed message. `None` before any snapshot and
    /// after more than [`MAX_KNOWN_OPEN`] ids. Survives a clear, as the socket does.
    known_open: Option<BTreeSet<u64>>,
    /// The base the next requery counts from, saved by a snapshot that leads to one (or restored after a failed requery);
    /// `NoneSaved` when none is pending. `From(t)`: the older of the newest card and every open card the snapshot omits,
    /// read BEFORE the snapshot was merged (the merge moves the newest card forward). `FromFilterStart`: the list was empty, so
    /// the requery counts from the filter's start. Two pending bases keep the older one, and `FromFilterStart` is the oldest.
    pending_base: PendingBase,
    /// A requery failed and its base is pending again: the list is cut until a later requery from that base completes
    /// ([`Feed::requery_complete`]). Apart from `cut`, which only a filter change lifts.
    requery_failed: bool,
    /// Where the current load's first page is. A snapshot before it cannot say what the page misses.
    first: FirstPage,
    /// A snapshot has been applied, on this or an earlier load. Survives a clear, as the socket does.
    snapshot_seen: bool,
    /// Whether false alarms are cards.
    show: Show,
    /// Events whose verdict the socket has told, with or without a card, and false alarms from pages that are no cards; the one
    /// told longest ago first, one per id. A copy read before that verdict must not bring them back as they were, and a page read
    /// before it must not leave them out. Survives a clear, as `held` does.
    judged: Vec<EventDto>,
    /// Live events that wait for their verdict. Survives a clear: the page's timers still end the waits.
    waiting: Vec<EventDto>,
    /// `(started_at, id)` of the oldest event of this load's pages, shown or not: the next page begins after it.
    page_end: Option<(i64, u64)>,
    /// The base of the requery that will be repeated.
    repeat_base: PendingBase,
    /// The query of this load, once it is known.
    query: Option<Query>,
    unlisted: Unlisted,
}

/// The cards that a page left out and the memory of verdicts added ([`Feed::add_told`]), until the server lists them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Unlisted {
    ids: BTreeSet<u64>,
    /// There are new ones: a later requery must look for them ([`Feed::take_look_again`]).
    look_again: bool,
}

/// Where the first page of the current load is, for a snapshot that arrives around it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum FirstPage {
    /// Not taken yet, and no snapshot has asked for a requery meanwhile.
    #[default]
    Waiting,
    /// Not taken yet, and a snapshot arrived that needs a requery: it waits for the page ([`Feed::take_deferred_requery`]),
    /// so it cannot race it.
    WaitingDeferred,
    /// Taken, and the deferred requery is due (taken once by [`Feed::take_deferred_requery`]).
    TakenRequeryDue,
    /// Taken, nothing waits.
    Taken,
}

impl Feed {
    /// The cards, newest first.
    pub fn cards(&self) -> &[EventDto] {
        &self.cards
    }

    /// The cursor of the next page, if there is one and the caps allow it.
    pub fn next(&self) -> Option<&str> {
        self.next.as_deref()
    }

    /// Whether `cursor` is the one the list would ask for next. A page answered for any other cursor is a repeat of a page the
    /// list has taken already (two requests for one page) and must not be taken again.
    pub fn is_next_cursor(&self, cursor: &str) -> bool {
        self.next.as_deref() == Some(cursor)
    }

    /// How many pages have been loaded (a requery is not a page).
    pub const fn pages(&self) -> usize {
        self.pages
    }

    /// Whether a cap cut the list short: either [`MAX_PAGES`] was reached with more on the server, or live arrivals pushed
    /// the oldest cards out.
    pub const fn is_cut(&self) -> bool {
        self.cut || self.requery_failed
    }

    /// Whether another page can be asked for.
    pub fn can_load_more(&self) -> bool {
        self.next.is_some() && !self.cut
    }

    /// The `started_at` of the newest card.
    pub fn newest_started(&self) -> Option<i64> {
        self.cards.first().map(|e| e.started_at)
    }

    /// The base the next requery counts from, used once. A pending time (see the field) is used as saved: `None` means the
    /// filter's start, whatever the list holds now. With none pending: the older of the start of every open card the socket
    /// does not confirm and the newest card. A pending time is also lowered to the oldest unconfirmed open card.
    pub fn take_requery_base(&mut self) -> Option<i64> {
        let pending = std::mem::take(&mut self.pending_base);
        let unconfirmed = self.known_open.as_ref().into_iter().flat_map(|known| {
            self.cards
                .iter()
                .filter(|c| c.ended_at.is_none() && !known.contains(&c.id))
                .map(|c| c.started_at)
        });
        match pending {
            PendingBase::FromFilterStart => None,
            PendingBase::From { at, .. } => Some(at).into_iter().chain(unconfirmed).min(),
            PendingBase::NoneSaved => unconfirmed.chain(self.newest_started()).min(),
        }
    }

    /// Whether the pending base counts from an hour before it (see [`Query::requery_for`]); read BEFORE
    /// [`Feed::take_requery_base`], which clears it. A reconnect's base does; so does the filter's start (nothing to count back
    /// from); a first snapshot's does not.
    pub const fn requery_lookback(&self) -> bool {
        match self.pending_base {
            PendingBase::NoneSaved => false,
            PendingBase::FromFilterStart => true,
            PendingBase::From { lookback, .. } => lookback,
        }
    }

    /// Says a requery failed partway: the list is cut, and `base` (as [`Feed::take_requery_base`] gave it) is pending again.
    /// A later requery that completes lifts the cut ([`Feed::requery_complete`]); it counts from this base or an older one.
    pub fn mark_requery_failed(&mut self, base: Option<i64>) {
        self.requery_failed = true;
        // With the lookback: which gap the failed requery was for is not known any more, so the retry is the wide one.
        self.keep_older_base(base, true);
    }

    /// Says a requery ran to its end without a failed page and without the page cap cutting it. That lifts the cut an earlier
    /// failed requery set: its base was pending, so this one counted from it. A cut from a cap stays.
    pub const fn requery_complete(&mut self) {
        self.requery_failed = false;
    }

    /// Whether a snapshot waited for the first page, and so a requery is due now. Its base was saved by
    /// [`Feed::first_page`]: the page's newest event (the filter's start when the page is empty), not the list's, which live
    /// arrivals may have moved forward past the gap. Used once.
    pub fn take_deferred_requery(&mut self) -> bool {
        if self.first == FirstPage::TakenRequeryDue {
            self.first = FirstPage::Taken;
            return true;
        }
        false
    }

    fn keep_older_base(&mut self, base: Option<i64>, lookback: bool) {
        self.pending_base = self.pending_base.older(base, lookback);
    }

    /// Keeps the base of a requery that has ended, for its repeat.
    pub fn keep_repeat_base(&mut self, base: Option<i64>, lookback: bool) {
        self.repeat_base = self.repeat_base.older(base, lookback);
    }

    /// Makes the kept base the pending one: the repeat is due. `false` before the load's first page, which is on its way or
    /// failed: then the requery follows that page ([`Feed::take_deferred_requery`]), which can have been read too early as well.
    pub fn begin_repeat(&mut self) -> bool {
        if matches!(self.first, FirstPage::Waiting | FirstPage::WaitingDeferred) {
            self.first = FirstPage::WaitingDeferred;
            return false;
        }
        match std::mem::take(&mut self.repeat_base) {
            PendingBase::NoneSaved => {}
            PendingBase::FromFilterStart => self.keep_older_base(None, true),
            PendingBase::From { at, lookback } => self.keep_older_base(Some(at), lookback),
        }
        true
    }

    /// Says the list is cut: a requery stopped at its page cap with more still on the server.
    pub const fn mark_cut(&mut self) {
        self.cut = true;
    }

    /// Empties the list.
    pub fn clear(&mut self) {
        *self = Self {
            held: std::mem::take(&mut self.held),
            known_open: self.known_open.take(),
            snapshot_seen: self.snapshot_seen,
            show: self.show,
            judged: std::mem::take(&mut self.judged),
            waiting: std::mem::take(&mut self.waiting),
            ..Self::default()
        };
    }

    /// Empties the list for a load that shows `show`: a filter changed. What the list knows and the load's pages may not is kept:
    /// a requery that waits for a first page waits for this load's, and the events that ended stay so.
    pub fn restart(&mut self, show: Show) {
        let owed = self.first == FirstPage::WaitingDeferred;
        for event in self.judged.iter().chain(self.cards.iter().rev()) {
            if event.ended_at.is_some() {
                remember_one(&mut self.held, event.clone(), MAX_JUDGED);
            }
        }
        self.clear();
        self.show = show;
        if owed {
            self.first = FirstPage::WaitingDeferred;
        }
    }

    /// Says which query the load asks. The live events and the snapshot bring it too, but the first page can be quicker.
    pub fn asks(&mut self, query: &Query) {
        if self.query.as_ref() != Some(query) {
            self.query = Some(query.clone());
        }
    }

    /// Says a snapshot has been applied before (tests of a later snapshot's own rule, apart from the first one's).
    #[cfg(test)]
    pub(crate) const fn mark_synced(&mut self) {
        self.snapshot_seen = true;
    }

    /// Empties the list and starts it from a first page.
    #[cfg(test)]
    pub fn replace(&mut self, list: EventList) {
        self.clear();
        self.first_page(list);
    }

    /// Takes the first page of a load into a list that may already hold live arrivals (the socket can be quicker than the
    /// request): the page count restarts at one, the cursor is the page's, and nothing is cleared.
    pub fn first_page(&mut self, list: EventList) {
        self.first = if self.first == FirstPage::WaitingDeferred {
            // What the deferred requery must cover is what happened since this page was read: from its newest event.
            self.keep_older_base(list.events.iter().map(|e| e.started_at).max(), false);
            FirstPage::TakenRequeryDue
        } else {
            FirstPage::Taken
        };
        self.pages = 1;
        self.take_page(list);
    }

    /// Adds the next page. A page that arrives with nothing loaded counts as the first.
    pub fn append(&mut self, list: EventList) {
        self.pages = self.pages.saturating_add(1);
        self.take_page(list);
    }

    fn take_page(&mut self, list: EventList) {
        self.note_page_end(&list.events);
        self.next = list.next_cursor;
        self.merge(list.events);
        self.enforce_caps();
        self.add_told();
    }

    /// Adds the events that the pages read so far should hold and do not, although the socket has told that they are no false
    /// alarms: the server read the page before that verdict (or before the event) was in its store. The next page begins after
    /// them, so no page would bring them.
    fn add_told(&mut self) {
        let left_out: Vec<EventDto> = self
            .judged
            .iter()
            .filter(|e| !Verdict::of(e).is_filtered() && self.within_the_pages(e))
            // One that is not over and not open on the socket either has closed since: how, only the server knows.
            .filter(|e| e.ended_at.is_some() || self.may_be_open(e.id))
            .filter(|e| self.query.as_ref().is_none_or(|q| q.matches_live(e)))
            .filter(|e| !self.cards.iter().any(|c| same_event(c, e)))
            .cloned()
            .collect();
        let Some(oldest) = left_out.iter().map(|e| e.started_at).min() else {
            return;
        };
        if self.query.is_none() {
            // Whether they belong to the list is not known (the page always calls `asks`; a list used without it must not lose an
            // event silently), so a requery and its repeat, which reaches the oldest, look for them.
            self.keep_repeat_base(Some(oldest), false);
            self.first = FirstPage::TakenRequeryDue;
            self.unlisted.look_again = true;
            return;
        }
        let ids: Vec<u64> = left_out.iter().map(|e| e.id).collect();
        self.merge(left_out);
        let added: Vec<(u64, i64)> = self
            .cards
            .iter()
            .filter(|c| ids.contains(&c.id))
            .map(|c| (c.id, c.started_at))
            .collect();
        if let Some(oldest) = added.iter().map(|(_, at)| *at).min() {
            self.unlisted.ids.extend(added.iter().map(|(id, _)| *id));
            self.keep_repeat_base(Some(oldest), false);
            self.unlisted.look_again = true;
        }
    }

    /// Whether the pages read so far reach back to `event`.
    fn within_the_pages(&self, event: &EventDto) -> bool {
        self.next.is_none()
            || self
                .page_end
                .is_some_and(|end| (event.started_at, event.id) >= end)
    }

    /// Whether the socket has not said that the event `id` is over.
    fn may_be_open(&self, id: u64) -> bool {
        self.known_open
            .as_ref()
            .is_none_or(|known| known.contains(&id))
    }

    /// Whether a requery must look, [`REPEAT_REQUERY_MS`] from now, for the events added in place of a page. Used once.
    pub const fn take_look_again(&mut self) -> bool {
        std::mem::replace(&mut self.unlisted.look_again, false)
    }

    /// Makes the look due again when `event`, just told, is new and can prove once it is stored that an added card is deleted
    /// ([`proves_past`]).
    fn look_if_proof(&mut self, event: &EventDto) {
        if self.knows(event) {
            return;
        }
        let added = || {
            self.cards
                .iter()
                .filter(|c| self.unlisted.ids.contains(&c.id))
        };
        if added().any(|c| proves_past(event.started_at, c)) {
            let oldest = added().map(|c| c.started_at).min();
            self.keep_repeat_base(oldest, false);
            self.unlisted.look_again = true;
        }
    }

    /// Gives the look up: more events than a requery can read are newer than the added cards. They stay until the next load.
    pub fn stop_looking(&mut self) {
        self.unlisted = Unlisted::default();
    }

    /// Whether cards wait for a requery that lists them.
    pub fn has_unlisted(&self) -> bool {
        !self.unlisted.ids.is_empty()
    }

    fn note_page_end(&mut self, events: &[EventDto]) {
        let oldest = events.iter().map(|e| (e.started_at, e.id));
        self.page_end = oldest.chain(self.page_end).min();
    }

    /// Takes `events` into the list: an id already shown is replaced by the incoming copy unless that would reopen a closed
    /// event or take back a verdict (`combine`); the rest are added, but for the false alarms unless they are asked for and
    /// the events that wait for their verdict; the list is sorted and cut at [`MAX_CARDS`]. Does not touch the page count or the
    /// cursor. Returns whether the list changed.
    pub fn merge(&mut self, events: Vec<EventDto>) -> bool {
        let before = self.cards.clone();
        for mut incoming in events {
            if let Some(told) = self.judged.iter().find(|j| same_event(j, &incoming)) {
                take_later_verdict(&mut incoming, told);
            }
            if let Some(waiting) = self.waiting.iter_mut().find(|w| same_event(w, &incoming)) {
                combine(waiting, incoming.clone());
                if Verdict::of(waiting) == Verdict::Pending {
                    continue;
                }
                incoming = waiting.clone();
                self.waiting.retain(|w| !same_event(w, &incoming));
            }
            match self.cards.iter_mut().find(|c| same_event(c, &incoming)) {
                Some(held) => combine(held, incoming),
                None => self.cards.push(incoming),
            }
        }
        self.apply_held();
        self.hide_filtered();
        self.cards.sort_by(newest_first);
        if self.cards.len() > MAX_CARDS {
            self.cards.truncate(MAX_CARDS);
            self.cut = true;
        }
        self.cards != before
    }

    /// Takes the false alarms out of the list, unless they are asked for, and remembers their verdict.
    fn hide_filtered(&mut self) {
        if self.show == Show::All {
            return;
        }
        let (hidden, shown) = std::mem::take(&mut self.cards)
            .into_iter()
            .partition(|c| Verdict::of(c).is_filtered());
        self.cards = shown;
        let hidden: Vec<EventDto> = hidden;
        for event in hidden {
            self.remember(event);
        }
    }

    /// Remembers the verdict of an event. One that is being judged has none to remember.
    fn remember(&mut self, event: EventDto) {
        if Verdict::of(&event) != Verdict::Pending {
            remember_one(&mut self.judged, event, MAX_JUDGED);
        }
    }

    /// Applies the remembered closes to the cards that are listed now and forgets them: a copy of an event that was read
    /// before it closed must not leave it open. Never reopens; a closed card gets only a later verdict.
    fn apply_held(&mut self) {
        let cards = &mut self.cards;
        self.held.retain(
            |closed| match cards.iter_mut().find(|c| same_event(c, closed)) {
                Some(card) => {
                    if card.ended_at.is_none() {
                        combine(card, closed.clone());
                    } else {
                        take_later_verdict(card, closed);
                    }
                    false
                }
                None => true,
            },
        );
    }

    fn note_open(&mut self, event: &EventDto) {
        let Some(known) = self.known_open.as_mut() else {
            return;
        };
        if event.ended_at.is_some() {
            known.remove(&event.id);
        } else if known.len() >= MAX_KNOWN_OPEN && !known.contains(&event.id) {
            self.known_open = None;
        } else {
            known.insert(event.id);
        }
    }

    /// Whether the list shows an open card that the socket does not say is open: it closed between the page's read and the
    /// socket's snapshot, and only a requery knows how it ended. `false` while no snapshot has arrived.
    pub fn open_unconfirmed(&self) -> bool {
        self.known_open.as_ref().is_some_and(|known| {
            self.cards
                .iter()
                .any(|c| c.ended_at.is_none() && !known.contains(&c.id))
        })
    }

    fn enforce_caps(&mut self) {
        if self.pages >= MAX_PAGES && self.next.is_some() {
            self.cut = true;
        }
    }

    /// One event from the socket: shown if it matches `query`, and not older than the oldest card while pages are still to
    /// come (those pages bring it). Returns whether the list changed.
    pub fn apply_live(&mut self, query: &Query, event: EventDto) -> bool {
        self.note_open(&event);
        self.asks(query);
        self.look_if_proof(&event);
        self.remember(event.clone());
        // The server has just spoken of it, so it is not deleted.
        self.unlisted.ids.remove(&event.id);
        if !query.matches_live(&event) {
            self.hold_close(event);
            return false;
        }
        // An event already shown is never older than the oldest card, so this only ever keeps out one that is not shown. The
        // oldest card may be newer than the end of the pages read (it became a false alarm and left): an event between the two
        // is in no page to come.
        let oldest = self.cards.last().map(|c| (c.started_at, c.id));
        let past_the_end = self.can_load_more()
            && oldest
                .into_iter()
                .chain(self.page_end)
                .min()
                .is_some_and(|end| (event.started_at, event.id) < end);
        if past_the_end {
            self.hold_close(event);
            return false;
        }
        if self.must_wait(&event) {
            self.waiting.push(event);
            return false;
        }
        self.merge(vec![event])
    }

    /// The server has stored what the user said of a card, and `event` is how it is now. A card takes it over, in its place; an
    /// event that is no card any more is not made one, but no older copy will bring its old verdict back. Returns whether the
    /// list changed.
    pub fn corrected(&mut self, event: EventDto) -> bool {
        self.remember(event.clone());
        self.cards.iter().any(|c| same_event(c, &event)) && self.merge(vec![event])
    }

    /// Remembers the close of an event that is not listed: its page may have been read before it.
    fn hold_close(&mut self, event: EventDto) {
        if event.ended_at.is_some() {
            remember_one(&mut self.held, event, MAX_HELD);
        }
    }

    /// Whether `event`, just told by the socket, waits for its verdict: it is being judged, the list neither shows it nor
    /// knows better, and there is room.
    fn must_wait(&self, event: &EventDto) -> bool {
        Verdict::of(event) == Verdict::Pending
            && !self.knows(event)
            && self.waiting.len() < MAX_WAITING
    }

    /// Whether the event is a card, waits, or has a remembered verdict.
    fn knows(&self, event: &EventDto) -> bool {
        [&self.cards, &self.waiting, &self.judged]
            .into_iter()
            .any(|list| list.iter().any(|e| same_event(e, event)))
    }

    /// [`Feed::apply_live`] for the page: the id of the event if it now begins to wait for its verdict. The page calls
    /// [`Feed::reveal`] with it after [`PENDING_WAIT_MS`].
    pub fn take_live(&mut self, query: &Query, event: EventDto) -> Option<u64> {
        let (id, before) = (event.id, self.waiting.len());
        self.apply_live(query, event);
        (self.waiting.len() > before).then_some(id)
    }

    /// The wait of the event `id` is over: it is shown as it is, if it still waits and belongs to the list. Returns whether the
    /// list changed.
    pub fn reveal(&mut self, query: &Query, id: u64) -> bool {
        let Some(at) = self.waiting.iter().position(|w| w.id == id) else {
            return false;
        };
        let event = self.waiting.remove(at);
        query.matches_live(&event) && self.merge(vec![event])
    }

    /// The cards that the server may have deleted: of the false alarms it keeps only the newest, so a card that is one, or that
    /// may have become one, and that is not open on the socket. Read before a requery, for [`Feed::drop_deleted`].
    pub fn deletable(&self) -> BTreeSet<u64> {
        self.cards
            .iter()
            .filter(|c| self.may_be_deleted(c))
            .map(|c| c.id)
            .collect()
    }

    /// [`Feed::deletable`] for a run of the requery. The repeat, which begins seconds after they were added, also decides about
    /// the cards that a page left out: an earlier run can still be ahead of the store.
    pub fn deletable_in(&self, pass: Pass) -> BTreeSet<u64> {
        let mut ids = self.deletable();
        if pass == Pass::Repeat {
            ids.extend(&self.unlisted.ids);
        }
        ids
    }

    /// Whether the event is over, and is a false alarm or may have become one.
    fn may_be_deleted(&self, card: &EventDto) -> bool {
        self.is_over(card) && matches!(Verdict::of(card), Verdict::Pending | Verdict::Filtered(_))
    }

    fn is_over(&self, card: &EventDto) -> bool {
        card.ended_at.is_some() || !self.may_be_open(card.id)
    }

    /// Takes the cards out that a complete requery shows to be deleted: they were `deletable` before it and still are, `query`
    /// asked for their time, and they are not among the ids it `listed`. A card that a page left out goes only if the store is
    /// past it (`proves_past`): it is no false alarm, and a store that is behind or cannot write does not list it either.
    pub fn drop_deleted(
        &mut self,
        query: &Query,
        deletable: &BTreeSet<u64>,
        listed: &BTreeSet<u64>,
    ) {
        // A listed false alarm is no card, but it is remembered.
        let newest_listed = self
            .cards
            .iter()
            .chain(&self.judged)
            .filter(|e| listed.contains(&e.id))
            .map(|e| e.started_at)
            .max();
        let deleted = |c: &EventDto| {
            self.unlisted.ids.contains(&c.id)
                && self.is_over(c)
                && newest_listed.is_some_and(|at| proves_past(at, c))
        };
        let gone: Vec<u64> = self
            .cards
            .iter()
            .filter(|c| deletable.contains(&c.id) && !listed.contains(&c.id))
            .filter(|c| self.may_be_deleted(c) || deleted(c))
            .filter(|c| query.spans(c))
            .map(|c| c.id)
            .collect();
        self.cards.retain(|c| !gone.contains(&c.id));
        // Nor may the memory bring one back at the next load.
        for memory in [&mut self.judged, &mut self.held] {
            memory.retain(|e| !(gone.contains(&e.id) && self.unlisted.ids.contains(&e.id)));
        }
        self.unlisted
            .ids
            .retain(|id| !listed.contains(id) && !gone.contains(id));
    }

    /// The events open at a snapshot: the ones that match `query` join the list. Returns `true` when the list holds an open
    /// card the snapshot omits (it closed while the socket was away, and only a requery knows how it ended).
    ///
    /// `requery` says the caller will requery because of this snapshot (a reconnect). When it will, or when a card is
    /// omitted (so the page requeries), the base to count from is saved before the merge, which moves the newest card
    /// forward. When no requery follows, nothing is saved: a base nothing takes would outlive the snapshot and send a
    /// requery hours later back to this moment.
    ///
    /// Returns whether the page must requery NOW. Only this return decides: the socket's own `requery` flag is an input, never a
    /// second trigger. Before the load's first page it is always `false` (the requery is deferred, see below); after it, it is
    /// `requery`, a late first snapshot, or an open card the snapshot omits.
    ///
    /// Two orders change that. The FIRST snapshot (none before, on any load) after the load's first page was taken asks for a
    /// requery whatever `requery` says: the socket was not listening while the page was read, so an event that opened and
    /// closed in between is in neither (returns `true`, base saved). A snapshot BEFORE the first page (after a clear) saves
    /// no base and returns `false`: the requery it needs (a reconnect's, or the first snapshot ever's, since the page may
    /// have been read before it) is deferred to [`Feed::take_deferred_requery`], after the page.
    pub fn apply_snapshot(&mut self, query: &Query, open: Vec<EventDto>, requery: bool) -> bool {
        self.asks(query);
        for event in &open {
            self.remember(event.clone());
        }
        // What waits is treated as the cards are, or one that the snapshot omits would appear as open later.
        for event in std::mem::take(&mut self.waiting) {
            if query.matches_live(&event) {
                self.merge(vec![event]);
            }
        }
        let reconnect = requery;
        let first_ever = !self.snapshot_seen;
        let first_taken = !matches!(self.first, FirstPage::Waiting | FirstPage::WaitingDeferred);
        let late_first = first_taken && first_ever;
        self.snapshot_seen = true;
        if !first_taken {
            // The first page may have been read before this snapshot (a response still in flight): the gap between them is
            // covered only by a requery, so the first snapshot ever defers one too.
            if requery || first_ever {
                self.first = FirstPage::WaitingDeferred;
            }
            self.known_open =
                (open.len() <= MAX_KNOWN_OPEN).then(|| open.iter().map(|o| o.id).collect());
            let matching: Vec<EventDto> =
                open.into_iter().filter(|e| query.matches_live(e)).collect();
            self.merge(matching);
            return false;
        }
        let requery = requery || late_first;
        let omitted_open = self
            .cards
            .iter()
            .filter(|c| c.ended_at.is_none() && !open.iter().any(|o| o.id == c.id))
            .map(|c| c.started_at);
        let missing = omitted_open.clone().next().is_some();
        if requery || missing {
            // Read now: the merge below moves the newest card forward, and a long gap's requery must count from before it.
            let base = omitted_open.chain(self.newest_started()).min();
            // A reconnect counts back an hour; a gap of only the page read and this first snapshot, or a card that closed
            // meanwhile, does not (everything open at the read is a card; the base is at or before the oldest of them).
            self.keep_older_base(base, reconnect);
        }
        self.known_open =
            (open.len() <= MAX_KNOWN_OPEN).then(|| open.iter().map(|o| o.id).collect());
        let matching: Vec<EventDto> = open.into_iter().filter(|e| query.matches_live(e)).collect();
        self.merge(matching);
        requery || missing
    }
}

/// Takes `incoming`, another copy of the event `held`, unless that would reopen it; the later verdict of the two stays.
fn combine(held: &mut EventDto, mut incoming: EventDto) {
    if held.ended_at.is_some() && incoming.ended_at.is_none() {
        take_later_verdict(held, &incoming);
    } else {
        take_later_verdict(&mut incoming, held);
        *held = incoming;
    }
}

/// Whether two copies are of one event. The id alone does not say so: a server that was set back to an older store gives ids out
/// again.
fn same_event(a: &EventDto, b: &EventDto) -> bool {
    a.id == b.id && a.started_at == b.started_at && a.camera == b.camera
}

/// Whether the store, once it holds an event that began at `started_at`, must have held `card` before. The server writes in the
/// order it tells the socket (`wardenlens-cli`, `wiring/events/queue.rs`), and it has told the end of an event at most
/// [`REQUERY_SLACK_MS`] after it. The time that has passed proves nothing: the server repeats a failed write for ever. An event
/// whose end is not known has lasted [`MAX_EVENT_DURATION_MS`] at most.
fn proves_past(started_at: i64, card: &EventDto) -> bool {
    let end = card
        .ended_at
        .unwrap_or_else(|| card.started_at.saturating_add(MAX_EVENT_DURATION_MS));
    started_at > end.saturating_add(REQUERY_SLACK_MS)
}

/// Puts `event` into a memory of at most `max` events, one per id; the one told longest ago goes first.
fn remember_one(memory: &mut Vec<EventDto>, mut event: EventDto, max: usize) {
    if let Some(at) = memory.iter().position(|h| h.id == event.id) {
        let mut held = memory.remove(at);
        if same_event(&held, &event) {
            combine(&mut held, event);
            event = held;
        }
    } else if memory.len() >= max {
        memory.remove(0);
    }
    memory.push(event);
}

/// The address that plays the event's clip: its camera, two seconds before its start. `None` when the camera id is not a
/// path segment or the time is not one the playback route reads.
pub fn card_href(event: &EventDto) -> Option<String> {
    // `playback_path` refuses an id that is not a path segment and a time the route cannot read.
    playback_path(&event.camera, event.started_at.saturating_sub(CLIP_LEAD_MS))
}

/// `2026-01-15 12:00:00 UTC`, or `unknown time` outside the dates the UI can write.
pub fn start_text(ms: i64) -> String {
    rfc3339(ms)
        .and_then(|text| text.get(..19).map(|head| head.replace('T', " ")))
        .map_or_else(|| "unknown time".to_owned(), |head| format!("{head} UTC"))
}

/// `ongoing` for an open event, otherwise the two largest units of its length (`1 h 2 min`, `3 min 5 s`, `45 s`). An end
/// before the start counts as zero.
pub fn duration_text(event: &EventDto) -> String {
    let Some(end) = event.ended_at else {
        return "ongoing".to_owned();
    };
    let total_secs = end.saturating_sub(event.started_at).max(0) / 1000;
    let (hours, minutes, seconds) = (total_secs / 3600, total_secs % 3600 / 60, total_secs % 60);
    match (hours, minutes, seconds) {
        (0, 0, s) => format!("{s} s"),
        (0, m, 0) => format!("{m} min"),
        (0, m, s) => format!("{m} min {s} s"),
        (h, 0, _) => format!("{h} h"),
        (h, m, _) => format!("{h} h {m} min"),
    }
}

/// Whether the Recent page has rendered its first data load: the first page answered (well or not: the failure notice is
/// what the page then shows) and the camera list answered (the names and the camera menu).
pub fn recent_data_ready(events: Load, cameras_answered: bool) -> bool {
    events != Load::Loading && cameras_answered
}

/// The notice above the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    /// Nothing to say.
    None,
    /// The first page is on its way.
    Loading,
    /// The first page could not be read and no card is shown.
    Failed,
    /// The first page came back with nothing.
    Empty,
}

impl Notice {
    /// The notice for the state of the first load and the number of cards shown. Cards that arrived live while the first
    /// page failed are shown, so the failure notice is for an empty list only.
    pub const fn of(load: Load, cards: usize) -> Self {
        match (load, cards) {
            (Load::Loading, 0) => Notice::Loading,
            (Load::Failed, 0) => Notice::Failed,
            (Load::Ready, 0) => Notice::Empty,
            _ => Notice::None,
        }
    }

    /// [`Notice::of`] for a list with pages still to come: an empty one is not known to be empty yet (what was on it became false
    /// alarms), the next page is on its way. `page_failed`: that page could not be read, and the page says so elsewhere.
    pub fn over(load: Load, feed: &Feed, page_failed: bool) -> Self {
        match Self::of(load, feed.cards().len()) {
            Notice::Empty if feed.can_load_more() && page_failed => Notice::None,
            Notice::Empty if feed.can_load_more() => Notice::Loading,
            notice => notice,
        }
    }

    /// The `data-notice` value.
    pub const fn attribute(self) -> &'static str {
        match self {
            Notice::None => "none",
            Notice::Loading => "loading",
            Notice::Failed => "error",
            Notice::Empty => "empty",
        }
    }

    /// The text shown.
    pub const fn text(self) -> &'static str {
        match self {
            Notice::None => "",
            Notice::Loading => "Loading events\u{2026}",
            Notice::Failed => "Could not load the events.",
            Notice::Empty => "No events match these filters.",
        }
    }
}

#[cfg(test)]
#[path = "recent_tests.rs"]
mod tests;
