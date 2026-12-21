//! The pure half of recorded playback in the full-screen view (task #309, ADR 0008 section 10): the timeline's
//! pixel-to-time mapping, the recorded spans, the previous and next segment, the clip request window, the RFC 3339
//! text the clip and recordings routes take, the clip's response headers and the playhead they give, the speeds and
//! the notices.
//!
//! Nothing here touches a browser type, so the native tests run exactly the code the wasm view runs (`live.rs`,
//! `recorded.rs`). Every time is UTC Unix milliseconds (`i64`), the unit of the API.

use crate::api::client::parse_retry_after;
use crate::stream::plan::{Answer, Why};

/// The first instant the UI shows or asks for: 2000-01-01T00:00:00Z. A time before it is never a recording (the
/// recorder's own bound, `MIN_WALL_CLOCK_MS`).
pub const MIN_WALL_MS: i64 = 946_684_800_000;
/// The first instant after the accepted range: 2100-01-01T00:00:00Z. The range is bounded so that the date text is
/// always four digits.
pub const MAX_WALL_MS: i64 = 4_102_444_800_000;

/// What the timeline shows: the last hour. A longer view, a day picker and the archive are task #310.
pub const WINDOW_MS: i64 = 3_600_000;
/// How long a clip asked for one click is: a minute. The response is one `Blob` in memory, so a short span starts
/// quickly and costs little; the player asks for the next minute when one ends. The server's cap
/// (`clip.max_span_secs`) is 300 s at its default.
pub const CLIP_SPAN_MS: i64 = 60_000;
/// What an arrow key moves the playhead by.
pub const SEEK_STEP_MS: i64 = 10_000;
/// How much of a span's end is kept playable: a click or a step that would play from the span's end (or past it) plays
/// from this far before it instead. The clip route is half-open, so a clip from exactly a span's end holds none of it
/// (it is "no recording", or the recording after it); a span shorter than this plays from its start.
pub const PLAY_TAIL_MS: i64 = SEEK_STEP_MS;
/// Two recorded segments that are no further apart than this are one span on the timeline: the recorder's segments
/// follow each other within a second or two, and the clip planner joins segments up to
/// `MAX_SEGMENT_OVERLAP_MS` (5 s) before the end of the previous one.
pub const MERGE_GAP_MS: i64 = 5_000;
/// A playhead this far into a segment or less makes "previous" go to the segment before it, not to its own start.
pub const PREVIOUS_GRACE_MS: i64 = 1_000;
/// The most pages of the recordings listing read (a page is at most [`PAGE_LIMIT`] segments). A bound on a response
/// that never ends (SEC-2).
pub const MAX_PAGES: usize = 5;
/// The page size asked of the recordings listing (the route's maximum).
pub const PAGE_LIMIT: u32 = 1000;
/// The most segments kept from the listing: the pages bound it, this bounds a page that returns more than it was asked.
pub const MAX_SEGMENTS: usize = 5_000;
/// The largest clip the UI loads into memory, bytes: the server's default `clip.max_bytes` (ADR 0008 section 10).
pub const MAX_CLIP_BYTES: u64 = 512 * 1024 * 1024;
/// How many times a clip request that was answered `429` or `503` is repeated (ADR 0008 section 4).
pub const MAX_CLIP_RETRIES: u32 = 3;
/// The longest `Retry-After` the clip request waits out, seconds. A server that asks for more is treated as busy and the
/// request is given up (`Notice::Busy`), so a page never sits in "Loading" for minutes or days.
pub const MAX_RETRY_WAIT_SECS: u32 = 60;
/// How long the object URL of a download stays valid after the link was clicked: the browser has long since read it.
pub const DOWNLOAD_URL_LIFETIME_MS: i32 = 60_000;

/// The width of the timeline's drawing, in its own units (the SVG `viewBox`): the SVG scales to the element, so a
/// rectangle's position is a time mapped onto this many units, whatever the element's width in CSS pixels.
pub const DRAW_WIDTH: u32 = 1000;
/// The narrowest a span is drawn, in drawing units: a recording shorter than that stays visible and clickable.
pub const MIN_SPAN_UNITS: u32 = 2;
/// How far from a span a click still counts as on it, milliseconds: what the drawing can show of a span beyond its true
/// ends. A span is drawn from its start rounded to a drawing unit, at least [`MIN_SPAN_UNITS`] wide, so its rectangle
/// reaches at most half a unit before its start and `MIN_SPAN_UNITS` and a half after it; one more unit of margin covers
/// the rounding of the click itself. A drawing unit is `WINDOW_MS / DRAW_WIDTH` ms.
pub const CLICK_SLACK_MS: i64 = 3 * WINDOW_MS / 1000;

