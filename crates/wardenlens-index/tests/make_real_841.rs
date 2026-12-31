//! A user's "not a false alarm" in the store (ticket #841, ADR 0017 sections 6 and 8): from any verdict to `real`, open or
//! closed, and nothing that the store does later takes it back.

#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    reason = "integration-test helpers with small bounded values"
)]

use std::os::unix::fs::PermissionsExt as _;

use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    Change, EndReason, Event, EventEnd, EventId, EventKind, EventParts, EventSource, EventSources,
    FilterReason, PrunePolicy, Transition, Verdict,
};
use wardenlens_core::time::UnixMs;
use wardenlens_index::Index;

const T: i64 = 1_700_000_000_000;
const USUAL: Verdict = Verdict::Filtered(FilterReason::UsualMotion);

fn ms(at: i64) -> UnixMs {
    UnixMs::new(at).unwrap()
}

fn eid(n: u64) -> EventId {
    EventId::new(n).unwrap()
}

fn index() -> (tempfile::TempDir, Index) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let index = Index::open(&dir.path().join("index.db")).unwrap();
    (dir, index)
}

/// Event `id` of cam-a, one second long unless it is open; the higher the id, the later.
fn event(id: u64, kind: EventKind, open: bool, verdict: Verdict) -> Event {
    let start = T + i64::try_from(id).unwrap() * 10_000;
    Event::new(EventParts {
        id: eid(id),
        camera: CameraId::new("cam-a").unwrap(),
        kind,
        sources: EventSources::of(EventSource::Onvif),
        started_at: ms(start),
        end: if open {
            EventEnd::Open
        } else {
            EventEnd::Closed {
                at: ms(start + 1_000),
                reason: EndReason::Stopped,
            }
        },
        updated_at: ms(start + 1_000),
        verdict,
    })
    .unwrap()
}

fn motion(id: u64, open: bool, verdict: Verdict) -> Event {
    event(id, EventKind::Motion, open, verdict)
}

fn put(index: &mut Index, event: &Event) {
    let t = Transition {
        seq: 1,
        change: Change::Updated,
        event: event.clone(),
    };
    index.apply_event(&t).unwrap();
}

fn verdict(index: &Index, id: u64) -> Option<Verdict> {
    index.get_event(eid(id)).unwrap().map(|e| e.verdict())
}

fn every_verdict() -> Vec<Verdict> {
    [Verdict::None, Verdict::Pending, Verdict::Real]
        .into_iter()
        .chain(FilterReason::ALL.map(Verdict::Filtered))
        .collect()
}

#[test]
fn any_verdict_of_an_open_or_closed_event_becomes_real_and_nothing_else_changes() {
    for open in [true, false] {
        for before in every_verdict() {
            let (_dir, mut index) = index();
            let (event, other) = (motion(1, open, before), motion(2, false, USUAL));
            put(&mut index, &event);
            put(&mut index, &other);
            let mut want = event.into_parts();
            want.verdict = Verdict::Real;
            let want = Event::new(want).unwrap();
            for time in 1..=2 {
                let told = index.make_event_real(eid(1)).unwrap();
                assert_eq!(told.as_ref(), Some(&want), "{before:?} {open} time {time}");
            }
            assert_eq!(index.get_event(eid(1)).unwrap(), Some(want));
            assert_eq!(index.get_event(eid(2)).unwrap(), Some(other));
        }
    }
}

#[test]
fn an_unknown_event_and_one_of_another_kind_stay_what_they_are() {
    let (_dir, mut index) = index();
    let person = event(1, EventKind::Person, false, Verdict::None);
    put(&mut index, &person);
    assert_eq!(index.make_event_real(eid(1)).unwrap(), Some(person.clone()));
    assert_eq!(index.get_event(eid(1)).unwrap(), Some(person));
    let largest = eid(u64::try_from(i64::MAX).unwrap());
    for unknown in [eid(2), largest] {
        assert_eq!(index.make_event_real(unknown).unwrap(), None);
    }
}

/// Every write of the event that was on its way when the user clicked: open or closed, with any verdict.
#[test]
fn a_late_write_does_not_take_the_word_back() {
    for stored_open in [true, false] {
        for late_open in [true, false] {
            for late in every_verdict() {
                let (_dir, mut index) = index();
                put(&mut index, &motion(1, stored_open, USUAL));
                index.make_event_real(eid(1)).unwrap();
                put(&mut index, &motion(1, late_open, late));
                let at = format!("{stored_open} {late_open} {late:?}");
                assert_eq!(verdict(&index, 1), Some(Verdict::Real), "{at}");
                let closed = !(stored_open && late_open);
                let stored = index.get_event(eid(1)).unwrap().unwrap();
                assert_eq!(!stored.is_open(), closed, "the close still arrives: {at}");
            }
        }
    }
}

/// The 21st and older false alarms go. The user clicks before the run, or between two of its steps.
#[test]
fn a_prune_does_not_delete_the_event_before_or_during_its_run() {
    for during in [false, true] {
        let (_dir, mut index) = index();
        let rows = (1..=300).map(|id| Transition {
            seq: id,
            change: Change::Closed,
            event: motion(id, false, USUAL),
        });
        index.apply_events(&rows.collect::<Vec<_>>()).unwrap();
        let policy = PrunePolicy::default();
        if !during {
            index.make_event_real(eid(1)).unwrap();
        }
        let mut plan = index.prune_plan(&policy).unwrap();
        assert_eq!(index.prune_step(&mut plan).unwrap().unwrap().filtered, 250);
        // The first step took 31 to 280, the newest of those that go; the oldest are left.
        let click = if during { 2 } else { 1 };
        assert!(index.make_event_real(eid(click)).unwrap().is_some());
        while index.prune_step(&mut plan).unwrap().is_some() {}
        assert_eq!(verdict(&index, click), Some(Verdict::Real), "{during}");
        assert_eq!(verdict(&index, 3), None, "the others went");
        index.prune_events(&policy, ms(T)).unwrap();
        assert_eq!(verdict(&index, click), Some(Verdict::Real), "a later run");
        assert_eq!(verdict(&index, 281), Some(USUAL), "and the 20 newest stay");
    }
}

/// What a start does to the events of the last run: the close of the open ones, the reset of what nobody watched to its end.
#[test]
fn a_restart_does_not_take_the_word_back() {
    for open in [true, false] {
        let (dir, mut index) = index();
        put(&mut index, &motion(1, open, USUAL));
        put(&mut index, &motion(2, open, USUAL));
        index.make_event_real(eid(1)).unwrap();
        drop(index);
        let mut index = Index::open(&dir.path().join("index.db")).unwrap();
        index.recover_open_events(ms(T + 100_000)).unwrap();
        assert_eq!(verdict(&index, 1), Some(Verdict::Real), "{open}");
        assert_eq!(verdict(&index, 2), Some(Verdict::None), "{open}");
        assert!(!index.get_event(eid(1)).unwrap().unwrap().is_open());
    }
}
