//! An edit and the other jobs of a camera, with a store made by hand: who waits, who has left, and which write is last (#920).

use wardenlens_core::motion::{AreaMark, FilterSwitch, MaskEdit, MaskError, MaskState};

use super::super::super::edit::{Asked, Waiter};
use super::super::super::port::{self, LIMIT};
use super::super::areas_920::{edit_of, user};
use super::*;

const LOCKED: AreaMark = AreaMark::Locked;

impl Desk {
    /// Learns nothing yet, and knows what is stored.
    async fn ready(store: &Fake) -> Self {
        let mut desk = Self::new(store).await;
        desk.wait(FRAME).await;
        desk
    }

    fn asks(&self, marks: &[(AreaMark, CellSet)], filter: FilterSwitch) -> (Asked, Waiter) {
        let view = self.kept.view(None, None).unwrap();
        Asked::new(MaskEdit {
            revision: user(&view).revision.clone(),
            areas: edit_of(marks, filter),
            by: "user 7".to_owned(),
        })
    }

    /// The locked cells that the judge uses.
    fn locked(&self) -> CellSet {
        *self.kept.usable().areas().cells(LOCKED)
    }
}

/// The areas are stored only when the gate gets a permit.
fn slow_areas() -> Fake {
    let store = FakeStore::new(vec![], vec![]);
    store.areas_gate.forget_permits(1_000_000);
    store
}

const CHANGED: &[&str] = &["INFO", "camera=cam-a ", "the motion mask was changed"];

/// The caller leaves between the write and its answer, or waits for longer than 5 s. The change is stored, used and logged once.
#[tokio::test(start_paused = true)]
async fn a_change_that_has_begun_goes_on_without_its_caller() {
    for is_gone in [true, false] {
        let log = ThreadLog::start();
        let store = slow_areas();
        let mut desk = Desk::ready(&store).await;
        let (asked, caller) = desk.asks(&[(LOCKED, area(1, 1, 2, 2))], FilterSwitch::Off);
        desk.kept.begin(asked);
        if is_gone {
            drop(caller);
        } else {
            assert_eq!(caller.answer(LIMIT).await, Err(MaskError::NotKnownYet));
        }
        desk.wait(FRAME).await;
        assert!(
            desk.locked().is_empty() && !desk.kept.is_free(),
            "stored first"
        );
        assert_eq!(log.matching(CHANGED).len(), 0);
        store.areas_gate.add_permits(1);
        desk.wait(FRAME).await;
        assert!(desk.locked() == area(1, 1, 2, 2) && desk.kept.is_free());
        assert_eq!(desk.kept.usable().areas(), &store.areas.lock().unwrap()[0]);
        assert_eq!(log.matching(CHANGED).len(), 1, "{}", log.text());
    }
}

/// After 5 s nobody is told any more what the write did, so the state is "loading" until the store has answered: with the new
/// areas, or with the old ones if it refuses. Nothing is saved without its marks meanwhile.
#[tokio::test(start_paused = true)]
async fn a_change_without_an_answer_for_5_s_counts_as_loading() {
    for is_refused in [false, true] {
        let log = ThreadLog::start();
        let store = slow_areas();
        let known = stored_mask(learned().to_bytes());
        store.loads.lock().unwrap().push_back(Ok(known));
        if is_refused {
            store.area_failures.lock().unwrap().push_back(in_use());
        }
        let mut desk = Desk::ready(&store).await;
        let (asked, _caller) = desk.asks(&[(LOCKED, area(3, 8, 8, 7))], FilterSwitch::On);
        desk.kept.begin(asked);
        let is_loading =
            |desk: &Desk| desk.kept.view(None, None).unwrap().state == MaskState::Loading;
        desk.wait(Duration::from_millis(4_998)).await;
        assert!(!is_loading(&desk) && !desk.kept.usable().area(Mode::Day).is_empty());
        assert_eq!(desk.kept.text(Mode::Day), "active");
        desk.wait(Duration::from_millis(4)).await;
        assert!(is_loading(&desk) && desk.kept.usable().area(Mode::Day).is_empty());
        assert_eq!(desk.kept.text(Mode::Day), "loading");
        assert_eq!(
            log.matching(&["WARN", "camera=cam-a ", "by=\"user 7\"", "for 5 s"])
                .len(),
            1
        );
        desk.show(true);
        desk.wait(FRAME).await;
        assert_eq!(store.saved().len(), 0);
        store.areas_gate.add_permits(9);
        desk.wait(FRAME).await;
        assert!(!is_loading(&desk) && desk.kept.is_free());
        assert_eq!(desk.kept.usable().area(Mode::Day).is_empty(), !is_refused);
        assert_eq!(store.calls.lock().unwrap()[0], Call::Load);
        assert!(!store.calls.lock().unwrap()[1..].contains(&Call::Load));
        desk.slot(false).await;
        assert_eq!(store.saved().len(), 1, "it was only late");
    }
}