const _: () = assert!(DRAW_WIDTH == 1000 && MIN_SPAN_UNITS == 2);

// ---- pixels and time ----------------------------------------------------------------------------------------------

/// A time axis: `width` pixels for the span `start_ms..end_ms`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Axis {
    start_ms: i64,
    end_ms: i64,
    width: u32,
}

#[expect(
    clippy::as_conversions,
    clippy::cast_precision_loss,
    reason = "a span of at most 2^53 ms is exact in an f64, and every value here is bounded by MAX_WALL_MS (about 2^42)"
)]
fn to_f64(value: i64) -> f64 {
    value as f64
}

#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "the value is finite and was clamped to the axis, whose span is at most MAX_WALL_MS, so it fits an i64"
)]
fn round_to_i64(value: f64) -> i64 {
    value.round() as i64
}

impl Axis {
    /// An axis of `width` pixels over `start_ms..end_ms`. `None` for an empty or reversed span, a span outside the
    /// accepted range or no width.
    #[must_use]
    pub fn new(start_ms: i64, end_ms: i64, width: u32) -> Option<Self> {
        let inside = |t: i64| (MIN_WALL_MS..=MAX_WALL_MS).contains(&t);
        (end_ms > start_ms && inside(start_ms) && inside(end_ms) && width > 0).then_some(Self {
            start_ms,
            end_ms,
            width,
        })
    }

    /// The pixel offset of `ms`, clamped to `0..=width`.
    #[must_use]
    pub fn ms_to_px(&self, ms: i64) -> f64 {
        let span = self.end_ms.saturating_sub(self.start_ms);
        let offset = ms
            .clamp(self.start_ms, self.end_ms)
            .saturating_sub(self.start_ms);
        to_f64(offset) / to_f64(span) * f64::from(self.width)
    }

    /// The time at pixel offset `px`, rounded to the nearest millisecond. A position outside the axis is clamped to
    /// its ends and a NaN is its start, so a stray pointer event never produces a time outside the window.
    #[must_use]
    pub fn px_to_ms(&self, px: f64) -> i64 {
        let width = f64::from(self.width);
        let px = if px.is_nan() { 0.0 } else { px };
        let span = self.end_ms.saturating_sub(self.start_ms);
        // An infinity saturates in the conversion and the clamp brings every position inside the axis.
        let offset = round_to_i64(px / width * to_f64(span)).clamp(0, span);
        self.start_ms.saturating_add(offset)
    }

    /// The pixel offset of `ms` rounded to a whole pixel, `0..=width`.
    #[must_use]
    pub fn whole_px(&self, ms: i64) -> u32 {
        u32::try_from(round_to_i64(self.ms_to_px(ms)))
            .unwrap_or(0)
            .min(self.width)
    }

    /// The rectangle `(x, width)`, in whole units of this axis, that draws `start_ms..end_ms`: at least `min_width` wide
    /// (a recording shorter than a pixel stays visible) and inside the axis. The page's axis is [`DRAW_WIDTH`] units wide,
    /// which the SVG stretches to the element: a rectangle edge is a whole drawing unit, not a whole CSS pixel.
    #[must_use]
    pub fn span_rect(&self, start_ms: i64, end_ms: i64, min_width: u32) -> (u32, u32) {
        let x = self
            .whole_px(start_ms)
            .min(self.width.saturating_sub(min_width));
        let width = self.whole_px(end_ms).saturating_sub(x).max(min_width);
        (x, width)
    }

    /// The `x` of a mark `mark_width` wide centred on `ms`, kept inside the axis.
    #[must_use]
    pub fn mark_x(&self, ms: i64, mark_width: u32) -> u32 {
        self.whole_px(ms)
            .saturating_sub(mark_width.div_euclid(2))
            .min(self.width.saturating_sub(mark_width))
    }

    /// The width of one pixel in milliseconds: the resolution of a click.
    #[must_use]
    pub fn ms_per_px(&self) -> i64 {
        let span = self.end_ms.saturating_sub(self.start_ms);
        round_to_i64(to_f64(span) / f64::from(self.width)).max(1)
    }

    /// The axis start.
    #[must_use]
    pub const fn start_ms(&self) -> i64 {
        self.start_ms
    }

