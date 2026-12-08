//! The range a user picks on the Archive timeline (task #310): a drag of the pointer or the arrow keys, kept inside the
//! day, never in the future and never longer than the server's clip cap.
//!
//! Pure: no browser type, no clock (the page passes "now" in the bounds). Every time is UTC Unix milliseconds. The page
//! only turns a pointer position into a time ([`crate::timeline::Axis::px_to_ms`]) and a key event into the strings
//! [`Selection::key`] reads, so the native tests run exactly the code the browser runs.

/// The longest range the page asks the clip route for, milliseconds: the server's default `clip.max_span_secs` (ADR 0008
/// section 10: 300, configurable from 10 to 900). The server does not tell the page its setting, so this is the default; a
/// server set lower answers `400 span_too_long`, which the page reports (`timeline::Notice::SpanTooLong`).
pub const MAX_RANGE_MS: i64 = 300_000;
/// The shortest range that counts as a selection: a click or a twitch of the pointer is not one.
pub const MIN_RANGE_MS: i64 = 1_000;
/// What an arrow key moves by.
pub const KEY_STEP_MS: i64 = 60_000;
/// What a page key moves by.
pub const PAGE_STEP_MS: i64 = 3_600_000;

/// Where a selection may be: `start_ms..end_ms`, the day cut at "now" (a range in the future holds nothing yet).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bounds {
    start_ms: i64,
    end_ms: i64,
}

impl Bounds {
    /// The bounds of the day `day_start_ms..day_end_ms` at `now_ms`: the day, cut at now. `None` when nothing of the day
    /// has happened yet (the day starts at or after now) or the day is empty.
    #[must_use]
    pub fn of_day(day_start_ms: i64, day_end_ms: i64, now_ms: i64) -> Option<Self> {
        let end_ms = day_end_ms.min(now_ms);
        (end_ms > day_start_ms).then_some(Self {
            start_ms: day_start_ms,
            end_ms,
        })
    }

    /// The first instant of the bounds.
    #[must_use]
    pub const fn start_ms(&self) -> i64 {
        self.start_ms
    }

    /// The end of the bounds.
    #[must_use]
    pub const fn end_ms(&self) -> i64 {
        self.end_ms
    }

    fn clamp(&self, ms: i64) -> i64 {
        ms.clamp(self.start_ms, self.end_ms)
    }
}

/// A chosen range, `from_ms..to_ms`, as the clip route takes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Picked {
    /// The start, a whole second unless it is the start of the bounds.
    pub from_ms: i64,
    /// The end, after the start, a whole second unless it is the end of the bounds.
    pub to_ms: i64,
    /// The moving end was held back at [`MAX_RANGE_MS`]: the user asked for more than the server gives.
    pub capped: bool,
}

/// What the user has done on the timeline: where they started and where they are. The anchor is absent when nothing is
/// being selected (the pointer is up, or an arrow key moved the cursor without Shift).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    anchor: Option<i64>,
    head: i64,
    capped: bool,
}

/// Rounds to the nearest whole second.
fn whole_second(ms: i64) -> i64 {
    ms.saturating_add(500).div_euclid(1000).saturating_mul(1000)
}

impl Selection {
    /// A cursor at `ms` (clamped into `bounds`) with nothing selected.
    #[must_use]
    pub fn at(bounds: &Bounds, ms: i64) -> Self {
        Self {
            anchor: None,
            head: bounds.clamp(ms),
            capped: false,
        }
    }

    /// The pointer went down at `ms`: the selection starts there.
    #[must_use]
    pub fn press(bounds: &Bounds, ms: i64) -> Self {
        let at = bounds.clamp(ms);
        Self {
            anchor: Some(at),
            head: at,
            capped: false,
        }
    }