/// A save that breaks off while a change is late says nothing about the areas.
#[tokio::test(start_paused = true)]
async fn a_job_that_fails_while_a_change_is_late_does_not_end_the_filtering() {
    let store = slow_areas();
    let mut desk = Desk::ready(&store).await;
    let (asked, _caller) = desk.asks(&[], FilterSwitch::Off);
    desk.kept.begin(asked);
    desk.wait(LIMIT + FRAME).await;
    let failure = tokio::spawn(async { panic!("synthetic") });
    let failure: Result<Done, _> = failure.await.map(|()| Done::Loaded(None));
    desk.kept.take(failure);
    desk.wait(FRAME).await;
    assert_eq!(desk.kept.text(Mode::Day), "loading");
    store.areas_gate.add_permits(1);
    desk.wait(FRAME).await;
    assert_eq!(desk.kept.text(Mode::Day), "off");
}

/// The change is stored, its answer is lost, and it knows nothing of the place that has become new. The place is still new after
/// the read and is stored again without waiting for the stop, also with the filter off: only the page says nothing then.
#[tokio::test(start_paused = true)]
async fn a_new_place_is_kept_over_a_reread_whatever_the_filter_is() {
    for filter in [FilterSwitch::On, FilterSwitch::Off] {
        let mut mask = learned();
        let areas = |mask: &MotionMask, number| {
            Areas::Some(MaskAreas {
                bytes: mask.areas().to_bytes(),
                revision: AreasRevision::new(number),
            })
        };
        let mut first = stored_mask(mask.to_bytes());
        first.areas = areas(&mask, 1);
        let new = mask.new_cells(Mode::Day);
        assert!(!new.is_empty() && mask.see(Mode::Day, &new));
        mask.edit_areas(&edit_of(&[], filter));
        let mut second = stored_mask(mask.to_bytes());
        second.areas = areas(&mask, 2);
        let store = FakeStore::new(vec![Ok(first), Ok(second)], vec![]);
        let mut desk = Desk::ready(&store).await;
        let failure = StoreError::Unfinished;
        store.area_failures.lock().unwrap().push_back(failure);
        let (asked, _caller) = desk.asks(&[], filter);
        desk.kept.begin(asked);
        desk.wait(FRAME).await;
        assert_eq!(desk.kept.usable().areas().filter(), filter);
        assert_eq!(desk.kept.mask().new_cells(Mode::Day), new);
        let view = desk.kept.view(None, None).unwrap();
        let is_told = view.learned_by_day.iter().any(|area| area.is_new);
        assert_eq!(is_told, filter == FilterSwitch::On);
        desk.slot(false).await;
        assert_eq!(
            *store.areas.lock().unwrap(),
            [desk.kept.mask().areas().clone()]
        );
    }
}

const LOST: &[&str] = &[
    "WARN",
    "camera=cam-a ",
    "what was learned since the last save is lost",
];