    /// The axis end.
    #[must_use]
    pub const fn end_ms(&self) -> i64 {
        self.end_ms
    }
}

// ---- recorded spans -----------------------------------------------------------------------------------------------

/// A stretch of recording with no gap: the segments of the listing merged by [`merge_spans`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    /// The start of the first segment.
    pub start_ms: i64,
    /// The end of the last segment.
    pub end_ms: i64,
}

/// A recorded segment as the timeline needs it: its start and its end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Recorded {
    /// The start, UTC ms.
    pub start_ms: i64,
    /// The end, UTC ms.
    pub end_ms: i64,
}

/// Merges `segments` (any order) into spans: two segments no further apart than [`MERGE_GAP_MS`] (or overlapping) are
/// one span. A segment that ends before it starts is dropped (the listing never sends one).
#[must_use]
pub fn merge_spans(segments: &[Recorded]) -> Vec<Span> {
    let mut sorted: Vec<Recorded> = segments
        .iter()
        .copied()
        .filter(|s| s.end_ms >= s.start_ms)
        .collect();
    sorted.sort_by_key(|s| (s.start_ms, s.end_ms));
    let mut spans: Vec<Span> = Vec::new();
    for s in sorted {
        match spans.last_mut() {
            Some(last) if s.start_ms <= last.end_ms.saturating_add(MERGE_GAP_MS) => {
                last.end_ms = last.end_ms.max(s.end_ms);
            }
            _ => spans.push(Span {
                start_ms: s.start_ms,
                end_ms: s.end_ms,
            }),
        }
    }
    spans
}

/// The span that holds `ms` (an end included: a click on the last pixel of a span is on it).
#[must_use]
pub fn span_containing(spans: &[Span], ms: i64) -> Option<usize> {
    spans
        .iter()
        .position(|s| s.start_ms <= ms && ms <= s.end_ms)
}

/// The latest time that can be played from in `span`: [`PLAY_TAIL_MS`] before its end, never before its start (a span
/// shorter than that plays from its start). Before the end for every span that is not empty.
const fn playable_end(span: &Span) -> i64 {
    let latest = span.end_ms.saturating_sub(PLAY_TAIL_MS);
    if latest > span.start_ms {
        latest
    } else {
        span.start_ms
    }
}

/// Where playing `span` from `ms` starts: `ms` itself when it is on the span before its end (the click is honoured, down to
/// the last millisecond), the span's start when it is before it, and `playable_end` when it is at or past the end.
/// Never the span's exclusive end, for a span that is not empty.
fn play_in(span: &Span, ms: i64) -> i64 {
    if ms >= span.end_ms {
        playable_end(span)
    } else {
        span.start_ms.max(ms)
    }
}

/// The distance in milliseconds from `ms` to `span`: nothing inside it, an end included.
fn distance_to(span: &Span, ms: i64) -> i64 {
    if ms < span.start_ms {
        span.start_ms.saturating_sub(ms)
    } else {
        ms.saturating_sub(span.end_ms).max(0)
    }
}

/// Where a click at `ms` plays from, agreeing with what the timeline draws. A click on a span, or within
/// [`CLICK_SLACK_MS`] of one (the rectangle of a short recording is drawn wider than the recording), plays that span
/// from `ms` clamped into the span (a time at or past its end is `playable_end`, never the exclusive end: the clip
/// route has nothing there); where two spans are in reach, the nearer (on an equal distance, the earlier span).
/// Anywhere else a click in a gap plays the start of the next span, and after the last one it plays nothing. `spans`
/// is in time order, as [`merge_spans`] returns it.
#[must_use]
pub fn play_from(spans: &[Span], ms: i64) -> Option<i64> {
    play_on(spans, ms, CLICK_SLACK_MS).or_else(|| play_at_or_after(spans, ms))
}

/// [`play_from`] without the fallback: where a click at `ms` plays from when it is on a span or within `slack_ms` of one
/// (the nearer span, the earlier on a tie), `None` anywhere else. The slack is what the drawing shows beyond a span's true
/// ends, so it depends on the window drawn: [`CLICK_SLACK_MS`] for the full-screen view's hour, three drawing units for any
/// other (the Archive page's day).
#[must_use]
pub fn play_on(spans: &[Span], ms: i64, slack_ms: i64) -> Option<i64> {
    spans
        .iter()
        .map(|s| (distance_to(s, ms), s))
        .filter(|&(d, _)| d <= slack_ms)
        .min_by_key(|&(d, s)| (d, s.start_ms))
        .map(|(_, s)| play_in(s, ms))
}

