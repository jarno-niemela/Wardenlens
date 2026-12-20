//! Opening a recording from the Archive page (task #761): which pointer gesture on the timeline is a click and which a drag,
//! the time a click plays from, the address of the full-screen recorded player and what the page remembers so that closing
//! the player returns to the same camera and day.
//!
//! Pure: no browser type, so the native tests run exactly the code the page runs (`archive_view.rs`). The player is the
//! full-screen view of the Live page (`/live/<camera>?t=<UTC ms>`, task #309), reached through [`crate::routes::playback_path`];
//! the Archive page builds no second player. Every time is UTC Unix milliseconds.

use crate::archive::TierSpan;
use crate::day::CivilDate;
use crate::routes::{playback_path, same_address};
use crate::selection::MIN_RANGE_MS;
use crate::timeline::{DRAW_WIDTH, Span, play_on};

/// How far a finger or a pen may move between press and release and still be a tap, CSS pixels. A touch is less steady than a
/// mouse, and a tap that drifts a few pixels is still a tap. (A mouse is judged by time, below.)
pub const TOUCH_SLOP_PX: f64 = 10.0;

/// A pointer press on the timeline: the farthest it has been from where it went down, in the page's `clientX` pixels and in
/// time under the pointer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Press {
    down_x: f64,
    down_ms: i64,
    widest_px: f64,
    widest_ms: i64,
}

impl Press {
    /// The pointer went down at `x`, over the time `ms`. A coordinate that is not a number is as good as a drag: such a press
    /// never opens anything.
    #[must_use]
    pub fn new(x: f64, ms: i64) -> Self {
        Self {
            down_x: x,
            down_ms: ms,
            widest_px: if x.is_nan() { f64::INFINITY } else { 0.0 },
            widest_ms: 0,
        }
    }

    /// The pointer is at `x`, over the time `ms` (`None` when the page cannot say: the timeline has no axis). Both distances
    /// only grow: moving away and back is still a drag.
    #[must_use]
    pub fn moved(self, x: f64, ms: Option<i64>) -> Self {
        let away = (x - self.down_x).abs();
        let away_ms = ms.map_or(i64::MAX, |m| {
            m.saturating_sub(self.down_ms).saturating_abs()
        });
        Self {
            widest_px: if away.is_nan() {
                f64::INFINITY
            } else {
                self.widest_px.max(away)
            },
            widest_ms: self.widest_ms.max(away_ms),
            ..self
        }
    }
}

/// What a finished pointer gesture on the timeline was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gesture {
    /// Pressed and released without leaving the threshold: it plays.
    Click,
    /// Moved past the threshold: it selects a range (the selection's own rules still decide whether that is one) and never
    /// plays.
    Drag,
    /// The browser took the pointer away (`pointercancel`: a touch that turned into a scroll): it neither plays nor selects.
    Cancelled,
}

/// What a gesture was.
///
/// A **mouse** uses the Archive timeline's own threshold, the one a selection has: a pointer that stays within
/// `selection::MIN_RANGE_MS` of the time it went down is a click (it would select nothing), anything further is a drag. A
/// pixel slop is no option for a mouse here: a day is about 900 px wide, so the longest range an export takes (300 s) is
/// three pixels, and a slop of a few pixels would make it impossible to pick. A **finger or pen** (`pointer_type` anything but
/// `mouse`) is a tap while it stays strictly inside [`TOUCH_SLOP_PX`]: it cannot be steady to the pixel, and it cannot pick a
/// range shorter than the slop either (a range longer than the cap is held at the cap). A cancelled gesture is never a click,
/// however still the pointer was.
#[must_use]
pub fn gesture(press: Press, pointer_type: &str, cancelled: bool) -> Gesture {
    let still = if pointer_type == "mouse" {
        press.widest_ms < MIN_RANGE_MS && press.widest_px.is_finite()
    } else {
        press.widest_px < TOUCH_SLOP_PX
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

/// The address of the player for `camera` from `ms`: `None` for a camera id that is not a path segment or a time the route
/// cannot read.
#[must_use]
pub fn player_path(camera: &str, ms: i64) -> Option<String> {
    playback_path(camera, ms)
}

/// The accessible name of a stretch's link: `Play <camera> from <local time>`.
#[must_use]
pub fn play_label(camera_name: &str, clock: &str) -> String {
    format!("Play {camera_name} from {clock}")
}

/// What the page remembers when it opens the player, so that closing the player puts the page back as it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Return {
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