/// A change has no answer and the service stops: something learned is lost only if a slot has ended since the last save.
#[tokio::test(start_paused = true)]
async fn a_stop_after_a_change_without_an_answer_tells_what_is_lost() {
    for (has_learned, is_read_again) in [(false, false), (true, false), (false, true), (true, true)]
    {
        let log = ThreadLog::start();
        let store = FakeStore::new(vec![Ok(nothing()), Err(in_use())], vec![]);
        let failure = StoreError::Unfinished;
        store.area_failures.lock().unwrap().push_back(failure);
        let mut desk = Desk::ready(&store).await;
        if has_learned {
            desk.show(false);
        }
        let (asked, _caller) = desk.asks(&[], FilterSwitch::Off);
        desk.kept.begin(asked);
        if is_read_again {
            desk.wait(FRAME).await;
            assert_eq!(desk.kept.text(Mode::Day), "loading");
        }
        desk.kept.finish(soon()).await;
        assert_eq!(store.saved().len(), 0);
        let lines = log.matching(LOST).len();
        assert_eq!(lines, usize::from(has_learned), "{is_read_again}");
    }
    // The last save is still on its way, and nobody waits for it.
    let log = ThreadLog::start();
    let store = FakeStore::new(vec![Ok(nothing()), Err(in_use())], vec![]).shut();
    let failure = StoreError::Unfinished;
    store.area_failures.lock().unwrap().push_back(failure);
    let mut desk = Desk::ready(&store).await;
    desk.show(true);
    let (asked, _caller) = desk.asks(&[], FilterSwitch::Off);
    desk.kept.begin(asked);
    desk.wait(FRAME).await;
    assert_eq!(desk.kept.text(Mode::Day), "loading");
    desk.kept.finish(soon()).await;
    assert_eq!(log.matching(LOST).len(), 1);
    // Before the first read is over nothing is known, so nothing is lost.
    let log = ThreadLog::start();
    let store = FakeStore::new(vec![Err(in_use())], vec![]);
    let mut desk = Desk::ready(&store).await;
    desk.show(true);
    desk.kept.finish(soon()).await;
    assert_eq!(log.matching(LOST).len(), 0);
}

/// The store hangs until the stop has no time left. The change may still be stored after that, and this line is all there is.
#[tokio::test(start_paused = true)]
async fn a_stop_that_gives_up_a_change_says_what_it_was() {
    for is_late in [false, true] {
        let log = ThreadLog::start();
        let store = slow_areas();
        let mut desk = Desk::ready(&store).await;
        let marks = [
            (AreaMark::Added, area(0, 0, 3, 1)),
            (AreaMark::Removed, area(5, 5, 2, 1)),
            (LOCKED, area(9, 9, 1, 1)),
        ];
        let (asked, _caller) = desk.asks(&marks, FilterSwitch::Off);
        desk.kept.begin(asked);
        if is_late {
            desk.wait(LIMIT + FRAME).await;
        }
        desk.kept.finish(soon()).await;
        let line = [
            "WARN",
            "no answer of the store",
            "camera=cam-a ",
            "by=\"user 7\"",
            "added=3 ",
            "removed=2 ",
            "locked=1 ",
            "filter=false",
        ];
        assert_eq!(log.matching(&line).len(), 1, "{is_late}: {}", log.text());
        assert_eq!(
            log.matching(&["a change of the areas did not end"]).len(),
            1
        );
        assert_eq!(log.matching(CHANGED).len(), 0);
    }
}