/// Where playback goes on from `ms`, exactly: `ms` itself inside a span, otherwise the start of the next span, and
/// `None` after the last one. At a span's end exactly, the span's `playable_end` (the end holds nothing to play). No
/// slack: a position that is not on a span is not pulled back onto it. For the keyboard and the clip that follows a
/// clip, which move forward from a known time.
#[must_use]
pub fn play_at_or_after(spans: &[Span], ms: i64) -> Option<i64> {
    spans
        .iter()
        .find(|s| s.end_ms >= ms)
        .map(|s| play_in(s, ms))
}

/// Where playback goes on forward from `ms`: `ms` itself inside a span (its end excluded: nothing is left to play
/// there), otherwise the start of the next span, `None` after the last one.
fn forward_from(spans: &[Span], ms: i64) -> Option<i64> {
    spans
        .iter()
        .find(|s| s.end_ms > ms)
        .map(|s| s.start_ms.max(ms))
}

/// Where an arrow key moves the playhead `here`: a step of [`SEEK_STEP_MS`] in `direction` (positive: forward). A step
/// forward plays any time strictly before the end of a span (the tail rule of a click does not apply), else the start
/// of the next span; it never goes back. A step back goes to the recording at or after the target, never forward past
/// `here`; `None` is no move. A step back at (or within [`PREVIOUS_GRACE_MS`] after) the start of a span goes to the
/// playable tail of the span before it.
#[must_use]
pub fn step_target(spans: &[Span], here: i64, direction: i64) -> Option<i64> {
    if direction < 0
        && let Some(i) = span_containing(spans, here)
        && let Some(s) = spans.get(i)
        && here.saturating_sub(s.start_ms) <= PREVIOUS_GRACE_MS
        && let Some(prev) = i.checked_sub(1).and_then(|p| spans.get(p))
    {
        return Some(playable_end(prev)).filter(|&from| from < here);
    }
    let target = here.saturating_add(direction.signum().saturating_mul(SEEK_STEP_MS));
    if direction > 0 {
        forward_from(spans, target)
    } else {
        play_at_or_after(spans, target).filter(|&from| from <= here)
    }
}

/// Whether a control that plays `target` must ask the player to load explicitly: when `target` is the time the address
/// already holds, going there changes nothing the player watches, so a same-spot click, a step that lands where it is
/// or a retry after a refused clip would do nothing. A different target loads through the address; going live clears
/// through it.
#[must_use]
pub fn reload_needed(target: Option<i64>, at: Option<i64>) -> bool {
    target.is_some() && target == at
}

/// Where playback goes on when a clip that ended at `end_ms` is over: the recording that follows it (`forward_from` the
/// next millisecond: inside the same span, or across a gap the start of the next one), or `None` (go live) when the clip
/// reached the end of the last recorded span, so there is nothing recorded left to ask for.
#[must_use]
pub fn continue_after(spans: &[Span], end_ms: i64) -> Option<i64> {
    let last = spans.last()?;
    if end_ms >= last.end_ms.saturating_sub(MERGE_GAP_MS) {
        return None;
    }
    forward_from(spans, end_ms.saturating_add(1))
}

/// The start of the segment before the playhead `ms`: the latest start more than [`PREVIOUS_GRACE_MS`] before it.
/// `starts` is in any order.
#[must_use]
pub fn previous_start(starts: &[i64], ms: i64) -> Option<i64> {
    let limit = ms.saturating_sub(PREVIOUS_GRACE_MS);
    starts.iter().copied().filter(|&s| s < limit).max()
}

/// The start of the segment after the playhead `ms`: the earliest start after it.
#[must_use]
pub fn next_start(starts: &[i64], ms: i64) -> Option<i64> {
    starts.iter().copied().filter(|&s| s > ms).min()
}

// ---- the clip request ---------------------------------------------------------------------------------------------

/// The `from` and `to` of the clip that plays from `from_ms` when it is `now_ms`: [`CLIP_SPAN_MS`] long, ending no
/// later than now (the server clamps `to` to its own clock and refuses a `from` that is not before it). `None` when
/// `from_ms` is outside the accepted range or not before `now_ms`.
#[must_use]
pub fn clip_window(from_ms: i64, now_ms: i64) -> Option<(i64, i64)> {
    if !(MIN_WALL_MS..MAX_WALL_MS).contains(&from_ms) || from_ms >= now_ms {
        return None;
    }
    let to = from_ms.saturating_add(CLIP_SPAN_MS).min(now_ms);
    Some((from_ms, to))
}

