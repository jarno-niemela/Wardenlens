//! The pure half of the Archive page (task #310): the recorded spans by storage tier, the page's readiness, the texts and
//! the file name of an export, and the element hooks the browser tests drive.
//!
//! No browser type, so the native tests run exactly the code the page runs (`archive_view.rs`). Every time is UTC Unix
//! milliseconds.

use crate::api::types::StorageTier;
use crate::day::{Zone, local_clock};
use crate::selection::Picked;
use crate::tiles::Load;
use crate::timeline::{Notice, Recorded, Span, merge_spans, rfc3339};

/// Element ids and `data-` hooks of the Archive page that browser tests drive. A rename is a breaking change for those tests.
pub mod hooks {
    /// The page `<section>`. Carries `data-camera-id`, `data-day` (`YYYY-MM-DD`, the viewer's local day), `data-zone` (the
    /// zone's offset text), `data-day-start` and `data-day-end` (UTC Unix ms, absent for a day the zone skipped).
    pub const PAGE: &str = "archive-page";
    /// The camera `<select>`.
    pub const CAMERA: &str = "archive-camera";
    /// The notice that the address names no camera of the list: always present, `hidden` while there is nothing to say.
    pub const CAMERA_NOTICE: &str = "archive-camera-notice";
    /// The calendar, a group of day buttons. Carries `data-month` (`YYYY-MM`).
    pub const CALENDAR: &str = "archive-calendar";
    /// The previous-month button.
    pub const PREVIOUS_MONTH: &str = "archive-prev-month";
    /// The next-month button.
    pub const NEXT_MONTH: &str = "archive-next-month";
    /// The class of every day button of the calendar. Carries `data-date` (`YYYY-MM-DD`); `aria-pressed` is true on the
    /// day shown and `aria-current="date"` is on today.
    pub const DAY_CLASS: &str = "archive-day";
    /// The notice above the timeline: always present, `hidden` while there is nothing to say. Carries `data-notice`
    /// (`none`, `loading`, `empty`, `failed`, `partial` or `no-camera`).
    pub const NOTICE: &str = "archive-notice";
    /// The day's timeline, a slider over the local day. Carries `data-recordings` (`loading`, `ready` or `failed`),
    /// `data-spans` (the recorded stretches drawn), `data-window-start` and `data-window-end` (Unix ms), `data-selection-from`
    /// and `data-selection-to` (Unix ms, absent when nothing is selected) and `data-selection-capped` (`true` or `false`).
    /// Its `.timeline-span` children are the recorded stretches, with `data-tier` (`hot`, `archive` or `other`);
    /// `.timeline-selection` is the picked range.
    pub const TIMELINE: &str = "archive-timeline";
    /// The list of the recorded stretches; each `li` carries `data-tier`, and an archive one holds a `.tier-badge`.
    pub const SPANS: &str = "archive-spans";
    /// The class of the badge of an archive-tier stretch. Carries `data-tier="archive"`.
    pub const BADGE_CLASS: &str = "tier-badge";
    /// The class of the link of a stretch in the list: it opens the full-screen recorded player at the stretch's start (task
    /// #761). Its `href` is the player's address and its `aria-label` is `Play <camera> from <local time>`.
    pub const PLAY_CLASS: &str = "archive-play";
    /// The text that says what is selected.
    pub const SELECTION: &str = "archive-selection";
    /// The export button.
    pub const EXPORT: &str = "archive-export";
    /// The clear-selection button.
    pub const CLEAR: &str = "archive-clear";
    /// The export's notice: always present, `hidden` while the export state is `none`. Carries `data-export-state` (the
    /// `Notice` attribute: `none`, `loading`, `no-recording`, `busy`, `too-large`, `unplayable`, `failed`,
    /// `archive-unavailable` or `span-too-long`) and `data-saved` (downloads handed to the browser so far).
    pub const EXPORT_NOTICE: &str = "archive-export-notice";
}

/// The most recorded stretches listed under the timeline; the rest are counted.
pub const MAX_LISTED_SPANS: usize = 24;

/// The distance between the hour ticks of the timeline, hours of the local clock.
pub const TICK_EVERY_HOURS: u32 = 3;

/// A recorded segment of the listing with the tier its file was on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Listed {
    /// Its start and end.
    pub recorded: Recorded,
    /// The tier that held it when listed.
    pub tier: StorageTier,
}

/// A stretch of recording with no gap on one tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TierSpan {
    /// The stretch.
    pub span: Span,
    /// The tier of its segments.
    pub tier: StorageTier,
}

/// Merges the `segments` into spans: in start order, a run of segments of one tier is merged (`timeline::merge_spans`), and
/// a segment of the other tier ends the run. So one tier's segments are never merged across the other tier's, however
/// close they are, and the timeline shows where the archive begins and ends. In time order.
#[must_use]
pub fn tier_spans(segments: &[Listed]) -> Vec<TierSpan> {
    let mut sorted: Vec<Listed> = segments.to_vec();
    sorted.sort_by_key(|s| (s.recorded.start_ms, s.recorded.end_ms));
    let mut out: Vec<TierSpan> = Vec::new();
    let mut run: Vec<Recorded> = Vec::new();
    let mut run_tier: Option<StorageTier> = None;
    for s in sorted {
        if run_tier != Some(s.tier) {
            flush_run(&mut out, &mut run, run_tier);
            run_tier = Some(s.tier);
        }
        run.push(s.recorded);
    }
    flush_run(&mut out, &mut run, run_tier);
    out.sort_by_key(|t| (t.span.start_ms, t.span.end_ms));
    out
}