    /// The pointer (or a key) moved to `ms` with a selection under way: the moving end follows it, clamped to the bounds
    /// and held at [`MAX_RANGE_MS`] from the anchor. Without an anchor the cursor moves and nothing is selected.
    #[must_use]
    pub fn drag(self, bounds: &Bounds, ms: i64) -> Self {
        let wanted = bounds.clamp(ms);
        let Some(anchor) = self.anchor.map(|a| bounds.clamp(a)) else {
            return Self {
                head: wanted,
                capped: false,
                ..self
            };
        };
        let reach = wanted.saturating_sub(anchor);
        let capped = reach.saturating_abs() > MAX_RANGE_MS;
        let head = if capped {
            anchor.saturating_add(MAX_RANGE_MS.saturating_mul(reach.signum()))
        } else {
            wanted
        };
        Self {
            anchor: Some(anchor),
            head,
            capped,
        }
    }

    /// The pointer went up: a range shorter than [`MIN_RANGE_MS`] is no selection and is forgotten (the cursor stays).
    #[must_use]
    pub fn release(self, bounds: &Bounds) -> Self {
        if self.picked(bounds).is_some() {
            self
        } else {
            Self {
                anchor: None,
                capped: false,
                ..self
            }
        }
    }

    /// The range chosen: from the earlier of anchor and cursor to the later, rounded to whole seconds, inside the bounds, at most
    /// [`MAX_RANGE_MS`] long; `None` when there is no anchor or the pointer moved less than [`MIN_RANGE_MS`] (a click).
    #[must_use]
    pub fn picked(&self, bounds: &Bounds) -> Option<Picked> {
        let anchor = bounds.clamp(self.anchor?);
        let head = bounds.clamp(self.head);
        let (low, high) = if anchor <= head {
            (anchor, head)
        } else {
            (head, anchor)
        };
        let from_ms = bounds.clamp(whole_second(low));
        let to_ms = bounds.clamp(whole_second(high));
        // Rounding is monotone, so two ends at least a second (at most the cap) apart are still that after it, and the clamp
        // only brings them closer to each other, never past the bounds.
        let long_enough = high.saturating_sub(low) >= MIN_RANGE_MS;
        long_enough.then_some(Picked {
            from_ms,
            to_ms,
            capped: self.capped,
        })
    }

    /// The cursor, where the next key press starts from.
    #[must_use]
    pub const fn head(&self) -> i64 {
        self.head
    }

    /// Whether a selection is under way (an anchor is set).
    #[must_use]
    pub const fn anchored(&self) -> bool {
        self.anchor.is_some()
    }

    /// What a key does: the arrows move the cursor by a minute, Page Up and Page Down by an hour, Home and End to the ends
    /// of the day (so far as it has gone); with Shift the selection grows from where the cursor was, without it any
    /// selection is dropped and the cursor moves; Escape drops the selection. `None` for any other key (the page leaves
    /// it to the browser).
    #[must_use]
    pub fn key(self, bounds: &Bounds, key: &str, shift: bool) -> Option<Self> {
        let target = match key {
            "ArrowLeft" => self.head.saturating_sub(KEY_STEP_MS),
            "ArrowRight" => self.head.saturating_add(KEY_STEP_MS),
            "PageUp" => self.head.saturating_sub(PAGE_STEP_MS),
            "PageDown" => self.head.saturating_add(PAGE_STEP_MS),
            "Home" => bounds.start_ms(),
            "End" => bounds.end_ms(),
            "Escape" => {
                return Some(Self {
                    anchor: None,
                    capped: false,
                    ..self
                });
            }
            _ => return None,
        };
        let from = if shift {
            Self {
                anchor: Some(self.anchor.unwrap_or(self.head)),
                ..self
            }
        } else {
            Self {
                anchor: None,
                ..self
            }
        };
        Some(from.drag(bounds, target))
    }
}

/// Whether `from_ms..to_ms` touches a recorded stretch of `spans` (`(start, end)` pairs): the range overlaps it by any time.
#[must_use]
pub fn overlaps(spans: &[(i64, i64)], from_ms: i64, to_ms: i64) -> bool {
    spans
        .iter()
        .any(|&(start, end)| start < to_ms && end > from_ms)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "selection_tests.rs"]
mod tests;