/// What to do after a page of the recordings listing: ask for the next one, or stop (`cut`: the listing had more to give than
/// the bounds [`MAX_PAGES`] and [`MAX_SEGMENTS`] let the page read, so what it shows is partial).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Paging {
    /// Read the next page.
    Next,
    /// Stop reading.
    Done {
        /// Part of the listing was left unread (or dropped).
        cut: bool,
    },
}

/// The step after the page that made `pages_read` pages: `has_next` is whether the page named a next cursor, `kept` how many
/// segments the page keeps after the bound of [`MAX_SEGMENTS`], and `overflowed` whether that bound dropped any (a page
/// that returned more than it was asked).
#[must_use]
pub fn paging(has_next: bool, kept: usize, overflowed: bool, pages_read: usize) -> Paging {
    if !has_next {
        return Paging::Done { cut: overflowed };
    }
    if kept >= MAX_SEGMENTS || pages_read >= MAX_PAGES {
        return Paging::Done { cut: true };
    }
    Paging::Next
}

/// The date text of `ms` for the listing and clip routes: `YYYY-MM-DDTHH:MM:SS.mmmZ`, UTC. `None` outside
/// [`MIN_WALL_MS`]..[`MAX_WALL_MS`].
#[must_use]
pub fn rfc3339(ms: i64) -> Option<String> {
    let c = civil(ms)?;
    Some(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        c.year, c.month, c.day, c.hour, c.minute, c.second, c.millis
    ))
}

/// The clock text of `ms`, `HH:MM:SS` in UTC. `None` outside the accepted range.
#[must_use]
pub fn clock_text(ms: i64) -> Option<String> {
    let c = civil(ms)?;
    Some(format!("{:02}:{:02}:{:02}", c.hour, c.minute, c.second))
}

struct Civil {
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    millis: i64,
}

const fn is_leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

const fn month_days(year: i64, month: i64) -> i64 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// The calendar fields of `ms`. The year loop runs at most 100 times (2000 to 2099) and the month loop 12.
fn civil(ms: i64) -> Option<Civil> {
    if !(MIN_WALL_MS..MAX_WALL_MS).contains(&ms) {
        return None;
    }
    let total_secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000);
    let mut days = total_secs
        .div_euclid(86_400)
        .saturating_sub(MIN_WALL_MS.div_euclid(86_400_000));
    let secs_of_day = total_secs.rem_euclid(86_400);
    let mut year = 2000_i64;
    loop {
        let len = if is_leap(year) { 366 } else { 365 };
        if days < len {
            break;
        }
        days = days.saturating_sub(len);
        year = year.saturating_add(1);
    }
    let mut month = 1_i64;
    while month < 12 && days >= month_days(year, month) {
        days = days.saturating_sub(month_days(year, month));
        month = month.saturating_add(1);
    }
    Some(Civil {
        year,
        month,
        day: days.saturating_add(1),
        hour: secs_of_day.div_euclid(3600),
        minute: secs_of_day.rem_euclid(3600).div_euclid(60),
        second: secs_of_day.rem_euclid(60),
        millis,
    })
}

// ---- the clip's response headers ---------------------------------------------------------------------------------

/// The longest `Wardenlens-Clip-Segment-Map` accepted (ADR 0008 section 10: at most 1 KiB).
const MAX_MAP_BYTES: usize = 1024;
/// The most entries of the segment map (ADR 0008 section 10: 32).
const MAX_MAP_ENTRIES: usize = 32;

/// What the clip's headers say (ADR 0008 section 10).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipInfo {
    /// `Wardenlens-Clip-Start-Ms`: the wall time of the first included fragment.
    pub start_ms: i64,
    /// `Wardenlens-Clip-End-Ms`: the wall time of the end of the last included fragment.
    pub end_ms: i64,
    /// `Wardenlens-Clip-Segment-Map`: `(media offset ms, wall ms)` per included segment, in order.
    pub map: Vec<(i64, i64)>,
}

/// A non-negative decimal number of at most 19 digits that fits an `i64`.
fn parse_ms(text: &str) -> Option<i64> {
    let ok = (1..=19).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit());
    if ok { text.parse().ok() } else { None }
}