/// If the change is stored after all and nobody can say so any more, this line is all there is.
#[tokio::test(start_paused = true)]
async fn the_warning_of_a_change_without_an_answer_says_what_it_was() {
    let log = ThreadLog::start();
    let store = FakeStore::new(vec![], vec![]);
    let failure = StoreError::Unfinished;
    store.area_failures.lock().unwrap().push_back(failure);
    let mut desk = Desk::ready(&store).await;
    let marks = [
        (AreaMark::Added, area(0, 0, 3, 1)),
        (AreaMark::Removed, area(5, 5, 2, 1)),
        (LOCKED, area(9, 9, 1, 1)),
    ];
    let (asked, _caller) = desk.asks(&marks, FilterSwitch::Off);
    desk.kept.begin(asked);
    desk.wait(FRAME).await;
    let line = [
        "WARN",
        "no answer of the store",
        "camera=cam-a ",
        "by=\"user 7\"",
        "added=3 ",
        "removed=2 ",
        "locked=1 ",
        "filter=false",
    ];
    assert_eq!(log.matching(&line).len(), 1, "{}", log.text());
}

/// A bug in the store: nobody knows what is stored, and the log says what it was.
#[tokio::test(start_paused = true)]
async fn a_change_that_breaks_off_is_read_again() {
    let log = ThreadLog::start();
    let store = FakeStore::new(vec![], vec![]);
    store.areas_gate.close(); // its write panics
    let mut desk = Desk::ready(&store).await;
    let (asked, caller) = desk.asks(&[(LOCKED, area(9, 9, 1, 1))], FilterSwitch::Off);
    desk.kept.begin(asked);
    let answer = tokio::spawn(caller.answer(LIMIT));
    desk.wait(FRAME).await;
    assert_eq!(answer.await.unwrap(), Err(MaskError::NotKnownYet));
    assert_eq!(*store.calls.lock().unwrap(), [Call::Load, Call::Load]);
    let failed = ["ERROR", "camera=cam-a ", "is_panic=true"];
    assert_eq!(log.matching(&failed).len(), 1);
    let change = ["WARN", "by=\"user 7\"", "locked=1 ", "filter=false"];
    assert_eq!(log.matching(&change).len(), 1, "{}", log.text());
}

/// The task of the camera is gone, but what the user did is stored and has its line.
#[tokio::test(start_paused = true)]
async fn a_change_outlives_the_task_of_the_camera() {
    let log = ThreadLog::start();
    let store = slow_areas();
    let mut desk = Desk::ready(&store).await;
    let (asked, caller) = desk.asks(&[], FilterSwitch::Off);
    desk.kept.begin(asked);
    drop(desk);
    assert_eq!(caller.answer(LIMIT).await, Err(MaskError::NotKnownYet));
    store.areas_gate.add_permits(1);
    tokio::time::sleep(FRAME).await;
    assert_eq!(store.areas.lock().unwrap().len(), 1);
    assert_eq!(log.matching(CHANGED).len(), 1);
}

/// One that waited in vain is dropped: nothing changes after "unavailable".
#[tokio::test(start_paused = true)]
async fn a_change_that_has_not_begun_in_time_never_does() {
    for is_gone in [true, false] {
        let store = FakeStore::new(vec![], vec![]);
        let mut desk = Desk::ready(&store).await;
        let (asked, caller) = desk.asks(&[], FilterSwitch::Off);
        if is_gone {
            drop(caller);
        } else {
            let begin = Instant::now();
            assert_eq!(caller.answer(LIMIT).await, Err(MaskError::Unavailable));
            assert_eq!(begin.elapsed(), Duration::from_secs(5));
        }
        desk.kept.begin(asked);
        assert!(desk.kept.is_free());
        desk.wait(FRAME).await;
        assert_eq!(store.areas.lock().unwrap().len(), 0);
        assert_eq!(desk.kept.usable().areas().filter(), FilterSwitch::On);
    }
}

