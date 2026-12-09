//! Local calendar days in a time zone (task #310): which UTC range a calendar day of the viewer's zone is, the month
//! grid of the calendar and the texts the Archive page shows for them.
//!
//! Pure, with no browser type and no clock. A time zone is an [`Zone`]: a function from a UTC instant to the zone's
//! offset from UTC at that instant. The page supplies the browser's (`Date.getTimezoneOffset`, the only place the
//! host's zone is read), the tests supply fixed tables, so the tests do not depend on the host's zone and need no
//! time-zone database. Every time is UTC Unix milliseconds (`i64`), the unit of the API; a "naive" time is a local
//! clock reading written as if it were UTC.
//!
//! A day is `[from, to)`: it starts at the first instant from which the local clock never again reads before local
//! midnight and ends where the next day starts. So the days partition the timeline whatever the zone does: a spring
//! change has a 23 hour day, an autumn change a 25 hour day, a change at midnight puts the repeated hour in the day
//! before and the skipped hour at the start of the day after, and a whole skipped calendar day (a zone that moved
//! across the date line) has no range at all.

use crate::timeline::{MAX_WALL_MS, MIN_WALL_MS};

/// A day, in milliseconds.
const DAY_MS: i64 = 86_400_000;
/// An hour, in milliseconds.
const HOUR_MS: i64 = 3_600_000;
/// How far either side of a local midnight the offsets are sampled: no zone's offset is more than 14 hours from UTC, so the
/// day's start lies within 14 hours of the naive midnight, and 30 hours leaves room for a change on either side.
const SCAN_MS: i64 = 30 * HOUR_MS;
/// The days of the range [`MIN_WALL_MS`]..[`MAX_WALL_MS`]: the years 2000 to 2099.
const RANGE_DAYS: i64 = 36_525;
/// The weekday of 2000-01-01 (a Saturday), counted from Monday as 0.
const FIRST_WEEKDAY: i64 = 5;
/// The first year of the range.
const FIRST_YEAR: i32 = 2000;
/// The last year of the range.
const LAST_YEAR: i32 = 2099;

/// A time zone: the offset from UTC at a UTC instant.
pub trait Zone {
    /// The offset of the local clock from UTC at `utc_ms`, milliseconds (east is positive).
    fn offset_ms(&self, utc_ms: i64) -> i64;
}

impl<F: Fn(i64) -> i64> Zone for F {
    fn offset_ms(&self, utc_ms: i64) -> i64 {
        self(utc_ms)
    }
}

/// A calendar date of the years 2000 to 2099.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct CivilDate {
    year: i32,
    month: u8,
    day: u8,
}

const fn is_leap(year: i32) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

/// The days in `month` (1 to 12) of `year`; `0` for any other month.
#[must_use]
pub const fn month_days(year: i32, month: u8) -> u8 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => 0,
    }
}

const fn year_days(year: i32) -> i64 {
    if is_leap(year) { 366 } else { 365 }
}

impl CivilDate {
    /// The date `year-month-day`, or `None` when it does not exist or is outside 2000 to 2099.
    #[must_use]
    pub fn new(year: i32, month: u8, day: u8) -> Option<Self> {
        let valid =
            (FIRST_YEAR..=LAST_YEAR).contains(&year) && day >= 1 && day <= month_days(year, month);
        valid.then_some(Self { year, month, day })
    }

    /// The year.
    #[must_use]
    pub const fn year(self) -> i32 {
        self.year
    }

    /// The month, 1 to 12.
    #[must_use]
    pub const fn month(self) -> u8 {
        self.month
    }

    /// The day of the month, 1 to 31.
    #[must_use]
    pub const fn day(self) -> u8 {
        self.day
    }