/// Reads the segment map `<media_offset_ms>@<wall_ms>,...`. `None` for anything else: more than 1 KiB, more than 32
/// entries, an entry that is not two numbers around an `@`, or offsets that go down or walls that go back.
#[must_use]
pub fn parse_segment_map(text: &str) -> Option<Vec<(i64, i64)>> {
    if text.len() > MAX_MAP_BYTES {
        return None;
    }
    let mut out: Vec<(i64, i64)> = Vec::new();
    for entry in text.split(',') {
        let (offset, wall) = entry.split_once('@')?;
        let pair = (parse_ms(offset)?, parse_ms(wall)?);
        if let Some(&(last_offset, last_wall)) = out.last()
            && (pair.0 < last_offset || pair.1 < last_wall)
        {
            return None;
        }
        out.push(pair);
        if out.len() > MAX_MAP_ENTRIES {
            return None;
        }
    }
    Some(out)
}

impl ClipInfo {
    /// Reads the three headers. The start and end are required and must be in range and in order; a map that is absent
    /// or malformed is empty (the playhead then counts from the start, contiguously).
    #[must_use]
    pub fn parse(start: Option<&str>, end: Option<&str>, map: Option<&str>) -> Option<Self> {
        let start_ms = parse_ms(start?)?;
        let end_ms = parse_ms(end?)?;
        let inside = |t: i64| (MIN_WALL_MS..=MAX_WALL_MS).contains(&t);
        if !inside(start_ms) || !inside(end_ms) || end_ms < start_ms {
            return None;
        }
        Some(Self {
            start_ms,
            end_ms,
            map: map.and_then(parse_segment_map).unwrap_or_default(),
        })
    }

    /// The wall time of the playhead `media_ms` into the clip: the entry of the segment map at or before it, plus the
    /// time since; with no map, the clip start plus `media_ms`. The result is never before the clip start.
    #[must_use]
    pub fn wall_at(&self, media_ms: i64) -> i64 {
        let media_ms = media_ms.max(0);
        let wall = self
            .map
            .iter()
            .rev()
            .find(|&&(offset, _)| offset <= media_ms)
            .map_or_else(
                || self.start_ms.saturating_add(media_ms),
                |&(offset, wall)| wall.saturating_add(media_ms.saturating_sub(offset)),
            );
        wall.max(self.start_ms)
    }
}

/// Where in the clip's media, milliseconds, the wall time `from_ms` is: the inverse of [`ClipInfo::wall_at`]. The clip
/// starts at a fragment boundary at or before the time asked for (a GOP of 10 s or more starts that far early), so the
/// player seeks here after loading it to start where the click was. `None` when `from_ms` is not after the clip's start
/// or not before its end: no seek, the clip plays from its start.
#[must_use]
pub fn seek_offset_ms(info: &ClipInfo, from_ms: i64) -> Option<i64> {
    if from_ms <= info.start_ms || from_ms >= info.end_ms {
        return None;
    }
    let index = info.map.iter().rposition(|&(_, wall)| wall <= from_ms);
    let Some(i) = index else {
        return Some(from_ms.saturating_sub(info.start_ms));
    };
    let &(offset, wall) = info.map.get(i)?;
    let at = offset.saturating_add(from_ms.saturating_sub(wall));
    // Inside a gap between two segments the time is before the next one's media offset, not past it.
    let limit = info
        .map
        .get(i.saturating_add(1))
        .map_or(i64::MAX, |&(next, _)| next);
    Some(at.min(limit))
}

// ---- speeds -------------------------------------------------------------------------------------------------------

/// The playback speeds, in thousandths (1000 is real time), slowest first. A button steps through them.
pub const SPEEDS: [u32; 5] = [500, 1000, 1500, 2000, 4000];

/// The speed after `current` in [`SPEEDS`], wrapping to the first; an unknown value is real time.
#[must_use]
pub fn next_speed(current: u32) -> u32 {
    match SPEEDS.iter().position(|&s| s == current) {
        Some(i) => SPEEDS
            .get(i.saturating_add(1))
            .or_else(|| SPEEDS.first())
            .copied()
            .unwrap_or(1000),
        None => 1000,
    }
}

/// The text of a speed: `1x`, `0.5x`, `1.5x`.
#[must_use]
pub fn speed_text(permille: u32) -> String {
    let whole = permille.div_euclid(1000);
    let tenth = permille.rem_euclid(1000).div_euclid(100);
    if tenth == 0 {
        format!("{whole}x")
    } else {
        format!("{whole}.{tenth}x")
    }
}