/// Merges the run of one tier into `out` and empties it.
fn flush_run(out: &mut Vec<TierSpan>, run: &mut Vec<Recorded>, tier: Option<StorageTier>) {
    if let Some(tier) = tier {
        out.extend(
            merge_spans(run)
                .into_iter()
                .map(|span| TierSpan { span, tier }),
        );
    }
    run.clear();
}

/// The `data-tier` text of a tier.
#[must_use]
pub const fn tier_attribute(tier: StorageTier) -> &'static str {
    match tier {
        StorageTier::Hot => "hot",
        StorageTier::Archive => "archive",
        StorageTier::Other => "other",
    }
}

/// The badge text of a tier: only the archive has one (the hot tier is the default and needs no mark).
#[must_use]
pub const fn tier_badge(tier: StorageTier) -> Option<&'static str> {
    match tier {
        StorageTier::Archive => Some("Archive"),
        StorageTier::Hot | StorageTier::Other => None,
    }
}

/// Whether the range `from_ms..to_ms` reaches into an archive-tier span.
#[must_use]
pub fn touches_archive(spans: &[TierSpan], from_ms: i64, to_ms: i64) -> bool {
    let archive: Vec<(i64, i64)> = spans
        .iter()
        .filter(|t| t.tier == StorageTier::Archive)
        .map(|t| (t.span.start_ms, t.span.end_ms))
        .collect();
    crate::selection::overlaps(&archive, from_ms, to_ms)
}

/// Whether the range `from_ms..to_ms` may reach into the archive: it touches an archive-tier span, or the listing was cut
/// short and an unread segment may overlap it.
///
/// `cut` is `None` for a complete listing. For a cut one it is `Some(start of the last segment read)`: the server pages by
/// `started_at`, then id (the start-order contract of the recordings listing), so every unread segment starts at or after
/// it, and the range may reach one only when it ends after that start (segments may overlap by up to
/// `MAX_SEGMENT_OVERLAP_MS`, so the end of what was read is no bound). A cut listing with nothing read passes `i64::MIN`:
/// every range may be in the unread part.
#[must_use]
pub fn may_touch_archive_in(
    spans: &[TierSpan],
    cut: Option<i64>,
    from_ms: i64,
    to_ms: i64,
) -> bool {
    touches_archive(spans, from_ms, to_ms)
        || cut.is_some_and(|last_read_start| to_ms > last_read_start)
}

/// [`may_touch_archive_in`] for a caller that has only the merged `spans` of what was read: the start of the last span stands
/// for the start of the last segment read (never later than it, so the answer is never less cautious). With `partial` false
/// the listing is complete.
#[must_use]
pub fn may_touch_archive(spans: &[TierSpan], partial: bool, from_ms: i64, to_ms: i64) -> bool {
    let last_start = spans
        .iter()
        .map(|t| t.span.start_ms)
        .max()
        .unwrap_or(i64::MIN);
    may_touch_archive_in(spans, partial.then_some(last_start), from_ms, to_ms)
}

/// The `cut` of [`may_touch_archive_in`] for a listing: `None` when complete, else the latest start among the segments read
/// (`i64::MIN` when none).
#[must_use]
pub fn cut_after(segments: &[Listed], partial: bool) -> Option<i64> {
    partial.then(|| {
        segments
            .iter()
            .map(|s| s.recorded.start_ms)
            .max()
            .unwrap_or(i64::MIN)
    })
}

/// The export notice after a new selection starts: cleared, unless an export is in flight (its notice is the live one).
#[must_use]
pub fn notice_on_new_selection(current: Notice, export_busy: bool) -> Notice {
    if export_busy { current } else { Notice::None }
}

/// Whether the page has rendered its first data load (the readiness rule of `crate::ready`): the camera list answered (well
/// or not: the notice is what the page then shows) and, when there is a camera, the day it shows has been read (a failed
/// read is an answer, too).
#[must_use]
pub fn archive_data_ready(cameras: Load, has_camera: bool, listing: Load) -> bool {
    cameras != Load::Loading && (!has_camera || listing != Load::Loading)
}

/// What the page says above the timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageNotice {
    /// Nothing: the day is listed and has recordings.
    None,
    /// The camera list or the day's recordings are being read.
    Loading,
    /// The installation has no camera.
    NoCamera,
    /// The camera list could not be read.
    CamerasFailed,
    /// The day's recordings could not be read.
    Failed,
    /// The day has no recording.
    Empty,
    /// The listing was cut short by the page's bounds: what is shown is part of the day.
    Partial,
    /// The day has no time in the viewer's zone (it was skipped) or is outside the years the page shows.
    NoDay,
}