    /// The days from 2000-01-01 to this date.
    #[must_use]
    pub fn ordinal(self) -> i64 {
        let mut days = 0_i64;
        let mut year = FIRST_YEAR;
        while year < self.year {
            days = days.saturating_add(year_days(year));
            year = year.saturating_add(1);
        }
        let mut month = 1_u8;
        while month < self.month {
            days = days.saturating_add(i64::from(month_days(self.year, month)));
            month = month.saturating_add(1);
        }
        days.saturating_add(i64::from(self.day).saturating_sub(1))
    }

    /// The date `ordinal` days after 2000-01-01, or `None` outside 2000 to 2099.
    #[must_use]
    pub fn from_ordinal(ordinal: i64) -> Option<Self> {
        if !(0..RANGE_DAYS).contains(&ordinal) {
            return None;
        }
        let mut days = ordinal;
        let mut year = FIRST_YEAR;
        while days >= year_days(year) {
            days = days.saturating_sub(year_days(year));
            year = year.saturating_add(1);
        }
        let mut month = 1_u8;
        while days >= i64::from(month_days(year, month)) && month < 12 {
            days = days.saturating_sub(i64::from(month_days(year, month)));
            month = month.saturating_add(1);
        }
        let day = u8::try_from(days.saturating_add(1)).ok()?;
        Self::new(year, month, day)
    }

    /// The weekday, Monday 0 to Sunday 6.
    #[must_use]
    pub fn weekday(self) -> u8 {
        u8::try_from(self.ordinal().saturating_add(FIRST_WEEKDAY).rem_euclid(7)).unwrap_or(0)
    }

    /// Midnight of this date as a naive time: the local clock reading `00:00` written as UTC milliseconds.
    fn naive_midnight(self) -> i64 {
        MIN_WALL_MS.saturating_add(self.ordinal().saturating_mul(DAY_MS))
    }