/// What each failure of the store means for the caller, and whether the areas have to be read again.
#[tokio::test(start_paused = true)]
async fn each_failure_of_the_store_has_its_answer() {
    let index = |error| StoreError::Index(error);
    let current = AreasRevision::new(3);
    for (failure, answer, loads) in [
        (StoreError::OtherView, MaskError::OtherView, 1),
        (StoreError::InUse, MaskError::Unavailable, 1),
        (
            index(IndexError::Busy { op: "x" }),
            MaskError::Unavailable,
            1,
        ),
        (StoreError::Unfinished, MaskError::NotKnownYet, 2),
        (
            index(IndexError::CommitFailed {
                op: "x",
                code: None,
            }),
            MaskError::NotKnownYet,
            2,
        ),
        (
            index(IndexError::OutdatedAreas { current }),
            MaskError::Outdated,
            2,
        ),
        (
            index(IndexError::CorruptMaskRow { field: "x" }),
            MaskError::AreasUnreadable,
            2,
        ),
    ] {
        let log = ThreadLog::start();
        // What was learned is read once only: in memory it is newer than in the store.
        let older = Ok(stored_mask(learned().to_bytes()));
        let store = FakeStore::new(vec![Ok(nothing()), older], vec![]);
        store.area_failures.lock().unwrap().push_back(failure);
        let mut desk = Desk::ready(&store).await;
        let (asked, caller) = desk.asks(&[(LOCKED, area(1, 1, 2, 2))], FilterSwitch::Off);
        desk.kept.begin(asked);
        let done = desk.kept.job().await;
        let ended = desk.kept.take(done).unwrap();
        ended.tell(|| panic!("there is nothing to look at"));
        assert_eq!(caller.answer(LIMIT).await, Err(answer));
        let is_loading = desk.kept.view(None, None).unwrap().state == MaskState::Loading;
        assert_eq!(
            is_loading,
            loads == 2,
            "{answer:?}: nothing is filtered at once"
        );
        desk.wait(FRAME).await;
        let calls = store.calls.lock().unwrap().clone();
        assert_eq!(calls, vec![Call::Load; loads], "{answer:?}");
        assert!(desk.locked().is_empty());
        assert!(desk.kept.mask().learned(Mode::Day).is_empty());
        assert_eq!(log.matching(CHANGED).len(), 0);
        assert_eq!(log.matching(&["WARN", "by=\"user 7\""]).len(), 1);
        // The next one works.
        let (asked, _caller) = desk.asks(&[(LOCKED, area(1, 1, 2, 2))], FilterSwitch::Off);
        desk.kept.begin(asked);
        desk.wait(FRAME).await;
        assert!(desk.locked() == area(1, 1, 2, 2), "{answer:?}");
    }
}

/// A save with older areas waits for its turn while a user changes them: the change is not lost, and what the slot noted
/// is stored after it.
#[tokio::test(start_paused = true)]
async fn a_save_that_an_edit_has_overtaken_never_replaces_it() {
    let store = FakeStore::new(vec![Ok(stored_mask(almost_learned().to_bytes()))], vec![]);
    let has_events = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&has_events);
    let mut desk = Desk::with(&store, move || seen.load(Ordering::SeqCst)).await;
    desk.wait(FRAME).await;
    has_events.store(true, Ordering::SeqCst);
    desk.show(true); // the plant is learned now, and new
    desk.wait(FRAME).await;
    assert_eq!(
        store.areas.lock().unwrap().len(),
        0,
        "it waits for the events"
    );
    let (asked, _caller) = desk.asks(&[(LOCKED, area(1, 1, 2, 2))], FilterSwitch::On);
    desk.kept.begin(asked);
    desk.wait(FRAME).await;
    assert_eq!(
        store.areas.lock().unwrap().len(),
        1,
        "an edit does not wait for them"
    );
    has_events.store(false, Ordering::SeqCst);
    desk.wait(FRAME * 5).await;
    let stored = store.areas.lock().unwrap().clone();
    assert_eq!(stored.len(), 1, "the save has left them out");
    assert_eq!(&stored[0], desk.kept.mask().areas());
    // What was learned is saved again at once, and not at the next slot.
    assert_eq!(store.saved().len(), 2);
}

