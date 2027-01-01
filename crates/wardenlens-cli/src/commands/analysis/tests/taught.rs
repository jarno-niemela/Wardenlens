//! The rule of ADR 0017 section 10: no event is judged with a mask that saw its slot.

use wardenlens_core::motion::{AreaMark, AreasEdit, FilterSwitch, Mode, MotionMask};

use super::super::event::EventTime;
use super::super::taught::{Lessons, Ranges, Taught};
use super::START;
use super::event::{ENOUGH, a_day, event, report};

const MINUTE: i64 = 60_000;

#[test]
fn stretches_end_with_a_step_of_more_than_a_second() {
    let mut ranges = Ranges::default();
    for at in [0, 200, 1200, 2201, 2201, 2000, 2400] {
        ranges.add(at);
    }
    assert_eq!(ranges.0, [(0, 1200), (2201, 2201), (2000, 2400)]);
    for (at, reach, before) in [
        (-1, None, None),
        (0, Some(1200), None),
        (1200, Some(1200), None),
        (1201, None, Some(1200)),
        (2300, Some(2400), Some(2201)),
        (2401, None, Some(2400)),
    ] {
        assert_eq!(
            (ranges.reach(at), ranges.last_before(at)),
            (reach, before),
            "{at}"
        );
    }
}

/// The event needs what is from 10 s before its start to 0.4 s after its close, and the mask must stay 5 minutes away from that.
#[test]
fn a_mask_judges_nothing_within_5_minutes_of_what_it_saw() {
    let event = event(15, 20);
    let (from, to) = (START + 5000, START + 25_400);
    for (first, last, may) in [
        (from - 20 * MINUTE, from - 5 * MINUTE - 1, true),
        (from - 20 * MINUTE, from - 5 * MINUTE, false),
        (from + 1000, from + 2000, false),
        (from - 20 * MINUTE, to + 20 * MINUTE, false),
        (to + 5 * MINUTE, to + 20 * MINUTE, false),
        (to + 5 * MINUTE + 1, to + 20 * MINUTE, true),
    ] {
        let far = (START - 900 * MINUTE, START - 800 * MINUTE);
        let taught = Taught::restored(MotionMask::new(), Ranges(vec![far, (first, last)]));
        let given = taught.to_judge(event);
        assert_eq!(given.is_some(), may, "{} {}", first - from, last - to);
    }
}

fn below(state: &mut u64, n: i64) -> i64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    i64::try_from(*state >> 20).unwrap() % n
}

/// Random events in random video. Each is judged with a mask that saw nothing near it, and what could be shown to a mask was.
#[test]
fn every_event_has_a_mask_that_did_not_see_it() {
    let mut dice = 1;
    for case in 0..60 {
        let count = usize::try_from(below(&mut dice, 9)).unwrap();
        let events: Vec<_> = (0..count)
            .map(|_| {
                let start = below(&mut dice, 40_000);
                event(start, start + below(&mut dice, 300))
            })
            .collect();
        let with_all = case % 2 == 0;
        let mut lessons = Lessons::new(&events, with_all, None);
        assert_eq!(lessons.is_empty(), count == 0 && !with_all);
        let mut shown = Vec::new();
        let mut at = START - 1000;
        while at < START + 41_000_000 {
            at += 1 + below(&mut dice, 300_000);
            let frame = u64::try_from(shown.len()).unwrap();
            lessons.observe(&report(frame, &[]), at);
            shown.push(at);
        }
        let masks = lessons.into_masks();
        assert_eq!(masks.len(), count.min(2) + usize::from(with_all));
        let seen: Vec<_> = masks.iter().map(|taught| taught.to_keep().1).collect();
        let saw = |mask: usize, at: i64| {
            let mut ranges = seen[mask].0.iter();
            ranges.any(|(first, last)| (*first..=*last).contains(&at))
        };
        for event in &events {
            let near = |at: i64| {
                at >= event.start - 10_000 - 5 * MINUTE && at <= event.close + 400 + 5 * MINUTE
            };
            let judges = (0..masks.len()).filter(|n| masks[*n].to_judge(*event).is_some());
            let judges: Vec<_> = judges.collect();
            assert!(!judges.is_empty(), "{case}: nobody may judge {event:?}");
            for mask in judges {
                let seen = shown.iter().find(|at| near(**at) && saw(mask, **at));
                assert_eq!(seen, None, "{case}");
            }
        }
        // Outside the time of all events, with 6 minutes on each side, every mask saw everything, and one always did.
        let first = events.iter().map(|event| event.start).min();
        let last = events.iter().map(|event| event.close).max();
        for at in shown {
            let is_out = first.is_none_or(|first| at < first - 6 * MINUTE)
                || last.is_none_or(|last| at > last + 6 * MINUTE);
            for mask in 0..masks.len() {
                let is_all = with_all && mask == 0;
                assert!(saw(mask, at) || !(is_out || is_all), "{case} {mask}");
            }
        }
    }
}

/// The cloth moves in 6 hours, which is just enough. An event in the last of them: the mask that may judge it has only seen 5,
/// and the one that has learned the cloth may not.
#[test]
fn the_hour_of_an_event_does_not_teach_the_mask_that_judges_it() {
    let hour = 3_600_000;
    let start = START + 24 * hour + 7 * MINUTE;
    let event = EventTime {
        start,
        close: start + 7000,
    };
    let (mut lessons, mut at) = (Lessons::new(&[event], true, None), START);
    a_day(&ENOUGH, |report| {
        lessons.observe(report, at);
        at += 200;
    });
    let masks = lessons.into_masks();
    let cells = |taught: &Taught| {
        let bytes = taught.to_keep().0;
        let mask = MotionMask::from_bytes(&bytes).unwrap();
        mask.area(Mode::Infrared).len()
    };
    assert_eq!(masks.iter().map(cells).collect::<Vec<_>>(), [16, 0]);
    let may_judge = masks.iter().map(|taught| taught.to_judge(event).is_some());
    assert_eq!(may_judge.collect::<Vec<_>>(), [false, true]);
    let [all, half] = [0, 1].map(|n| masks[n].size());
    assert_eq!(all, (25 * hour - 200, [0, 16]));
    assert_eq!(half.1, [0, 0]);
    // 17.4 s that the event needs, twice 301 s, and the steps to the frames beside them.
    let held_out = all.0 - half.0;
    assert!((619_400..=619_800).contains(&held_out), "{held_out}");
}

/// The cloth moves in columns and rows 10 and 11. With areas that are given, it is learned only where it is watched.
#[test]
fn a_mask_learns_with_the_areas_that_are_given() {
    let road = (0..32).map(|column| (AreaMark::NotWatched, column, 11));
    let areas = AreasEdit::new(road, FilterSwitch::On).unwrap();
    let (mut lessons, mut at) = (Lessons::new(&[], true, Some(&areas)), START);
    a_day(&ENOUGH, |report| {
        lessons.observe(report, at);
        at += 200;
    });
    let bytes = lessons.into_masks()[0].to_keep().0;
    let mask = MotionMask::from_bytes(&bytes).unwrap();
    assert_eq!(mask.learned(Mode::Infrared).len(), 2);
}