// ---- what a clip request came to ---------------------------------------------------------------------------------

/// Where recorded playback is, for the page and the browser tests (`data-clip-state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    /// Nothing to say: live, or a clip is playing.
    None,
    /// The clip is being fetched.
    Loading,
    /// There is no recording at that time.
    NoRecording,
    /// The server is busy with other media; the request was repeated and gave up.
    Busy,
    /// The clip is over the size the page loads.
    TooLarge,
    /// The server has not indexed the recording of the event yet (`425 Too Early`, a recap of an event that has just closed,
    /// ADR 0008 section 10): asking again later can help.
    NotIndexed,
    /// The server refused the clip for good (`403`, `422`, another `4xx`) or the browser cannot play it.
    Unplayable,
    /// The request failed (network, server error).
    Failed,
    /// An export that reaches into the archive was answered `503` with no `Retry-After`: the archive volume is not there
    /// (ADR 0008 section 10; a busy server or an index that did not answer says when to ask again). Asking again at once
    /// cannot help, so it is not repeated (task #310).
    ArchiveUnavailable,
    /// The server refused the range as longer than its `clip.max_span_secs` (`400 span_too_long`; task #310).
    SpanTooLong,
}

impl Notice {
    /// The `data-clip-state` value.
    #[must_use]
    pub const fn attribute(self) -> &'static str {
        match self {
            Notice::None => "none",
            Notice::Loading => "loading",
            Notice::NoRecording => "no-recording",
            Notice::Busy => "busy",
            Notice::NotIndexed => "not-indexed",
            Notice::TooLarge => "too-large",
            Notice::Unplayable => "unplayable",
            Notice::Failed => "failed",
            Notice::ArchiveUnavailable => "archive-unavailable",
            Notice::SpanTooLong => "span-too-long",
        }
    }

    /// The text shown, `None` when nothing is.
    #[must_use]
    pub const fn text(self) -> Option<&'static str> {
        match self {
            Notice::None => None,
            Notice::Loading => Some("Loading the recording\u{2026}"),
            Notice::NoRecording => Some("No recording at that time."),
            Notice::Busy => Some("The server is busy. Try again in a moment."),
            Notice::NotIndexed => Some("That recording is not ready yet. Try again in a moment."),
            Notice::TooLarge => Some("That recording is too large to play here."),
            Notice::Unplayable => Some("That recording cannot be played."),
            Notice::Failed => Some("The recording could not be loaded."),
            Notice::ArchiveUnavailable => Some(
                "The archive is not available right now, so that range cannot be exported. Try again later.",
            ),
            Notice::SpanTooLong => {
                Some("The server does not export a range that long. Choose a shorter one.")
            }
        }
    }
}

/// What a final (not retried) non-200 answer to an **export** says: [`notice_for`], except that `400 span_too_long` is its own
/// notice (the page keeps a selection under the server's default cap, so it means a server set lower).
#[must_use]
pub fn export_notice(status: u16, code: Option<&str>, answer: Answer) -> Notice {
    match (status, code) {
        (400, Some("span_too_long")) => Notice::SpanTooLong,
        _ => notice_for(status, code, answer),
    }
}

/// Whether a `503` to an export that reaches into the archive is "the archive is unavailable": the status is `503` and the
/// answer carries no `Retry-After` (the server's busy and index-unavailable `503`s do, ADR 0008 section 10; the archive's
/// does not, and asking again at once cannot help).
#[must_use]
pub fn is_archive_unavailable(status: u16, retry_after_header: Option<&str>) -> bool {
    status == 503 && retry_after_header.is_none()
}

/// The final notice of an export answered `status` (with the raw `Retry-After` header) when it is the archive that is
/// unavailable: only for a range that reaches into an archive span (`touches_archive`; a `503` for a hot range is something
/// else) and only for [`is_archive_unavailable`]. `None` leaves the answer to the retry rules and [`export_notice`].
#[must_use]
pub fn archive_refusal(
    touches_archive: bool,
    status: u16,
    retry_after_header: Option<&str>,
) -> Option<Notice> {
    (touches_archive && is_archive_unavailable(status, retry_after_header))
        .then_some(Notice::ArchiveUnavailable)
}