impl PageNotice {
    /// The `data-notice` value.
    #[must_use]
    pub const fn attribute(self) -> &'static str {
        match self {
            PageNotice::None => "none",
            PageNotice::Loading => "loading",
            PageNotice::NoCamera => "no-camera",
            PageNotice::CamerasFailed => "cameras-failed",
            PageNotice::Failed => "failed",
            PageNotice::Empty => "empty",
            PageNotice::Partial => "partial",
            PageNotice::NoDay => "no-day",
        }
    }

    /// The text shown, `None` when nothing is.
    #[must_use]
    pub const fn text(self) -> Option<&'static str> {
        match self {
            PageNotice::None => None,
            PageNotice::Loading => Some("Loading\u{2026}"),
            PageNotice::NoCamera => Some("There are no cameras to show."),
            PageNotice::CamerasFailed => Some("The cameras could not be loaded."),
            PageNotice::Failed => Some("The recordings of that day could not be loaded."),
            PageNotice::Empty => Some("No recordings on that day."),
            PageNotice::Partial => {
                Some("That day has more recordings than this page reads: only part of it is shown.")
            }
            PageNotice::NoDay => Some("That day cannot be shown in this time zone."),
        }
    }
}

/// What to say for the state of the page: the camera list (`cameras`, and whether it holds a camera), the day (`has_day`:
/// the zone gives it a range), the day's listing, how many spans it has and whether it was cut short. The first thing that
/// is wrong or not yet known wins.
#[must_use]
pub fn page_notice(
    cameras: Load,
    has_camera: bool,
    has_day: bool,
    listing: Load,
    spans: usize,
    partial: bool,
) -> PageNotice {
    match (cameras, has_camera, has_day, listing) {
        // The camera list, or the day's listing, is not here yet.
        (Load::Loading, _, _, _) | (Load::Ready, true, true, Load::Loading) => PageNotice::Loading,
        (Load::Failed, _, _, _) => PageNotice::CamerasFailed,
        (Load::Ready, false, _, _) => PageNotice::NoCamera,
        (Load::Ready, true, false, _) => PageNotice::NoDay,
        (Load::Ready, true, true, Load::Failed) => PageNotice::Failed,
        (Load::Ready, true, true, Load::Ready) if partial => PageNotice::Partial,
        (Load::Ready, true, true, Load::Ready) if spans == 0 => PageNotice::Empty,
        (Load::Ready, true, true, Load::Ready) => PageNotice::None,
    }
}

/// `5 min`, `1 min 30 s`, `45 s`: the largest whole units, seconds rounded to the nearest. A negative length is `0 s`.
#[must_use]
pub fn duration_text(ms: i64) -> String {
    let secs = ms.max(0).saturating_add(500).div_euclid(1000);
    let (minutes, rest) = (secs.div_euclid(60), secs.rem_euclid(60));
    match (minutes, rest) {
        (0, s) => format!("{s} s"),
        (m, 0) => format!("{m} min"),
        (m, s) => format!("{m} min {s} s"),
    }
}

/// What is selected, in the zone's clock: `11:45:00 to 11:50:00 (5 min)`. `None` for a time outside the accepted range.
#[must_use]
pub fn selection_text(zone: &impl Zone, picked: &Picked) -> Option<String> {
    Some(format!(
        "{} to {} ({})",
        local_clock(zone, picked.from_ms)?,
        local_clock(zone, picked.to_ms)?,
        duration_text(picked.to_ms.saturating_sub(picked.from_ms))
    ))
}

/// `YYYYMMDDTHHMMSSZ` of `ms`, UTC; `None` outside the accepted range.
fn compact_utc(ms: i64) -> Option<String> {
    let text = rfc3339(ms)?;
    let head = text.get(..19)?;
    let digits: String = head.chars().filter(|c| *c != '-' && *c != ':').collect();
    Some(format!("{digits}Z"))
}

/// The name the browser saves an export under: `<camera>-<from>-<to>.mp4` with the times in UTC (`20260115T114500Z`). A
/// camera id is reduced to letters, digits, `.`, `_` and `-` (anything else is `_`, a leading `.` too), so the name is
/// never a path. `None` for a time outside the accepted range.
#[must_use]
pub fn export_file_name(camera: &str, from_ms: i64, to_ms: i64) -> Option<String> {
    let mut stem: String = camera
        .chars()
        .take(64)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if stem.is_empty() {
        stem.push_str("clip");
    }
    if stem.starts_with('.') {
        stem.replace_range(0..1, "_");
    }
    Some(format!(
        "{stem}-{}-{}.mp4",
        compact_utc(from_ms)?,
        compact_utc(to_ms)?
    ))
}

/// How many of `total` stretches are listed and how many are left out.
#[must_use]
pub fn listed_spans(total: usize) -> (usize, usize) {
    let shown = total.min(MAX_LISTED_SPANS);
    (shown, total.saturating_sub(shown))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "archive_tests.rs"]
mod tests;