/// The areas of a slot that were not saved are saved with the next one, and always before what was learned.
#[tokio::test(start_paused = true)]
async fn areas_that_were_not_saved_are_saved_with_the_next_slot() {
    let store = FakeStore::new(vec![Ok(stored_mask(almost_learned().to_bytes()))], vec![]);
    store.area_failures.lock().unwrap().push_back(in_use());
    let mut desk = Desk::ready(&store).await;
    desk.slot(true).await;
    assert_eq!(store.areas.lock().unwrap().len(), 0);
    assert_eq!(store.saved().len(), 0, "not without its marks");
    desk.slot(false).await;
    assert_eq!(store.areas.lock().unwrap()[0], *desk.kept.mask().areas());
    assert_eq!(store.saved().len(), 1);
    desk.slot(true).await;
    assert_eq!(store.areas.lock().unwrap().len(), 1, "nothing new to store");
}

/// The areas have to be read again, and the service stops before that: what is learned is not saved without them.
#[tokio::test(start_paused = true)]
async fn a_stop_while_the_areas_are_not_known_saves_nothing() {
    let log = ThreadLog::start();
    let store = slow_areas();
    let failure = StoreError::Unfinished;
    store.area_failures.lock().unwrap().push_back(failure);
    store.gate.forget_permits(1_000_000);
    store.areas_gate.add_permits(1);
    let mut desk = Desk::ready(&store).await;
    desk.show(true); // its save hangs
    desk.wait(FRAME).await;
    desk.show(true);
    let (asked, _caller) = desk.asks(&[], FilterSwitch::Off);
    desk.kept.begin(asked);
    store.gate.add_permits(9);
    desk.kept.finish(soon()).await;
    assert_eq!(store.saved().len(), 1);
    assert_eq!(log.matching(LOST).len(), 1);

    // The save on its way is the one that has no answer.
    let store = slow_areas();
    let failure = StoreError::Unfinished;
    store.area_failures.lock().unwrap().push_back(failure);
    let known = stored_mask(almost_learned().to_bytes());
    store.loads.lock().unwrap().push_back(Ok(known));
    let mut desk = Desk::ready(&store).await;
    desk.show(true);
    desk.wait(FRAME).await;
    desk.show(true);
    store.areas_gate.add_permits(9);
    desk.kept.finish(soon()).await;
    assert_eq!(store.saved().len(), 0);
    assert_eq!(log.matching(LOST).len(), 2);
}

/// The stored areas name a new place that the camera does not know, because what it learned is lost.
#[tokio::test(start_paused = true)]
async fn areas_that_do_not_fit_what_was_learned_are_put_right_in_the_store() {
    let mut mask = almost_learned();
    watch(SLOTS - 1..SLOTS, &plant(20), |report| {
        let _ = mask.observe(&report.report());
    });
    assert!(!mask.new_cells(Mode::Day).is_empty());
    let areas = MaskAreas {
        bytes: mask.areas().to_bytes(),
        revision: AreasRevision::new(3),
    };
    let found = Stored {
        learned: Ok(None),
        areas: Areas::Some(areas),
    };
    let store = FakeStore::new(vec![Ok(found)], vec![]);
    let desk = Desk::ready(&store).await;
    desk.kept.finish(soon()).await;
    assert_eq!(*store.areas.lock().unwrap(), [UserAreas::default()]);
}

/// A slot ends while an edit is written. What it noted is stored too, at once.
#[tokio::test(start_paused = true)]
async fn what_a_slot_notes_during_an_edit_is_stored_after_it() {
    let store = slow_areas();
    store
        .loads
        .lock()
        .unwrap()
        .push_back(Ok(stored_mask(almost_learned().to_bytes())));
    let mut desk = Desk::ready(&store).await;
    let (asked, _caller) = desk.asks(&[(LOCKED, area(1, 1, 2, 2))], FilterSwitch::On);
    desk.kept.begin(asked);
    desk.wait(FRAME).await;
    desk.show(true);
    store.areas_gate.add_permits(9);
    desk.wait(FRAME * 5).await;
    let stored = store.areas.lock().unwrap().clone();
    assert_eq!(stored.last(), Some(desk.kept.mask().areas()));
    assert!(!desk.kept.mask().new_cells(Mode::Day).is_empty());
    assert_eq!(desk.locked(), area(1, 1, 2, 2));
}

