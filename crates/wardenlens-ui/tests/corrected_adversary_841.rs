//! Adversary tests for a correction that reaches the pages of others (#841): an event of any age, told by the socket as an
//! `updated` one that is over and real. Synthetic data only.
#![expect(clippy::arithmetic_side_effects, reason = "test code")]

use wardenlens_ui::api::types::{EventDto, EventList};
use wardenlens_ui::motion::{Motion, MotionStore};
use wardenlens_ui::recent::{Feed, Filter, Query, Show};

const NOON: i64 = 1_768_478_400_000;
const MINUTE: i64 = 60_000;

fn ev(id: u64, start: i64, verdict: &str) -> EventDto {
    EventDto {
        id,
        camera: "cam-1".to_owned(),
        kind: "motion".to_owned(),
        sources: vec!["onvif".to_owned()],
        started_at: start,
        ended_at: Some(start + 5_000),
        end_reason: Some("stopped".to_owned()),
        truncated: false,
        verdict: Some(verdict.to_owned()),
        filter_reason: (verdict == "filtered").then(|| "usual_motion".to_owned()),
    }
}

fn list(events: Vec<EventDto>, next: Option<&str>) -> EventList {
    EventList {
        events,
        next_cursor: next.map(str::to_owned),
    }
}

fn ids(feed: &Feed) -> Vec<u64> {
    feed.cards().iter().map(|e| e.id).collect()
}

/// The default list of another browser never had the false alarm. It comes at the place of its start, once, and one that is
/// older than the pages read comes with its page.
#[test]
fn adv841_another_page_gets_the_card_at_its_place_and_only_once() {
    let query = Query::new(&Filter::default().with_show(Show::Shown), NOON).unwrap();
    for (corrected, want_now, want_later) in [
        (3, vec![5, 3, 2], vec![5, 3, 2, 1]),
        (0, vec![5, 2], vec![5, 2, 1, 0]),
    ] {
        let at = |id: u64| NOON - (10 - i64::try_from(id).unwrap()) * MINUTE;
        let real = ev(corrected, at(corrected), "real");
        let mut feed = Feed::default();
        feed.restart(Show::Shown);
        let first = vec![ev(5, at(5), "none"), ev(2, at(2), "real")];
        feed.first_page(list(first, Some("next")));
        for _ in 0..2 {
            feed.apply_live(&query, real.clone());
            assert_eq!(ids(&feed), want_now, "event {corrected}");
        }
        // A verdict of the judge that crossed the click does not take it back.
        feed.apply_live(&query, ev(corrected, at(corrected), "filtered"));
        assert_eq!(ids(&feed), want_now, "event {corrected}");
        let mut second = vec![ev(1, at(1), "none")];
        if corrected == 0 {
            second.push(real.clone());
        }
        feed.append(list(second, None));
        assert_eq!(ids(&feed), want_later, "event {corrected}");
    }
}

/// Yesterday's event, corrected now, is no motion of now: the tile stays as it was and gets no recap of it.
#[test]
fn adv841_an_old_event_that_becomes_real_does_not_move_the_live_grid() {
    let window = 10 * MINUTE;
    let day = 24 * 60 * MINUTE;
    let mut idle = MotionStore::new();
    idle.take_live(&ev(1, NOON - day, "real"));
    assert_eq!(idle.state("cam-1", NOON, window), Motion::Idle);
    assert_eq!(idle.recap_event("cam-1", NOON, window), None);

    let mut recent = MotionStore::new();
    recent.apply(&ev(9, NOON - MINUTE, "real"));
    let before = recent.recap_event("cam-1", NOON, window);
    assert!(before.is_some());
    // More corrections than a camera has places.
    for id in 10..600 {
        recent.take_live(&ev(id, NOON - day + i64::try_from(id).unwrap(), "real"));
    }
    assert_eq!(recent.recap_event("cam-1", NOON, window), before);
    assert_eq!(recent.state("cam-1", NOON, window), Motion::Recent);
}
