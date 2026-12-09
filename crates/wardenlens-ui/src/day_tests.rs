//! Tests of the pure local-day module (task #310). Host only. The zones are fixed tables of the offsets the real zones
//! had; the instants are literal Unix milliseconds computed outside this code (Python's `datetime`, UTC), so a mistake in
//! the module's own calendar cannot hide in the oracle. Nothing reads the host's zone.

#![expect(
    clippy::expect_used,
    reason = "a helper outside the #[test] fns, which clippy.toml's in-test allowances do not reach"
)]

use super::*;

const H: i64 = 3_600_000;
const MIN: i64 = 60_000;

/// A zone as a table: the offset applies from each instant on, the first row from the beginning of time.
struct Table(&'static [(i64, i64)]);

impl Zone for Table {
    fn offset_ms(&self, utc_ms: i64) -> i64 {
        self.0
            .iter()
            .rev()
            .find(|(from, _)| utc_ms >= *from)
            .map_or(0, |&(_, offset)| offset)
    }
}

// Instants (UTC ms).
const D2000: i64 = 946_684_800_000;
const D2100: i64 = 4_102_444_800_000;
const D2099_12_31: i64 = 4_102_358_400_000;
const D2026_03_28: i64 = 1_774_656_000_000;
const D2026_10_24: i64 = 1_792_800_000_000;
const JAN15: i64 = 1_768_435_200_000;

/// Helsinki 2026: +2 h, +3 h from 2026-03-29T01:00Z, +2 h from 2026-10-25T01:00Z.
const HELSINKI: Table = Table(&[
    (i64::MIN, 2 * H),
    (1_774_746_000_000, 3 * H),
    (1_792_890_000_000, 2 * H),
]);
/// New York 2026: -5 h, -4 h from 2026-03-08T07:00Z, -5 h from 2026-11-01T06:00Z.
const NEW_YORK: Table = Table(&[
    (i64::MIN, -5 * H),
    (1_772_953_200_000, -4 * H),
    (1_793_512_800_000, -5 * H),
]);
/// Lord Howe 2026: a half-hour change. +11 h, +10:30 from 2026-04-04T15:00Z, +11 h from 2026-10-03T15:30Z.
const LORD_HOWE: Table = Table(&[
    (i64::MIN, 11 * H),
    (1_775_314_800_000, 10 * H + 30 * MIN),
    (1_791_041_400_000, 11 * H),
]);
/// Sao Paulo 2018 to 2019: -3 h, -2 h from 2018-11-04T03:00Z (local 00:00 became 01:00: no midnight that day), -3 h from
/// 2019-02-17T02:00Z (local 00:00 became 23:00 of the day before: that hour happens twice).
const SAO_PAULO: Table = Table(&[
    (i64::MIN, -3 * H),
    (1_541_300_400_000, -2 * H),
    (1_550_368_800_000, -3 * H),
]);
/// Apia: -10 h until 2011-12-30T10:00Z, then +14 h: the zone skipped the whole of 2011-12-30.
const APIA: Table = Table(&[(i64::MIN, -10 * H), (1_325_239_200_000, 14 * H)]);
/// A zone that fell back to midnight: +1 h until 2026-03-01T00:00Z, when 01:00 became 00:00 (UTC afterwards).
const FELL_TO_MIDNIGHT: Table = Table(&[(i64::MIN, H), (1_772_323_200_000, 0)]);
/// A zone that moved 12 hours at once: -12 h until 2026-03-01T11:00Z, UTC afterwards (the clock jumped from 23:00 on
/// 2026-02-28 to 11:00 on 2026-03-01).
const JUMPED_12H: Table = Table(&[(i64::MIN, -12 * H), (1_772_362_800_000, 0)]);
/// Kathmandu: +5:45, no change.
const KATHMANDU: Table = Table(&[(i64::MIN, 5 * H + 45 * MIN)]);
/// UTC.
const UTC: Table = Table(&[(i64::MIN, 0)]);

fn date(y: i32, m: u8, d: u8) -> CivilDate {
    CivilDate::new(y, m, d).expect("a valid date")
}

fn bounds(zone: &Table, y: i32, m: u8, d: u8) -> Option<(i64, i64)> {
    day_bounds(zone, date(y, m, d))
}

// ---- the day across a change --------------------------------------------------------------------------------------

#[test]
fn a_helsinki_day_is_23_hours_at_the_spring_change_and_25_at_the_autumn_one() {
    // Midnight of 2026-03-29 in +2 h is 2026-03-28T22:00Z; the change is at 01:00Z; midnight of 03-30 in +3 h is
    // 03-29T21:00Z.
    let before = bounds(&HELSINKI, 2026, 3, 28).unwrap();
    let spring = bounds(&HELSINKI, 2026, 3, 29).unwrap();
    let after = bounds(&HELSINKI, 2026, 3, 30).unwrap();
    assert_eq!(before, (D2026_03_28 - 2 * H, D2026_03_28 + 22 * H));
    assert_eq!(spring, (D2026_03_28 + 22 * H, D2026_03_28 + 45 * H));
    assert_eq!(spring.1 - spring.0, 23 * H);
    assert_eq!(after.0, spring.1);
    assert_eq!(after.1 - after.0, 24 * H);
    assert_eq!(before.1 - before.0, 24 * H);
    // The autumn change at 2026-10-25T01:00Z: 03:00 +3 h becomes 02:00 +2 h.
    let day_before = bounds(&HELSINKI, 2026, 10, 24).unwrap();
    let autumn = bounds(&HELSINKI, 2026, 10, 25).unwrap();
    let day_after = bounds(&HELSINKI, 2026, 10, 26).unwrap();
    assert_eq!(day_before, (D2026_10_24 - 3 * H, D2026_10_24 + 21 * H));
    assert_eq!(autumn, (D2026_10_24 + 21 * H, D2026_10_24 + 46 * H));
    assert_eq!(autumn.1 - autumn.0, 25 * H);
    assert_eq!(day_after, (autumn.1, autumn.1 + 24 * H));
}

#[test]
fn a_new_york_day_is_23_and_25_hours_at_its_changes() {
    // 2026-03-08: midnight -5 h is 05:00Z, the change at 07:00Z, the next midnight -4 h is 03-09T04:00Z.
    let spring = bounds(&NEW_YORK, 2026, 3, 8).unwrap();
    assert_eq!(
        spring,
        (1_772_953_200_000 - 2 * H, 1_772_953_200_000 + 21 * H)
    );
    assert_eq!(spring.1 - spring.0, 23 * H);
    // 2026-11-01: midnight -4 h is 04:00Z, the change at 06:00Z, the next midnight -5 h is 11-02T05:00Z.
    let autumn = bounds(&NEW_YORK, 2026, 11, 1).unwrap();
    assert_eq!(
        autumn,
        (1_793_512_800_000 - 2 * H, 1_793_512_800_000 + 23 * H)
    );
    assert_eq!(autumn.1 - autumn.0, 25 * H);
}

#[test]
fn a_half_hour_change_makes_a_day_of_a_day_and_a_half_hour() {
    // Lord Howe 2026-04-05: midnight +11 h is 04-04T13:00Z, the change at 15:00Z (02:00 -> 01:30), the next midnight
    // +10:30 is 04-05T13:30Z. 24 h 30 min.
    let end = bounds(&LORD_HOWE, 2026, 4, 5).unwrap();
    assert_eq!(end.1 - end.0, 24 * H + 30 * MIN);
    assert_eq!(end.0, 1_775_314_800_000 - 2 * H);
    // 2026-10-04: midnight +10:30 is 10-03T13:30Z, the change at 15:30Z (02:00 -> 02:30), the next midnight +11 h is
    // 10-04T13:00Z. 23 h 30 min.
    let start = bounds(&LORD_HOWE, 2026, 10, 4).unwrap();
    assert_eq!(start.1 - start.0, 23 * H + 30 * MIN);
    assert_eq!(start.0, 1_791_041_400_000 - 2 * H);
}

#[test]
fn a_change_at_midnight_moves_the_missing_hour_and_the_repeated_hour_to_the_right_day() {
    // 2018-11-04 in Sao Paulo: 00:00 never happens, the clock goes from 23:59 to 01:00 at 03:00Z. The day starts at the
    // change (local 01:00) and is 23 h long.
    let gap = bounds(&SAO_PAULO, 2018, 11, 4).unwrap();
    assert_eq!(gap.0, 1_541_300_400_000);
    assert_eq!(gap.1 - gap.0, 23 * H);
    assert_eq!(local_clock(&SAO_PAULO, gap.0).unwrap(), "01:00:00");
    assert_eq!(local_clock(&SAO_PAULO, gap.0 - 1).unwrap(), "23:59:59");
    // 2019-02-17: at 02:00Z the clock goes from 00:00 back to 23:00 of the 16th. The hour that happens twice is the
    // 16th's; the 17th starts at 03:00Z (its own 00:00) and is 24 h long; the 16th is 25 h long.
    let repeated = bounds(&SAO_PAULO, 2019, 2, 16).unwrap();
    let next = bounds(&SAO_PAULO, 2019, 2, 17).unwrap();
    assert_eq!(repeated.1 - repeated.0, 25 * H);
    assert_eq!(next.0, 1_550_368_800_000 + H);
    assert_eq!(next.1 - next.0, 24 * H);
    assert_eq!(repeated.1, next.0);
    assert_eq!(local_clock(&SAO_PAULO, next.0).unwrap(), "00:00:00");
    // Every instant of the repeated hour belongs to the 16th.
    for t in [1_550_368_800_000, 1_550_368_800_000 + 30 * MIN, next.0 - 1] {
        assert_eq!(local_date(&SAO_PAULO, t), Some(date(2019, 2, 16)), "{t}");
    }
}

#[test]
fn a_clock_that_falls_back_to_midnight_starts_the_day_at_its_first_midnight() {
    // 2026-03-01T00:00Z = 1_772_323_200_000. The local clock reads 00:00 at 2026-02-28T23:00Z (offset +1 h), runs to 00:59,
    // goes back to 00:00 at 2026-03-01T00:00Z and runs on in UTC. It never reads before midnight again after the first 00:00,
    // so the repeated hour is part of 2026-03-01 and the day is 25 hours long.
    let first = 1_772_323_200_000 - H;
    let day = bounds(&FELL_TO_MIDNIGHT, 2026, 3, 1).unwrap();
    assert_eq!(day, (first, first + 25 * H));
    assert_eq!(local_clock(&FELL_TO_MIDNIGHT, day.0).unwrap(), "00:00:00");
    let before = bounds(&FELL_TO_MIDNIGHT, 2026, 2, 28).unwrap();
    assert_eq!(before.1, day.0);
    for t in [day.0, 1_772_323_200_000 - 1, 1_772_323_200_000, day.1 - 1] {
        assert_eq!(
            local_date(&FELL_TO_MIDNIGHT, t),
            Some(date(2026, 3, 1)),
            "{t}"
        );
    }
}

#[test]
fn a_change_far_from_midnight_still_decides_the_day() {
    // The jump is 11 hours after midnight in UTC, 12 hours from where the day would start without it: the day starts at the
    // jump (local 11:00), and runs to midnight in UTC, 13 hours.
    let jump = 1_772_362_800_000;
    let day = bounds(&JUMPED_12H, 2026, 3, 1).unwrap();
    assert_eq!(day, (jump, jump + 13 * H));
    assert_eq!(local_clock(&JUMPED_12H, day.0).unwrap(), "11:00:00");
    assert_eq!(bounds(&JUMPED_12H, 2026, 2, 28).unwrap().1, jump);
}

#[test]
fn a_calendar_day_the_zone_skipped_has_no_range_and_its_neighbours_meet() {
    assert_eq!(bounds(&APIA, 2011, 12, 30), None);
    let before = bounds(&APIA, 2011, 12, 29).unwrap();
    let after = bounds(&APIA, 2011, 12, 31).unwrap();
    assert_eq!(before.1, after.0, "the 29th runs into the 31st");
    assert_eq!(before.1, 1_325_239_200_000);
    // The 29th is 24 h of -10 h: it is cut at the change, a day that ends at the clock reading 24:00 = the 31st's 00:00.
    assert_eq!(before.1 - before.0, 34 * H - 10 * H);
}

#[test]
fn the_days_of_a_year_partition_the_timeline_in_every_fixture_zone() {
    let zones: [(&str, &Table, i32, i32); 9] = [
        ("fell to midnight", &FELL_TO_MIDNIGHT, 2026, 2026),
        ("jumped 12 h", &JUMPED_12H, 2026, 2026),
        ("helsinki", &HELSINKI, 2026, 2026),
        ("new york", &NEW_YORK, 2026, 2026),
        ("lord howe", &LORD_HOWE, 2026, 2026),
        ("sao paulo", &SAO_PAULO, 2018, 2019),
        ("apia", &APIA, 2011, 2012),
        ("kathmandu", &KATHMANDU, 2026, 2026),
        ("utc", &UTC, 2026, 2026),
    ];
    for (name, zone, first_year, last_year) in zones {
        let mut cursor = CivilDate::new(first_year, 1, 1).unwrap();
        let end = CivilDate::new(last_year, 12, 31).unwrap();
        let mut previous_end: Option<i64> = None;
        let mut checked = 0;
        loop {
            if let Some((from, to)) = day_bounds(zone, cursor) {
                if let Some(p) = previous_end {
                    assert_eq!(
                        from,
                        p,
                        "{name} {}: a gap or an overlap before it",
                        cursor.iso()
                    );
                }
                previous_end = Some(to);
                // The first and the last instant of the day, and the middle, are on the day.
                for t in [from, from + (to - from) / 2, to - 1] {
                    assert_eq!(
                        local_date(zone, t),
                        Some(cursor),
                        "{name} {} at {t}",
                        cursor.iso()
                    );
                }
                // The instant after the day is the next one's.
                assert_ne!(
                    local_date(zone, to),
                    Some(cursor),
                    "{name} {} end",
                    cursor.iso()
                );
                checked += 1;
            }
            if cursor == end {
                break;
            }
            cursor = CivilDate::from_ordinal(cursor.ordinal() + 1).unwrap();
        }
        assert!(
            checked >= 700 || first_year == last_year && checked >= 364,
            "{name}: {checked}"
        );
    }
}

#[test]
fn a_zone_without_changes_has_days_of_24_hours_starting_at_its_midnight() {
    let (from, to) = bounds(&KATHMANDU, 2026, 1, 15).unwrap();
    assert_eq!(from, JAN15 - 5 * H - 45 * MIN);
    assert_eq!(to - from, 24 * H);
    assert_eq!(bounds(&UTC, 2026, 1, 15).unwrap(), (JAN15, JAN15 + 24 * H));
}

#[test]
fn a_closure_is_a_zone() {
    let plus_one = |_t: i64| H;
    assert_eq!(
        day_bounds(&plus_one, date(2026, 1, 15)),
        Some((JAN15 - H, JAN15 + 23 * H))
    );
    assert_eq!(local_date(&plus_one, JAN15 - H), Some(date(2026, 1, 15)));
    assert_eq!(
        local_date(&plus_one, JAN15 - H - 1),
        Some(date(2026, 1, 14))
    );
}

#[test]
fn the_ends_of_the_accepted_range() {
    // A day that starts before 2000-01-01T00:00Z, or ends after 2100-01-01T00:00Z, cannot be drawn.
    assert_eq!(bounds(&UTC, 2000, 1, 1), Some((D2000, D2000 + 24 * H)));
    assert_eq!(
        bounds(&KATHMANDU, 2000, 1, 1),
        None,
        "starts before 2000 in UTC"
    );
    assert_eq!(bounds(&UTC, 2099, 12, 31), Some((D2099_12_31, D2100)));
    let behind = Table(&[(i64::MIN, -5 * H)]);
    assert_eq!(
        bounds(&behind, 2099, 12, 31),
        None,
        "ends after 2100 in UTC"
    );
    // The date of an instant outside the range is none.
    assert_eq!(local_date(&UTC, D2000 - 1), None);
    assert_eq!(local_date(&UTC, D2100), None);
    assert_eq!(local_date(&UTC, D2000), Some(date(2000, 1, 1)));
    assert_eq!(local_date(&UTC, D2100 - 1), Some(date(2099, 12, 31)));
    assert_eq!(local_date(&UTC, i64::MIN), None);
    assert_eq!(local_date(&UTC, i64::MAX), None);
}

#[test]
fn an_extreme_zone_never_panics() {
    for offset in [i64::MIN, i64::MAX, -14 * H, 14 * H, 100 * H] {
        let zone = move |_t: i64| offset;
        let _ = day_bounds(&zone, date(2026, 1, 15));
        let _ = local_date(&zone, JAN15);
        let _ = hour_ticks(&zone, JAN15, JAN15 + DAY_MS, 3);
        let _ = local_clock(&zone, JAN15);
    }
}

// ---- the calendar -------------------------------------------------------------------------------------------------

#[test]
fn every_day_of_the_range_round_trips_through_its_ordinal_and_keeps_its_weekday_in_step() {
    let mut weekday = i64::from(date(2000, 1, 1).weekday());
    assert_eq!(weekday, 5, "2000-01-01 was a Saturday");
    for ordinal in 0..RANGE_DAYS {
        let d = CivilDate::from_ordinal(ordinal).unwrap();
        assert_eq!(d.ordinal(), ordinal, "{d:?}");
        assert_eq!(i64::from(d.weekday()), weekday, "{}", d.iso());
        weekday = (weekday + 1) % 7;
    }
    assert_eq!(CivilDate::from_ordinal(-1), None);
    assert_eq!(CivilDate::from_ordinal(RANGE_DAYS), None);
    assert_eq!(CivilDate::from_ordinal(i64::MAX), None);
    assert_eq!(CivilDate::from_ordinal(i64::MIN), None);
    assert_eq!(date(2099, 12, 31).ordinal(), RANGE_DAYS - 1);
}

#[test]
fn known_weekdays() {
    // Monday 0 ... Sunday 6.
    assert_eq!(date(2026, 1, 15).weekday(), 3, "a Thursday");
    assert_eq!(date(2024, 2, 29).weekday(), 3, "a Thursday");
    assert_eq!(date(2026, 3, 29).weekday(), 6, "a Sunday");
    assert_eq!(date(2026, 10, 25).weekday(), 6, "a Sunday");
    assert_eq!(date(2025, 9, 1).weekday(), 0, "a Monday");
}

#[test]
fn dates_that_do_not_exist_are_refused() {
    for (y, m, d) in [
        (2026, 2, 29),
        (2100, 1, 1),
        (1999, 12, 31),
        (2026, 4, 31),
        (2026, 0, 1),
        (2026, 13, 1),
        (2026, 1, 0),
        (2026, 1, 32),
        (i32::MAX, 1, 1),
        (i32::MIN, 1, 1),
    ] {
        assert_eq!(CivilDate::new(y, m, d), None, "{y}-{m}-{d}");
    }
    assert!(CivilDate::new(2024, 2, 29).is_some(), "a leap day");
    assert!(CivilDate::new(2000, 2, 29).is_some(), "2000 is a leap year");
    assert!(CivilDate::new(2100, 2, 29).is_none());
    assert_eq!(month_days(2026, 0), 0);
    assert_eq!(month_days(2026, 13), 0);
}

#[test]
fn month_cells_are_whole_weeks_holding_each_day_once_in_its_weekday_column() {
    let mut rows_seen = [false; 7];
    for year in [2024, 2025, 2026, 2027, 2000, 2099] {
        for month in 1..=12_u8 {
            let cells = month_cells(year, month).unwrap();
            assert_eq!(cells.len() % 7, 0, "{year}-{month}");
            rows_seen[cells.len() / 7] = true;
            let days: Vec<CivilDate> = cells.iter().flatten().copied().collect();
            assert_eq!(
                days.len(),
                usize::from(month_days(year, month)),
                "{year}-{month}"
            );
            for (i, cell) in cells.iter().enumerate() {
                if let Some(d) = cell {
                    assert_eq!(usize::from(d.weekday()), i % 7, "{}", d.iso());
                    assert_eq!((d.year(), d.month()), (year, month));
                }
            }
            // The days are in order, and nothing but blanks surrounds them: no empty week at either end.
            assert!(days.windows(2).all(|w| w[0] < w[1]));
            assert!(cells[..7].iter().any(Option::is_some), "{year}-{month}");
            assert!(
                cells[cells.len() - 7..].iter().any(Option::is_some),
                "{year}-{month}"
            );
        }
    }
    // 4, 5 and 6 week months all occur: February 2027 starts on a Monday and has 28 days (4 rows).
    assert!(
        rows_seen[4] && rows_seen[5] && rows_seen[6],
        "{rows_seen:?}"
    );
    // January 2026 starts on a Thursday: three blanks, 31 days, 5 weeks.
    let jan = month_cells(2026, 1).unwrap();
    assert_eq!(jan.len(), 35);
    assert_eq!(jan.iter().take_while(|c| c.is_none()).count(), 3);
    // August 2026 starts on a Saturday and has 31 days: 6 weeks.
    assert_eq!(month_cells(2026, 8).unwrap().len(), 42);
    assert_eq!(month_cells(2027, 2).unwrap().len(), 28);
    assert_eq!(month_cells(2026, 0), None);
    assert_eq!(month_cells(2026, 13), None);
    assert_eq!(month_cells(1999, 12), None);
    assert_eq!(month_cells(2100, 1), None);
}

#[test]
fn months_shift_within_the_range_only() {
    assert_eq!(shift_month(2026, 1, 1), Some((2026, 2)));
    assert_eq!(shift_month(2026, 1, -1), Some((2025, 12)));
    assert_eq!(shift_month(2026, 12, 1), Some((2027, 1)));
    assert_eq!(shift_month(2026, 3, 12), Some((2027, 3)));
    assert_eq!(shift_month(2026, 3, -27), Some((2023, 12)));
    assert_eq!(shift_month(2000, 1, -1), None);
    assert_eq!(shift_month(2000, 1, 0), Some((2000, 1)));
    assert_eq!(shift_month(2099, 12, 1), None);
    assert_eq!(shift_month(2099, 12, 0), Some((2099, 12)));
    assert_eq!(shift_month(2026, 0, 1), None);
    assert_eq!(shift_month(2026, 13, 1), None);
    assert_eq!(shift_month(2026, 6, i32::MAX), None);
    assert_eq!(shift_month(2026, 6, i32::MIN), None);
    assert_eq!(shift_month(i32::MAX, 6, 1), None);
}

// ---- texts --------------------------------------------------------------------------------------------------------

#[test]
fn the_labels() {
    assert_eq!(month_label(2026, 1), "January 2026");
    assert_eq!(month_label(2026, 12), "December 2026");
    assert_eq!(month_label(2026, 0), " 2026");
    assert_eq!(day_label(date(2026, 1, 15)), "Thu 15 Jan 2026");
    assert_eq!(day_label(date(2026, 3, 1)), "Sun 1 Mar 2026");
    assert_eq!(WEEKDAY_NAMES[0], "Mon");
    assert_eq!(date(2026, 1, 5).iso(), "2026-01-05");
}

#[test]
fn the_offset_text() {
    for (ms, want) in [
        (0, "UTC"),
        (2 * H, "UTC+02:00"),
        (-5 * H, "UTC-05:00"),
        (5 * H + 45 * MIN, "UTC+05:45"),
        (-(3 * H + 30 * MIN), "UTC-03:30"),
        (14 * H, "UTC+14:00"),
        (-30_000, "UTC-00:01"),
        (29_999, "UTC"),
    ] {
        assert_eq!(offset_label(ms), want, "{ms}");
    }
    // The extremes are text, not a panic.
    assert!(offset_label(i64::MIN).starts_with("UTC-"));
    assert!(offset_label(i64::MAX).starts_with("UTC+"));
}

#[test]
fn a_day_with_a_change_names_both_offsets() {
    for (name, zone, y, m, d, want) in [
        ("plain", &HELSINKI, 2026, 1, 15, "UTC+02:00"),
        ("summer", &HELSINKI, 2026, 7, 1, "UTC+03:00"),
        (
            "spring change",
            &HELSINKI,
            2026,
            3,
            29,
            "UTC+02:00, then UTC+03:00",
        ),
        (
            "autumn change",
            &HELSINKI,
            2026,
            10,
            25,
            "UTC+03:00, then UTC+02:00",
        ),
        (
            "half hour",
            &LORD_HOWE,
            2026,
            4,
            5,
            "UTC+11:00, then UTC+10:30",
        ),
        ("utc", &UTC, 2026, 1, 15, "UTC"),
        // The change is at the instant the day ends (or starts): it belongs to the next day, which starts with the new offset.
        ("change at the end", &SAO_PAULO, 2018, 11, 3, "UTC-03:00"),
        ("change at the start", &SAO_PAULO, 2018, 11, 4, "UTC-02:00"),
        (
            "new york",
            &NEW_YORK,
            2026,
            11,
            1,
            "UTC-04:00, then UTC-05:00",
        ),
    ] {
        let (from, to) = bounds(zone, y, m, d).unwrap();
        assert_eq!(day_offset_label(zone, from, to), want, "{name}");
    }
    // A reversed or empty range does not panic.
    assert_eq!(day_offset_label(&UTC, 10, 10), "UTC");
    assert_eq!(day_offset_label(&UTC, 10, 0), "UTC");
}

#[test]
fn the_local_clock_follows_the_zone_and_the_range() {
    let noon = 1_768_478_400_000;
    assert_eq!(local_clock(&UTC, noon).unwrap(), "12:00:00");
    assert_eq!(local_clock(&HELSINKI, noon).unwrap(), "14:00:00");
    assert_eq!(local_clock(&NEW_YORK, noon).unwrap(), "07:00:00");
    assert_eq!(local_clock(&KATHMANDU, noon).unwrap(), "17:45:00");
    assert_eq!(local_clock(&UTC, noon + 999).unwrap(), "12:00:00");
    assert_eq!(local_clock(&UTC, D2000 - 1), None);
    assert_eq!(local_clock(&UTC, D2100), None);
}

#[test]
fn ticks_are_at_the_local_hours_and_skip_or_repeat_what_the_zone_does() {
    let hours = |ticks: &[(i64, u32)]| ticks.iter().map(|t| t.1).collect::<Vec<_>>();
    // A plain day: 0, 3, ... 21 at 3 hour distance.
    let (from, to) = bounds(&UTC, 2026, 1, 15).unwrap();
    let ticks = hour_ticks(&UTC, from, to, 3);
    assert_eq!(hours(&ticks), [0, 3, 6, 9, 12, 15, 18, 21]);
    assert_eq!(ticks[0].0, from);
    assert!(ticks.windows(2).all(|w| w[1].0 - w[0].0 == 3 * H));
    // Every hour: 24 ticks.
    assert_eq!(hour_ticks(&UTC, from, to, 1).len(), 24);
    // Spring day in Helsinki: 03:00 does not exist.
    let (from, to) = bounds(&HELSINKI, 2026, 3, 29).unwrap();
    assert_eq!(
        hours(&hour_ticks(&HELSINKI, from, to, 3)),
        [0, 6, 9, 12, 15, 18, 21]
    );
    assert_eq!(hour_ticks(&HELSINKI, from, to, 1).len(), 23);
    // Autumn day: 03:00 happens twice, an hour apart.
    let (from, to) = bounds(&HELSINKI, 2026, 10, 25).unwrap();
    let ticks = hour_ticks(&HELSINKI, from, to, 3);
    assert_eq!(hours(&ticks), [0, 3, 3, 6, 9, 12, 15, 18, 21]);
    assert_eq!(ticks[2].0 - ticks[1].0, H);
    assert_eq!(hour_ticks(&HELSINKI, from, to, 1).len(), 25);
    // A half-hour zone: the ticks are at the local hours, half past in UTC.
    let (from, to) = bounds(&KATHMANDU, 2026, 1, 15).unwrap();
    let ticks = hour_ticks(&KATHMANDU, from, to, 6);
    assert_eq!(hours(&ticks), [0, 6, 12, 18]);
    assert!(
        ticks
            .iter()
            .all(|t| (t.0 + 5 * H + 45 * MIN).rem_euclid(DAY_MS) % (6 * H) == 0)
    );
    // Every tick is inside the day, and `every` 0 is every hour rather than a division by zero.
    assert_eq!(
        hour_ticks(&UTC, from, to, 0).len(),
        hour_ticks(&UTC, from, to, 1).len()
    );
    assert_eq!(hour_ticks(&UTC, to, from, 3).len(), 0);
    // A range that does not start on a whole local hour has no tick before it: from 00:30 the first tick is 01:00.
    let (day_from, day_to) = bounds(&UTC, 2026, 1, 15).unwrap();
    let ticks = hour_ticks(&UTC, day_from + 30 * MIN, day_to, 1);
    assert_eq!(ticks.len(), 23);
    assert_eq!(ticks[0], (day_from + H, 1));
}

#[test]
fn lord_howe_days_tick_exactly_the_hours_that_exist() {
    // 2026-04-05, back: at 02:00 the clock reads 01:30, so 01:00 happens once and every hour 0..=23 is ticked once.
    let (from, to) = bounds(&LORD_HOWE, 2026, 4, 5).unwrap();
    let hours: Vec<u32> = hour_ticks(&LORD_HOWE, from, to, 1)
        .iter()
        .map(|t| t.1)
        .collect();
    assert_eq!(hours, (0..=23).collect::<Vec<u32>>());
    assert_eq!(hours.iter().filter(|h| **h == 1).count(), 1);
    // 2026-10-04, forward: at 02:00 the clock reads 02:30, so there is no 02:00: 23 ticks, no 2.
    let (from, to) = bounds(&LORD_HOWE, 2026, 10, 4).unwrap();
    let hours: Vec<u32> = hour_ticks(&LORD_HOWE, from, to, 1)
        .iter()
        .map(|t| t.1)
        .collect();
    let want: Vec<u32> = (0..=23).filter(|h| *h != 2).collect();
    assert_eq!(hours, want);
    assert_eq!(hours.len(), 23);
}