    /// `YYYY-MM-DD`.
    #[must_use]
    pub fn iso(self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

/// The date of the local clock at the UTC instant `utc_ms` in `zone`, or `None` outside 2000 to 2099.
#[must_use]
pub fn local_date(zone: &impl Zone, utc_ms: i64) -> Option<CivilDate> {
    let local = utc_ms.saturating_add(zone.offset_ms(utc_ms));
    CivilDate::from_ordinal(local.saturating_sub(MIN_WALL_MS).div_euclid(DAY_MS))
}

/// A stretch of time over which the offset is constant.
struct Piece {
    /// The first instant of the piece, `i64::MIN` for the first one.
    start: i64,
    /// The first instant after the piece, `i64::MAX` for the last one.
    end: i64,
    offset: i64,
}

/// The instant at which the offset changes between `lo` (offset `before`) and `hi` (a different offset): the first
/// instant whose offset is not `before`. About 22 steps for a window of an hour.
fn change_between(zone: &impl Zone, lo: i64, hi: i64, before: i64) -> i64 {
    let (mut lo, mut hi) = (lo, hi);
    while hi.saturating_sub(lo) > 1 {
        let mid = lo.saturating_add(hi.saturating_sub(lo).div_euclid(2));
        if zone.offset_ms(mid) == before {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    hi
}

/// The pieces of constant offset between `from` and `to` (the zone is sampled every hour, so two changes less than an hour
/// apart are seen as one; no zone has them). The first piece starts at `i64::MIN` and the last ends at `i64::MAX`.
fn pieces(zone: &impl Zone, from: i64, to: i64) -> Vec<Piece> {
    let mut out: Vec<Piece> = Vec::new();
    let mut at = from;
    let mut offset = zone.offset_ms(at);
    let mut start = i64::MIN;
    while at < to {
        let next = at.saturating_add(HOUR_MS).min(to);
        let now = zone.offset_ms(next);
        if now != offset {
            let change = change_between(zone, at, next, offset);
            out.push(Piece {
                start,
                end: change,
                offset,
            });
            start = change;
            offset = now;
        }
        at = next;
    }
    out.push(Piece {
        start,
        end: i64::MAX,
        offset,
    });
    out
}

/// The start of the day whose naive midnight is `midnight`: the last instant at which the local clock turns from before
/// midnight to midnight or later (the end of the latest stretch that has any time reading before it).
fn day_start(zone: &impl Zone, midnight: i64) -> i64 {
    let list = pieces(
        zone,
        midnight.saturating_sub(SCAN_MS),
        midnight.saturating_add(SCAN_MS),
    );
    for piece in list.iter().rev() {
        // In this piece the clock reads before midnight until `midnight - offset`.
        let turns = midnight.saturating_sub(piece.offset);
        if piece.start < turns {
            return piece.end.min(turns);
        }
    }
    midnight
}

/// The UTC range `[from, to)` of the calendar day `date` in `zone`. `None` for a day the zone skipped (it has no time),
/// and for a day that is not wholly inside [`MIN_WALL_MS`]..[`MAX_WALL_MS`], the range the page can draw.
#[must_use]
pub fn day_bounds(zone: &impl Zone, date: CivilDate) -> Option<(i64, i64)> {
    // The midnight after the last day of the range is 2100-01-01, which is no `CivilDate`: the naive time is computed.
    let midnight = date.naive_midnight();
    let from = day_start(zone, midnight);
    let to = day_start(zone, midnight.saturating_add(DAY_MS));
    let inside = |t: i64| (MIN_WALL_MS..=MAX_WALL_MS).contains(&t);
    (from < to && inside(from) && inside(to)).then_some((from, to))
}

// ---- the month grid -----------------------------------------------------------------------------------------------

/// The month `delta` months from `year`-`month`, or `None` outside 2000 to 2099.
#[must_use]
pub fn shift_month(year: i32, month: u8, delta: i32) -> Option<(i32, u8)> {
    if !(1..=12).contains(&month) {
        return None;
    }
    let index = i64::from(year)
        .saturating_mul(12)
        .saturating_add(i64::from(month).saturating_sub(1))
        .saturating_add(i64::from(delta));
    let year = i32::try_from(index.div_euclid(12)).ok()?;
    let month = u8::try_from(index.rem_euclid(12).saturating_add(1)).ok()?;
    (FIRST_YEAR..=LAST_YEAR)
        .contains(&year)
        .then_some((year, month))
}

/// The cells of the month `year`-`month`, Monday first, in whole weeks of seven: a blank (`None`) before the first and
/// after the last day. `None` for a month that does not exist.
#[must_use]
pub fn month_cells(year: i32, month: u8) -> Option<Vec<Option<CivilDate>>> {
    let first = CivilDate::new(year, month, 1)?;
    let lead = usize::from(first.weekday());
    let days = usize::from(month_days(year, month));
    let mut cells: Vec<Option<CivilDate>> = vec![None; lead];
    for day in 1..=month_days(year, month) {
        cells.push(CivilDate::new(year, month, day));
    }
    let total = lead.saturating_add(days);
    let weeks = total.div_ceil(7);
    cells.resize(weeks.saturating_mul(7), None);
    Some(cells)
}

// ---- texts --------------------------------------------------------------------------------------------------------

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// The weekday names of the grid's header, Monday first.
pub const WEEKDAY_NAMES: [&str; 7] = WEEKDAYS;

/// `January 2026`.
#[must_use]
pub fn month_label(year: i32, month: u8) -> String {
    let name = usize::from(month)
        .checked_sub(1)
        .and_then(|i| MONTHS.get(i))
        .copied()
        .unwrap_or("");
    format!("{name} {year}")
}

/// `Thu 15 Jan 2026`.
#[must_use]
pub fn day_label(date: CivilDate) -> String {
    let weekday = WEEKDAYS
        .get(usize::from(date.weekday()))
        .copied()
        .unwrap_or("");
    let month = usize::from(date.month())
        .checked_sub(1)
        .and_then(|i| MONTHS.get(i))
        .and_then(|m| m.get(0..3))
        .unwrap_or("");
    format!("{weekday} {} {month} {}", date.day(), date.year())
}

/// The zone's offset as text: `UTC`, `UTC+02:00`, `UTC-03:30`. Seconds are dropped.
#[must_use]
pub fn offset_label(offset_ms: i64) -> String {
    let minutes = offset_ms.div_euclid(60_000);
    if minutes == 0 {
        return "UTC".to_owned();
    }
    let sign = if minutes < 0 { '-' } else { '+' };
    let abs = minutes.unsigned_abs();
    format!(
        "UTC{sign}{:02}:{:02}",
        abs.div_euclid(60),
        abs.rem_euclid(60)
    )
}

/// The offset text of the day `from..to` in `zone`: the offset at its start, and when the zone changes during the day the
/// offset after the change too (`UTC+03:00, then UTC+02:00`), so a label never says one offset for a day that has two.
#[must_use]
pub fn day_offset_label(zone: &impl Zone, from: i64, to: i64) -> String {
    let start = zone.offset_ms(from);
    let end = zone.offset_ms(to.saturating_sub(1));
    if start == end {
        offset_label(start)
    } else {
        format!("{}, then {}", offset_label(start), offset_label(end))
    }
}

/// The local clock at `utc_ms` in `zone`, `HH:MM:SS`; `None` outside the accepted range.
#[must_use]
pub fn local_clock(zone: &impl Zone, utc_ms: i64) -> Option<String> {
    if !(MIN_WALL_MS..MAX_WALL_MS).contains(&utc_ms) {
        return None;
    }
    let local = utc_ms.saturating_add(zone.offset_ms(utc_ms));
    let secs = local.div_euclid(1000).rem_euclid(86_400);
    Some(format!(
        "{:02}:{:02}:{:02}",
        secs.div_euclid(3600),
        secs.rem_euclid(3600).div_euclid(60),
        secs.rem_euclid(60)
    ))
}

/// The local whole hours in `from..to` whose hour of the day is a multiple of `every`, as `(utc ms, hour of the day)`, in
/// time order: where the timeline draws its ticks. A zone whose offset is not a whole number of hours has them at its own
/// whole hours; an hour that happens twice (the end of summer time) is ticked twice; a tick is at the instant whose offset is
/// the offset it was read with (so each tick reads its own whole hour). At most 26 ticks.
///
/// `from` must be the start of a local day (from [`day_bounds`]) or at least a local whole hour, and the window one day: the
/// probes are one hour apart from `from`, so a window that starts inside a local hour, or holds two offset changes less than
/// an hour apart, can lose a real whole hour before a mid-hour change or the last part-hour. The page passes only day
/// bounds; the two generated-window tests of that case are `#[ignore]`d for this reason (#597).
#[must_use]
pub fn hour_ticks(zone: &impl Zone, from: i64, to: i64, every: u32) -> Vec<(i64, u32)> {
    let every = i64::from(every.max(1));
    let mut out: Vec<(i64, u32)> = Vec::new();
    let mut probe = from;
    // One probe per hour, plus the one that lands on `to`; an hour is `HOUR_MS` of UTC whatever the zone does.
    for _ in 0..27 {
        if probe >= to {
            break;
        }
        let offset = zone.offset_ms(probe);
        let local = probe.saturating_add(offset);
        // The start of the local hour `probe` is in: never after `probe`, so before `to`; it is before `from` only when
        // the day does not start on a whole local hour.
        let tick = probe.saturating_sub(local.rem_euclid(HOUR_MS));
        let hour = local.rem_euclid(DAY_MS).div_euclid(HOUR_MS);
        // A tick is drawn only where the zone has the offset of the probe: on a half-hour change the start of the local hour
        // can lie before the change, where the clock read another time (Lord Howe: 01:30 became 01:00 would label it so).
        if tick >= from && hour.rem_euclid(every) == 0 && zone.offset_ms(tick) == offset {
            out.push((tick, u32::try_from(hour).unwrap_or(0)));
        }
        probe = probe.saturating_add(HOUR_MS);
    }
    out
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "day_tests.rs"]
mod tests;
