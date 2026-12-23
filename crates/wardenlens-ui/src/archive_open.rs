//! Opening a recording from the Archive page (task #761): which pointer gesture on the timeline is a click and which a drag,
//! the time a click plays from, the address of the full-screen recorded player and what the page remembers so that closing
//! the player returns to the same camera and day.
//!
//! Pure: no browser type, so the native tests run exactly the code the page runs (`archive_view.rs`). The player is the
//! full-screen view of the Live page (`/live/<camera>?t=<UTC ms>`, task #309), reached through [`crate::routes::playback_path`];
//! the Archive page builds no second player. Every time is UTC Unix milliseconds.

use crate::archive::TierSpan;
use crate::day::CivilDate;
use crate::routes::{Section, archive_camera, same_address};
use crate::timeline::{DRAW_WIDTH, Span, play_on};

/// How far a finger or a pen may move between press and release and still be a tap, CSS pixels, measured along the timeline.
/// A touch is less steady than a mouse, and a tap that drifts a few pixels is still a tap.
pub const TOUCH_SLOP_PX: f64 = 10.0;

/// How far a mouse may move between press and release and still be a click, CSS pixels, in either direction (the widest of the
/// two). A day is 700 to 2000 px wide, so 1 px is 40 to 125 s: a click that jitters by a pixel or two (a trackpad does) is still
/// a click, and a drag of more than [`MOUSE_SLOP_PX`] is a drag, which selects (a range over the export's 300 s cap is held at it;
/// a shorter one is picked with the keyboard).
pub const MOUSE_SLOP_PX: f64 = 2.0;

/// A pointer press on the timeline: the farthest it has been from where it went down, along the timeline and across it, in the
/// page's `clientX` and `clientY` pixels (whole pixels: the browser binding gives no fraction), and whether the time under
/// the pointer could be read at every move.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Press {
    down_x: f64,
    down_y: f64,
    widest_x: f64,
    widest_y: f64,
    blind: bool,
}

/// `d` as a distance that only a number can be: a NaN is as far as it gets.
fn far(d: f64) -> f64 {
    if d.is_nan() { f64::INFINITY } else { d }
}

impl Press {
    /// The pointer went down at `x`, `y`. A coordinate that is not a number is as good as a drag: such a press never opens
    /// anything.
    #[must_use]
    pub fn new(x: f64, y: f64) -> Self {
        Self {
            down_x: x,
            down_y: y,
            widest_x: if x.is_nan() { f64::INFINITY } else { 0.0 },
            widest_y: if y.is_nan() { f64::INFINITY } else { 0.0 },
            blind: false,
        }
    }

    /// The pointer is at `x`, `y`; `time_readable` is whether the page can say what time is under it (`false`: the timeline has
    /// no axis). Everything only grows: moving away and back is still a drag.
    #[must_use]
    pub fn moved(self, x: f64, y: f64, time_readable: bool) -> Self {
        Self {
            widest_x: self.widest_x.max(far((x - self.down_x).abs())),
            widest_y: self.widest_y.max(far((y - self.down_y).abs())),
            blind: self.blind || !time_readable,
            ..self
        }
    }
}

/// What a finished pointer gesture on the timeline was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gesture {
    /// Pressed and released without leaving the slop: it plays.
    Click,
    /// Moved past the slop: it selects a range (the selection's own rules still decide whether that is one) and never plays.
    Drag,
    /// The browser took the pointer away (`pointercancel`: a touch that turned into a scroll): it neither plays nor selects.
    Cancelled,
}

/// What a gesture was.
///
/// A **mouse** is a click while its widest movement, along the timeline or across it, is at most [`MOUSE_SLOP_PX`] (2 px): a
/// pointer further away, however far, is a drag, including one that went off the day (the time under it is clamped to the day,
/// the pixels are not). A press that never had a readable time under the pointer on a move is a drag. A **finger or pen**
/// (`pointer_type` anything but `mouse`) is a tap while it stays strictly inside [`TOUCH_SLOP_PX`] along the timeline: it
/// cannot be steady to the pixel, and it cannot pick a range shorter than the slop either (a range longer than the cap is held
/// at the cap). A cancelled gesture is never a click, however still the pointer was.
#[must_use]
pub fn gesture(press: Press, pointer_type: &str, cancelled: bool) -> Gesture {
    let still = if pointer_type == "mouse" {
        press.widest_x.max(press.widest_y) <= MOUSE_SLOP_PX && !press.blind
    } else {
        press.widest_x < TOUCH_SLOP_PX
    };
    if cancelled {
        Gesture::Cancelled
    } else if still {
        Gesture::Click
    } else {
        Gesture::Drag
    }
}