/// How many seconds to wait before asking for a clip again after the answer `reply` to a request with status `status`,
/// when `retries` repeats have been made already; `None` is to give up (ADR 0008 section 4: a clip, recap or download is
/// repeated up to [`MAX_CLIP_RETRIES`] times, and only after a `429` or a `503`; any other answer is final).
#[must_use]
pub fn retry_after_secs(status: u16, reply: Answer, retries: u32) -> Option<u32> {
    match reply {
        Answer::Retry { after_secs }
            if matches!(status, 429 | 503) && retries < MAX_CLIP_RETRIES =>
        {
            Some(after_secs)
        }
        _ => None,
    }
}

/// [`retry_after_secs`] for a request whose answer carried the raw `Retry-After` `raw_secs`: a server that asks to wait
/// longer than [`MAX_RETRY_WAIT_SECS`] is given up on (the caller shows [`Notice::Busy`]) instead of waited for.
#[must_use]
pub fn retry_wait_secs(
    status: u16,
    reply: Answer,
    retries: u32,
    raw_secs: Option<u32>,
) -> Option<u32> {
    if raw_secs.is_some_and(|raw| raw > MAX_RETRY_WAIT_SECS) {
        return None;
    }
    retry_after_secs(status, reply, retries).map(|secs| secs.min(MAX_RETRY_WAIT_SECS))
}

/// What the raw `Retry-After` header of a clip answer comes to, in seconds: `None` when the header is absent (the default
/// wait applies), the delay when it is a plain decimal number of at most nine digits, and [`u32::MAX`] when it is present
/// but is anything else (an HTTP-date, a sign, a fraction, more digits, junk): a delay that cannot be honoured, which
/// [`retry_wait_secs`] gives up on (`Notice::Busy`) like one over [`MAX_RETRY_WAIT_SECS`].
#[must_use]
pub fn retry_header_secs(raw: Option<&str>) -> Option<u32> {
    raw.map(|value| parse_retry_after(value).unwrap_or(u32::MAX))
}

/// What a `200` clip answer's `Content-Encoding` says before the body is read: `None` for no encoding, an empty value or
/// `identity` (case-insensitive), `Some(Notice::Failed)` for any other (the bytes read would not be the `Content-Length` counted,
/// so the size bound would mean nothing).
#[must_use]
pub fn clip_encoding_refusal(content_encoding: Option<&str>) -> Option<Notice> {
    content_encoding
        .map(str::trim)
        .filter(|v| !v.is_empty() && !v.eq_ignore_ascii_case("identity"))
        .map(|_| Notice::Failed)
}

/// What a `200` clip answer's `Content-Length` says before the body is read: `Some(Notice::TooLarge)` for a length over
/// [`MAX_CLIP_BYTES`], `Some(Notice::Failed)` for no length or one that is not a plain decimal number (the body would
/// then be buffered without a bound), `None` for a length the page may read.
#[must_use]
pub fn clip_length_refusal(content_length: Option<&str>) -> Option<Notice> {
    let plain = content_length.filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()));
    match plain {
        None => Some(Notice::Failed),
        Some(_) if declared_too_large(plain) => Some(Notice::TooLarge),
        Some(_) => None,
    }
}

/// Whether the declared `Content-Length` of a clip is over [`MAX_CLIP_BYTES`], so that the body is not read at all. A
/// header that is absent or is not a plain decimal number is "not known to be too large" (the bytes read are checked
/// too); a number too long for a `u64` is over the cap.
#[must_use]
pub fn declared_too_large(content_length: Option<&str>) -> bool {
    content_length
        .filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
        .is_some_and(|v| v.parse::<u64>().map_or(true, |n| n > MAX_CLIP_BYTES))
}

/// What a final (not retried) non-200 answer to a clip request says to the user. `code` is the error body's `code`.
#[must_use]
pub fn notice_for(status: u16, code: Option<&str>, answer: Answer) -> Notice {
    match (status, code, answer) {
        (413, _, _) => Notice::TooLarge,
        (425, _, _) => Notice::NotIndexed,
        // The only `400` a well-formed request meets: `from` is not before `to` once `to` is clamped to the server's now.
        (400, Some("empty_range"), _) | (_, _, Answer::Refused(Why::NotFound)) => {
            Notice::NoRecording
        }
        (_, _, Answer::Retry { .. }) if matches!(status, 429 | 503) => Notice::Busy,
        // A `403`, a `422` (no sync sample, an unreadable segment) or another `4xx`: asking again cannot help.
        (_, _, Answer::Refused(_)) => Notice::Unplayable,
        _ => Notice::Failed,
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "timeline_tests.rs"]
mod tests;
