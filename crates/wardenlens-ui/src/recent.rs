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
//! **Times are UTC.** The day and zone helpers of task #310 are not on main yet, so cards show UTC, labelled as such.

use std::collections::BTreeSet;

use crate::api::types::{EventDto, EventList};
use crate::routes::playback_path;
use crate::tiles::Load;
use crate::timeline::rfc3339;

/// How far past the browser's clock a kind requery reaches: the server's clock may run ahead of the browser's (as
/// `Query::matches_live` already allows), and an event it dates a little ahead must not fall outside `to`.
pub const KIND_REQUERY_SLACK_MS: i64 = 60_000;
/// Events per request. The server accepts 1 to 1,000.
pub const PAGE_LIMIT: u32 = 50;
/// Most pages the list loads before it stops asking for more.
pub const MAX_PAGES: usize = 10;
/// Most cards the list holds: the pages that can be loaded and a hundred live arrivals. Past it the oldest cards go.
pub const MAX_CARDS: usize = 600;
/// How far before the newest card a requery without lookback counts: events dated a little before a newer one that the
/// server stored after the page was read. Event times are the server's wall-clock arrival stamps (ADR 0007), not camera
/// clocks; the real bound is a rate-limited deferred open, which becomes visible up to 4 pending entries x 10 s = 40 s after
/// its start (ADR 0007 rule 7 and the `max_open` row of section 5), so a minute covers it. A backward step of the server's
/// clock is not covered (#623). Far below a page of events on any ordinary camera, so the requery stays one request.
pub const REQUERY_SLACK_MS: i64 = 60_000;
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
/// Most ids the list remembers as open on the socket; past it the list stops checking (it cannot be sure).
pub const MAX_KNOWN_OPEN: usize = 8192;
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

/// What the user chose: a camera, a kind and a range. Built only through the builders, which keep a kind and the range
/// "any time" apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    pub(crate) camera: Option<String>,
    pub(crate) kind: Option<String>,
    pub(crate) range: Range,
}

impl Default for Filter {
    fn default() -> Self {
        Self {
            camera: None,
            kind: None,
            range: Range::Last24h,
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

/// The cards, newest first, one per event id, bounded by [`MAX_CARDS`] and [`MAX_PAGES`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Feed {
    cards: Vec<EventDto>,
    next: Option<String>,
    pages: usize,
    cut: bool,
    /// Closes that arrived for events not listed yet, oldest first, one per id; applied when the event is listed. Survives a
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
        self.pending_base = match (self.pending_base, base) {
            (PendingBase::FromFilterStart, _) | (_, None) => PendingBase::FromFilterStart,
            (PendingBase::From { at, lookback: old }, Some(new)) => PendingBase::From {
                at: at.min(new),
                lookback: old || lookback,
            },
            (PendingBase::NoneSaved, Some(new)) => PendingBase::From { at: new, lookback },
        };
    }

    /// Says the list is cut: a requery stopped at its page cap with more still on the server.
    pub const fn mark_cut(&mut self) {
        self.cut = true;
    }

    /// Empties the list: a filter changed.
    pub fn clear(&mut self) {
        *self = Self {
            held: std::mem::take(&mut self.held),
            known_open: self.known_open.take(),
            snapshot_seen: self.snapshot_seen,
            ..Self::default()
        };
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
        self.next = list.next_cursor;
        self.merge(list.events);
        self.enforce_caps();
    }

    /// Adds the next page. A page that arrives with nothing loaded counts as the first.
    pub fn append(&mut self, list: EventList) {
        self.pages = self.pages.saturating_add(1);
        self.next = list.next_cursor;
        self.merge(list.events);
        self.enforce_caps();
    }

    /// Takes `events` into the list: an id already shown is replaced by the incoming copy unless that would reopen a closed
    /// event; the rest are added; the list is sorted and cut at [`MAX_CARDS`]. Does not touch the page count or the cursor.
    /// Returns whether the list changed.
    pub fn merge(&mut self, events: Vec<EventDto>) -> bool {
        let before = self.cards.clone();
        for incoming in events {
            match self.cards.iter_mut().find(|c| c.id == incoming.id) {
                Some(held) => {
                    if held.ended_at.is_none() || incoming.ended_at.is_some() {
                        *held = incoming;
                    }
                }
                None => self.cards.push(incoming),
            }
        }
        self.apply_held();
        self.cards.sort_by(newest_first);
        if self.cards.len() > MAX_CARDS {
            self.cards.truncate(MAX_CARDS);
            self.cut = true;
        }
        self.cards != before
    }

    /// Applies the remembered closes to the cards that are listed now and forgets them: a copy of an event that was read
    /// before it closed must not leave it open. Never reopens, never touches a closed card.
    fn apply_held(&mut self) {
        let cards = &mut self.cards;
        self.held.retain(
            |closed| match cards.iter_mut().find(|c| c.id == closed.id) {
                Some(card) => {
                    if card.ended_at.is_none() {
                        *card = closed.clone();
                    }
                    false
                }
                None => true,
            },
        );
    }

    fn hold(&mut self, closed: EventDto) {
        if let Some(held) = self.held.iter_mut().find(|h| h.id == closed.id) {
            *held = closed;
            return;
        }
        if self.held.len() >= MAX_HELD {
            self.held.remove(0);
        }
        self.held.push(closed);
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
        if !query.matches_live(&event) {
            return false;
        }
        // An event already shown is never older than the oldest card, so this only ever keeps out one that is not shown.
        let past_the_end = self.can_load_more()
            && self.cards.last().is_some_and(|oldest| {
                (event.started_at, event.id) < (oldest.started_at, oldest.id)
            });
        if past_the_end {
            // Its page may have been read before it closed: remember the close for when that page is taken.
            if event.ended_at.is_some() {
                self.hold(event);
            }
            return false;
        }
        self.merge(vec![event])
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