/// Where a click at `ms` on the timeline of the day `day_from..day_to` plays from: the time under the pointer when it is on a
/// recorded stretch (of either tier), and a time a little before a stretch's end when it is at or past it, so that the clip
/// route has something to play. `None` when the click is not on a stretch: the day's drawing is `DRAW_WIDTH` units wide, a
/// stretch is drawn at least two units wide and a click lands within three units of one, so the slack is three units of the
/// day (`timeline::play_on`). Never plays from a gap.
#[must_use]
pub fn play_time(spans: &[TierSpan], day_from: i64, day_to: i64, ms: i64) -> Option<i64> {
    let unit = day_to
        .saturating_sub(day_from)
        .div_euclid(i64::from(DRAW_WIDTH));
    let slack = unit.saturating_mul(3);
    let plain: Vec<Span> = spans.iter().map(|t| t.span).collect();
    play_on(&plain, ms, slack)
}

/// The accessible name of a stretch's link: `Play <camera> from <local time>`.
#[must_use]
pub fn play_label(camera_name: &str, clock: &str) -> String {
    format!("Play {camera_name} from {clock}")
}

/// What the page remembers when it opens the player, so that closing the player puts the page back as it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Return {
    /// The path of the Archive page it was left from. All of this applies only when the page is back at it (task #789).
    pub address: String,
    /// The camera id shown.
    pub camera: String,
    /// The local day shown.
    pub day: CivilDate,
    /// How far the page was scrolled, CSS pixels.
    pub scroll_y: i32,
    /// The address the player was opened at (path and query): the player closes with a step back only when it is at this
    /// address, so a stale memory never turns the close of another opening into a step back.
    pub opened: String,
}

/// Whether the player now at `here` (path and query) was opened from the Archive page that left `memory`.
#[must_use]
pub fn opened_from_archive(memory: Option<&Return>, here: &str) -> bool {
    memory.is_some_and(|r| same_address(&r.opened, here))
}

/// The camera to show: `chosen` while it is still in `ids`, else `remembered` (the camera the player was opened for) while it
/// is, else the first of `ids`; `None` for no camera.
#[must_use]
pub fn choose_camera(
    chosen: Option<&str>,
    remembered: Option<&str>,
    ids: &[&str],
) -> Option<String> {
    [chosen, remembered]
        .into_iter()
        .flatten()
        .find(|c| ids.contains(c))
        .or_else(|| ids.first().copied())
        .map(str::to_owned)
}

/// The camera to show at the Archive page's `address` (its path), first match in `ids` wins (task #789, ADR 0010 section 5): the
/// camera `left` at this very address, else the one the address names, else the first of `ids`; `None` for no camera. Only a
/// camera of `ids` is ever returned, so an unknown id of the address goes no further.
#[must_use]
pub fn camera_at(address: &str, left: Option<&Return>, ids: &[&str]) -> Option<String> {
    let left = left
        .filter(|r| r.address == address)
        .map(|r| r.camera.as_str());
    choose_camera(left, archive_camera(address), ids)
}

/// What to say when the Archive page's `address` has more than the section's own path and names no camera of `ids`; `shown_name`
/// is the camera shown instead. `None` when the address names a camera or none at all, and when there is no camera to show. Of
/// the address only a well-formed id is repeated (at most 64 characters of the path-segment pattern).
#[must_use]
pub fn camera_not_found(address: &str, ids: &[&str], shown_name: &str) -> Option<String> {
    let named = archive_camera(address);
    if ids.is_empty()
        || address == Section::Archive.path()
        || named.is_some_and(|id| ids.contains(&id))
    {
        return None;
    }
    let what = named.unwrap_or("the address does not name one");
    Some(format!(
        "Camera not found: {what}. Showing {shown_name} instead."
    ))
}

/// The day to show on arrival: the remembered one unless it is after `today` (the clock moved back, or the zone changed),
/// else `today`.
#[must_use]
pub fn arrival_day(remembered: Option<CivilDate>, today: Option<CivilDate>) -> Option<CivilDate> {
    match (remembered, today) {
        (Some(r), Some(t)) if r <= t => Some(r),
        (Some(r), None) => Some(r),
        (_, today) => today,
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "archive_open_tests.rs"]
mod tests;