/// The service stops while a change is written: it is waited for, and the last save has it.
#[tokio::test(start_paused = true)]
async fn a_stop_waits_for_the_change_on_its_way() {
    let store = slow_areas();
    let mut desk = Desk::ready(&store).await;
    let removed = [(AreaMark::Removed, area(1, 1, 2, 2))];
    let (asked, _caller) = desk.asks(&removed, FilterSwitch::On);
    desk.kept.begin(asked);
    let stop = tokio::spawn(desk.kept.finish(soon()));
    tokio::time::sleep(FRAME).await;
    assert!(!stop.is_finished());
    store.areas_gate.add_permits(9);
    stop.await.unwrap();
    assert_eq!(store.areas.lock().unwrap().len(), 1);
    assert_eq!(store.saved().len(), 1);
    // A store that hangs does not hold it for ever.
    let log = ThreadLog::start();
    let store = slow_areas();
    let mut desk = Desk::ready(&store).await;
    let (asked, _caller) = desk.asks(&removed, FilterSwitch::On);
    desk.kept.begin(asked);
    let begin = Instant::now();
    desk.kept.finish(soon()).await;
    assert_eq!(begin.elapsed(), Duration::from_secs(10));
    assert_eq!(
        log.matching(&["WARN", "a change of the areas did not end"])
            .len(),
        1
    );
}

/// The task of the camera answers nobody: so many requests wait, for 5 s, and the others are refused at once.
#[tokio::test(start_paused = true)]
async fn only_so_many_requests_wait_for_a_task_that_hangs() {
    let store = FakeStore::new(vec![], vec![]);
    let desk = Desk::ready(&store).await;
    let home = Some((desk.masks.clone(), registration().await));
    let (door, _requests) = port::Desk::new(home);
    let desks = std::iter::once((cam("cam-a"), door)).collect();
    let port = MaskPort::new(Arc::new(desks), desk.masks.clone(), |_| {
        VerdictCounts::default()
    });
    let begin = Instant::now();
    let mut waiting = JoinSet::new();
    for n in 0..40 {
        let port = port.clone();
        waiting.spawn(async move {
            use wardenlens_core::motion::MotionMasks as _;
            let answer = if n % 2 == 0 {
                port.view(&cam("cam-a")).await
            } else {
                let edit = MaskEdit {
                    revision: String::new(),
                    areas: edit_of(&[], FilterSwitch::On),
                    by: String::new(),
                };
                port.edit(&cam("cam-a"), edit).await
            };
            assert_eq!(answer, Err(MaskError::Unavailable));
            begin.elapsed()
        });
    }
    let times = waiting.join_all().await;
    let waited = times.iter().filter(|time| **time == LIMIT).count();
    assert_eq!(waited, 16 + 4);
    assert!(times.iter().all(|time| *time == LIMIT || time.is_zero()));
}

/// Before the task of the camera knows what is stored, also with a revision that would be right.
#[tokio::test(start_paused = true)]
async fn no_change_begins_before_the_stored_state_is_known() {
    let store = FakeStore::new(vec![Err(in_use())], vec![]);
    let mut desk = Desk::new(&store).await;
    let (asked, caller) = Asked::new(MaskEdit {
        revision: String::new(),
        areas: edit_of(&[], FilterSwitch::Off),
        by: String::new(),
    });
    desk.kept.begin(asked);
    assert_eq!(caller.answer(LIMIT).await, Err(MaskError::Loading));
    assert_eq!(store.areas.lock().unwrap().len(), 0);
}
