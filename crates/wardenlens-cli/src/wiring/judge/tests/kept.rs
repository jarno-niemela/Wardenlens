//! When a mask is read and saved, with a store made by hand. A slot is given as its reports at once; then 5 minutes pass.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use wardenlens_core::motion::UserAreas;
use wardenlens_index::{AreasRevision, IndexError, MaskAreas};

use super::super::kept::{Done, LAST_START};
use super::super::store::{Answer, Areas, LONGEST_TURN, Place, StoreError, Stored, stored};
use super::*;

mod adversary_827;
mod adversary_920;
mod adversary_920_r2;
mod edits_920;

const SLOT: Duration = Duration::from_mins(5);

/// What the store did, in order. `Began` and `Ended` belong to a save.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Call {
    Load,
    Began(Vec<u8>),
    Ended,
}

/// Answers from the scripts, then with success; a save waits for a permit of `gate`.
struct FakeStore {
    calls: Mutex<Vec<Call>>,
    loads: Mutex<VecDeque<Result<Stored, StoreError>>>,
    saves: Mutex<VecDeque<StoreError>>,
    gate: Arc<Semaphore>,
    /// The areas that were stored, and how the next writes of them fail. They wait for `areas_gate`.
    areas: Mutex<Vec<UserAreas>>,
    area_failures: Mutex<VecDeque<StoreError>>,
    areas_gate: Arc<Semaphore>,
}

type Fake = Arc<FakeStore>;

impl FakeStore {
    fn new(loads: Vec<Result<Stored, StoreError>>, saves: Vec<StoreError>) -> Fake {
        Arc::new(Self {
            calls: Mutex::default(),
            loads: Mutex::new(loads.into()),
            saves: Mutex::new(saves.into()),
            gate: Arc::new(Semaphore::new(1_000_000)),
            areas: Mutex::default(),
            area_failures: Mutex::default(),
            areas_gate: Arc::new(Semaphore::new(1_000_000)),
        })
    }

    /// Saves hang until the gate gets permits.
    fn shut(self: Fake) -> Fake {
        self.gate.forget_permits(1_000_000);
        self
    }

    /// The saves that began.
    fn saved(&self) -> Vec<Vec<u8>> {
        let calls = self.calls.lock().unwrap();
        let of = |call: &Call| match call {
            Call::Began(bytes) => Some(bytes.clone()),
            _ => None,
        };
        calls.iter().filter_map(of).collect()
    }
}

impl MaskStore for Fake {
    fn load(&self, _of: &Registration) -> Answer<Stored> {
        self.calls.lock().unwrap().push(Call::Load);
        let answer = self.loads.lock().unwrap().pop_front();
        Box::pin(async move { answer.unwrap_or(Ok(nothing())) })
    }

    fn save(&self, _of: &Registration, learned: Vec<u8>) -> Answer<()> {
        let store = Arc::clone(self);
        Box::pin(async move {
            store.calls.lock().unwrap().push(Call::Began(learned));
            store.gate.acquire().await.unwrap().forget();
            store.calls.lock().unwrap().push(Call::Ended);
            let failure = store.saves.lock().unwrap().pop_front();
            failure.map_or(Ok(()), Err)
        })
    }

    fn save_areas(
        &self,
        _of: &Registration,
        expected: AreasRevision,
        areas: Vec<u8>,
    ) -> Answer<AreasRevision> {
        let store = Arc::clone(self);
        Box::pin(async move {
            store.areas_gate.acquire().await.unwrap().forget();
            if let Some(failure) = store.area_failures.lock().unwrap().pop_front() {
                return Err(failure);
            }
            let areas = UserAreas::from_bytes(&areas).unwrap();
            store.areas.lock().unwrap().push(areas);
            Ok(AreasRevision::new(expected.get() + 1))
        })
    }

    fn is_registered(&self, _of: &Registration) -> Answer<bool> {
        Box::pin(async { Ok(true) })
    }

    fn has_camera(&self, _id: &CameraId) -> Answer<bool> {
        Box::pin(async { Ok(true) })
    }
}

fn nothing() -> Stored {
    Stored {
        learned: Ok(None),
        areas: Areas::None,
    }
}

fn stored_mask(bytes: impl Into<Vec<u8>>) -> Stored {
    Stored {
        learned: Ok(Some(bytes.into())),
        areas: Areas::None,
    }
}

fn in_use() -> StoreError {
    StoreError::InUse
}

/// Any one: the fake store does not look at it.
async fn registration() -> Registration {
    static REGISTRATION: OnceLock<Registration> = OnceLock::new();
    if let Some(of) = REGISTRATION.get() {
        return of.clone();
    }
    let of = Base::new().registration("cam-a").await;
    REGISTRATION.get_or_init(|| of).clone()
}

/// The keeper of one camera, and what moves before it.
struct Desk {
    kept: Kept,
    film: Film,
    masks: Masks,
}

impl Desk {
    async fn with(store: &Fake, has_events: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        let masks = Masks::of(Arc::new(Arc::clone(store)), has_events, &CancelToken::new());
        Self::of(masks).await
    }

    async fn new(store: &Fake) -> Self {
        Self::with(store, || false).await
    }

    async fn of(masks: Masks) -> Self {
        let home = Some((masks.clone(), registration().await));
        Self {
            kept: Kept::new(cam("cam-a"), MotionMask::new(), home),
            film: Film::default(),
            masks,
        }
    }

    /// As the judge does it, for this long.
    async fn wait(&mut self, time: Duration) {
        let end = Instant::now() + time;
        while let Ok(done) = tokio::time::timeout_at(end, self.kept.job()).await {
            self.kept.take(done);
        }
    }

    /// The reports of a slot, without a pause.
    fn show(&mut self, is_windy: bool) {
        let (gust, still) = (plant(20), Shot::new());
        for frame in 0..1500 {
            let shot = gust.get(frame % 150).filter(|_| is_windy);
            let report = self.film.report(Some(shot.unwrap_or(&still)));
            let _ = self.kept.observe(&report.report());
        }
    }

    async fn slot(&mut self, is_windy: bool) {
        self.show(is_windy);
        self.wait(SLOT).await;
    }
}

/// The judge of one camera that has ended with something to save, and the number of saves.
pub(in crate::wiring) async fn unsaved() -> (Service, impl Fn() -> usize) {
    let store = FakeStore::new(vec![], vec![]);
    let mut desk = Desk::new(&store).await;
    desk.wait(FRAME).await;
    desk.slot(false).await;
    let kept = desk.kept;
    let task = tokio::spawn(async { Some(kept) });
    let service = Service {
        tasks: vec![(cam("cam-a"), task)],
        ..Service::default()
    };
    (service, move || store.saved().len())
}

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(10)
}

/// After every slot with motion and at the end of every hour, and each time with what is known then.
#[tokio::test(start_paused = true)]
async fn it_is_saved_once_per_slot_when_there_is_something_new() {
    let store = FakeStore::new(vec![], vec![]);
    let mut desk = Desk::new(&store).await;
    desk.wait(FRAME).await;
    let mut expected = Vec::new();
    for slot in 1..=26 {
        let is_windy = matches!(slot, 3 | 4 | 15);
        desk.slot(is_windy).await;
        if is_windy || slot % 12 == 0 {
            expected.push(desk.kept.mask().to_bytes());
        }
        assert!(store.saved() == expected, "slot {slot}");
    }
    assert_eq!(expected.len(), 5);
}

/// A failed save is tried again after the next slot, however quiet that is, and then no more.
#[tokio::test(start_paused = true)]
async fn a_failed_save_is_tried_again_once_per_slot() {
    let store = FakeStore::new(vec![], vec![in_use(), in_use()]);
    let mut desk = Desk::new(&store).await;
    desk.wait(FRAME).await;
    for (is_windy, saves) in [(true, 1), (false, 2), (false, 3), (false, 3), (false, 3)] {
        desk.slot(is_windy).await;
        assert_eq!(store.saved().len(), saves);
    }
}

#[tokio::test(start_paused = true)]
async fn a_store_that_never_works_is_one_warning_an_hour() {
    let log = ThreadLog::start();
    let failures = (0..100).map(|_| in_use()).collect();
    let store = FakeStore::new(vec![], failures);
    let mut desk = Desk::new(&store).await;
    desk.wait(FRAME).await;
    for _ in 0..36 {
        desk.slot(true).await;
    }
    assert_eq!(store.saved().len(), 36);
    let lines = log.matching(&["WARN", "camera=cam-a ", "in use for too long", "not saved"]);
    assert_eq!(lines.len(), 3, "{}", log.text());
    // The sentence is the message of the line, as everywhere.
    let message =
        ": what is learned was not saved; it is kept in memory and tried again in 5 minutes";
    assert_eq!(log.matching(&["WARN", message]).len(), 3, "{}", log.text());
    // What is in memory is not touched by all this.
    let mut other = Desk::new(&FakeStore::new(vec![], vec![])).await;
    other.wait(FRAME).await;
    for _ in 0..36 {
        other.slot(true).await;
    }
    assert!(desk.kept.mask().to_bytes() == other.kept.mask().to_bytes());
}

#[tokio::test(start_paused = true)]
async fn a_camera_that_shows_another_view_is_not_saved_any_more() {
    let log = ThreadLog::start();
    let store = FakeStore::new(vec![], vec![StoreError::OtherView]);
    let mut desk = Desk::new(&store).await;
    desk.wait(FRAME).await;
    for _ in 0..15 {
        desk.slot(true).await;
    }
    desk.kept.finish(soon()).await;
    assert_eq!(store.saved().len(), 1);
    assert_eq!(log.matching(&["WARN", "no longer saved"]).len(), 1);
    assert_eq!(log.matching(&["WARN"]).len(), 1, "{}", log.text());
}

/// Until the stored mask is known it is neither replaced nor is anything filtered, also not at a stop.
#[tokio::test(start_paused = true)]
async fn a_mask_that_cannot_be_read_yet_is_never_replaced() {
    let log = ThreadLog::start();
    let known = learned().to_bytes();
    // After 0, 1, 3, 7, ... 255 s, then every 5 minutes.
    let mut loads: Vec<_> = (0..12).map(|_| Err(in_use())).collect();
    loads.push(Ok(stored_mask(known.clone())));
    let store = FakeStore::new(loads, vec![]);
    let mut desk = Desk::new(&store).await;
    for slot in 0..4 {
        desk.slot(true).await;
        assert_eq!(desk.kept.text(Mode::Day), "loading", "{slot}");
        assert!(desk.kept.usable().area(Mode::Day).is_empty());
    }
    assert_eq!(store.saved().len(), 0);
    desk.wait(SLOT * 2).await;
    assert_eq!(desk.kept.text(Mode::Day), "active");
    assert!(desk.kept.usable().to_bytes() == known);
    assert_eq!(log.matching(&["WARN"]).len(), 1, "{}", log.text());
    assert_eq!(
        log.matching(&["INFO", "read at last", "failures=12 "])
            .len(),
        1
    );
    // What was learned before that is given up, so there is nothing to save.
    desk.kept.finish(soon()).await;
    assert_eq!(store.saved().len(), 0);

    let store = FakeStore::new((0..99).map(|_| Err(in_use())).collect(), vec![]);
    let mut desk = Desk::new(&store).await;
    desk.slot(true).await;
    desk.kept.finish(soon()).await;
    assert_eq!(store.saved().len(), 0);
}

/// Also when the camera has learned enough in memory meanwhile: what is locked is not known.
#[tokio::test(start_paused = true)]
async fn while_the_stored_state_is_not_known_or_of_another_view_nothing_is_filtered() {
    for (failure, text) in [(in_use(), "loading"), (StoreError::OtherView, "not_used")] {
        let store = FakeStore::new(vec![Err(failure)], vec![]);
        let mut desk = Desk::new(&store).await;
        // As if it had learned that since the start.
        let home = Some((desk.masks.clone(), registration().await));
        desk.kept = Kept::new(cam("cam-a"), learned(), home);
        desk.wait(FRAME).await;
        assert_eq!(desk.kept.text(Mode::Day), text);
        assert!(!desk.kept.mask().area(Mode::Day).is_empty());
        assert!(desk.kept.usable().area(Mode::Day).is_empty());
        desk.show(true);
        desk.kept.finish(soon()).await;
        assert_eq!(store.saved().len(), 0, "{text}");
    }
}

/// Damage is told once. The camera learns again, and the next save replaces the value.
#[tokio::test(start_paused = true)]
async fn a_damaged_mask_is_told_once_and_replaced_by_the_next_save() {
    let good = learned().to_bytes();
    let (mut flipped, mut newer) = (good.clone(), good.clone());
    flipped[5000] ^= 1;
    newer[3] = 9;
    let row = IndexError::CorruptMaskRow { field: "learned" };
    let damage = stored(Err(row), Ok(None)).unwrap();
    for (what, damaged) in [
        ("wrong check sum", stored_mask(flipped)),
        ("unknown version 9", stored_mask(newer)),
        ("not a stored motion mask", stored_mask(*b"x")),
        ("learned", damage),
    ] {
        let log = ThreadLog::start();
        let store = FakeStore::new(vec![Ok(damaged)], vec![]);
        let mut desk = Desk::new(&store).await;
        desk.wait(FRAME).await;
        assert_eq!(desk.kept.text(Mode::Day), "learning", "{what}");
        desk.slot(true).await;
        desk.slot(true).await;
        let warnings = log.matching(&["WARN"]);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains(what), "{warnings:?}");
        assert!(warnings[0].contains("camera=cam-a "));
        assert!(MotionMask::from_bytes(&store.saved()[0]).is_ok());
    }
}

/// Some of them may be locked. What is learned is still kept for the day when they can be read.
#[tokio::test(start_paused = true)]
async fn with_areas_that_cannot_be_read_nothing_is_filtered_but_learning_goes_on() {
    let mask = || Ok(Some(learned().to_bytes()));
    let damage = |field| Err(IndexError::CorruptMaskRow { field });
    let nonsense = MaskAreas {
        bytes: b"areas".to_vec(),
        revision: AreasRevision::new(1),
    };
    for areas in [
        Ok(Some(nonsense)),
        damage("areas"),
        damage("areas_revision"),
    ] {
        let log = ThreadLog::start();
        let store = FakeStore::new(vec![Ok(stored(mask(), areas).unwrap())], vec![]);
        let mut desk = Desk::new(&store).await;
        desk.wait(FRAME).await;
        assert!(desk.kept.usable().area(Mode::Day).is_empty());
        assert_eq!(desk.kept.text(Mode::Day), "not_used");
        assert_eq!(log.matching(&["WARN", "drawn by hand"]).len(), 1);
        desk.slot(true).await;
        assert_eq!(store.saved(), [desk.kept.mask().to_bytes()]);
        assert!(!desk.kept.mask().area(Mode::Day).is_empty());
    }
}

/// Only damage is an answer. Everything else is tried again, or the camera is another one.
#[test]
fn an_error_of_the_index_is_no_empty_mask() {
    let busy = || IndexError::Busy { op: "test" };
    assert!(matches!(
        stored(Err(busy()), Ok(None)),
        Err(IndexError::Busy { .. })
    ));
    assert!(matches!(
        stored(Ok(None), Err(busy())),
        Err(IndexError::Busy { .. })
    ));
    let gone = StoreError::from(IndexError::CameraNotRegistered);
    assert!(matches!(gone, StoreError::OtherView));
    assert!(matches!(StoreError::from(busy()), StoreError::Index(_)));
    let from = |e| StoreError::from(e).to_string();
    let used = from(super::super::super::index::RequestError::Unavailable);
    let failed = from(super::super::super::index::RequestError::Failed);
    assert!(used.contains("in use") && failed.contains("did not finish"));
}

/// A read waits for its turn as long as a save, is told once, and then comes back. Meanwhile the others get the turn.
#[tokio::test(start_paused = true)]
async fn a_read_that_waits_for_the_events_gives_the_turn_back() {
    let log = ThreadLog::start();
    let has_events = Arc::new(AtomicBool::new(true));
    let store = FakeStore::new(vec![], vec![]);
    let seen = Arc::clone(&has_events);
    let mut desk = Desk::with(&store, move || seen.load(Ordering::SeqCst)).await;
    desk.wait(LONGEST_TURN.checked_sub(FRAME).unwrap()).await;
    assert_eq!(log.matching(&["WARN"]).len(), 0);
    desk.wait(FRAME * 2).await;
    let told = || log.matching(&["WARN", "could not be read", "events were waiting"]);
    assert_eq!(told().len(), 1, "{}", log.text());
    // It waits for its next try, so another camera has the turn at once.
    let masks = desk.masks.clone();
    has_events.store(false, Ordering::SeqCst);
    let of = registration().await;
    let begin = Instant::now();
    let place = Place::new((masks, of));
    place.save(None, vec![1]).await.unwrap();
    assert_eq!(begin.elapsed(), Duration::ZERO);
    has_events.store(true, Ordering::SeqCst);
    desk.wait(SLOT * 2).await;
    assert_eq!(desk.kept.text(Mode::Day), "loading");
    has_events.store(false, Ordering::SeqCst);
    desk.wait(SLOT * 2).await;
    assert_eq!(desk.kept.text(Mode::Day), "learning");
    assert_eq!(log.matching(&["WARN"]).len(), 1, "{}", log.text());
}

/// The events come first. A turn that does not come within a minute is left to the next slot.
#[tokio::test(start_paused = true)]
async fn a_save_waits_until_the_events_are_written() {
    let log = ThreadLog::start();
    let has_events = Arc::new(AtomicBool::new(false));
    let store = FakeStore::new(vec![], vec![]);
    let seen = Arc::clone(&has_events);
    let mut desk = Desk::with(&store, move || seen.load(Ordering::SeqCst)).await;
    desk.wait(FRAME).await;
    has_events.store(true, Ordering::SeqCst);
    desk.show(true);
    desk.wait(LONGEST_TURN.checked_sub(FRAME).unwrap()).await;
    assert_eq!(store.saved().len(), 0);
    has_events.store(false, Ordering::SeqCst);
    desk.wait(FRAME / 2).await;
    assert_eq!(store.saved().len(), 1);

    has_events.store(true, Ordering::SeqCst);
    desk.slot(true).await;
    assert_eq!(log.matching(&["WARN", "events were waiting"]).len(), 1);
    has_events.store(false, Ordering::SeqCst);
    desk.wait(SLOT).await;
    assert_eq!(store.saved().len(), 1, "only at the end of a slot");
    desk.slot(false).await;
    assert_eq!(store.saved().len(), 2);
}

/// All cameras start together, so their slots end together.
#[tokio::test(start_paused = true)]
async fn only_one_camera_saves_at_a_time() {
    let store = FakeStore::new(vec![], vec![]).shut();
    let mut first = Desk::new(&store).await;
    let mut second = Desk::of(first.masks.clone()).await;
    for desk in [&mut first, &mut second] {
        desk.wait(FRAME).await;
        desk.show(true);
    }
    tokio::time::sleep(FRAME).await;
    assert_eq!(store.saved().len(), 1);
    store.gate.add_permits(1);
    tokio::time::sleep(FRAME).await;
    assert_eq!(store.saved().len(), 2);
}

/// Only once, with everything up to the last slot, and only if there is something to save.
#[tokio::test(start_paused = true)]
async fn the_stop_saves_what_no_slot_has_saved() {
    for (slots, saves) in [
        (&[][..], 0),
        (&[false], 1),
        (&[true], 1),
        (&[true, false], 2),
    ] {
        let store = FakeStore::new(vec![], vec![]);
        let mut desk = Desk::new(&store).await;
        desk.wait(FRAME).await;
        for is_windy in slots {
            desk.slot(*is_windy).await;
        }
        let last = desk.kept.mask().to_bytes();
        desk.kept.finish(soon()).await;
        let saved = store.saved();
        assert_eq!(saved.len(), saves, "{slots:?}");
        assert!(saved.last().is_none_or(|saved| *saved == last));
    }
    // One that has just failed is tried once more.
    let store = FakeStore::new(vec![], vec![in_use()]);
    let mut desk = Desk::new(&store).await;
    desk.wait(FRAME).await;
    desk.slot(true).await;
    desk.kept.finish(soon()).await;
    assert_eq!(store.saved().len(), 2);
}

/// The write on its way cannot be called back, so the last one waits for it. It would replace the newer mask otherwise.
#[tokio::test(start_paused = true)]
async fn a_stop_during_a_save_ends_with_the_newest_mask() {
    let store = FakeStore::new(vec![], vec![]).shut();
    let mut desk = Desk::new(&store).await;
    desk.wait(FRAME).await;
    desk.slot(true).await;
    let older = desk.kept.mask().to_bytes();
    desk.slot(true).await;
    let newer = desk.kept.mask().to_bytes();
    assert!(store.saved() == [older.clone()], "one at a time");
    let stop = tokio::spawn(desk.kept.finish(soon()));
    tokio::time::sleep(FRAME).await;
    assert_eq!(store.saved().len(), 1);
    store.gate.add_permits(2);
    stop.await.unwrap();
    let calls = store.calls.lock().unwrap().clone();
    let expected = [
        Call::Load,
        Call::Began(older),
        Call::Ended,
        Call::Began(newer),
        Call::Ended,
    ];
    assert_eq!(calls, expected);
}

/// A store that hangs costs the stop no more than its deadline, and a save that could overrun it does not start.
#[tokio::test(start_paused = true)]
async fn a_store_that_hangs_does_not_hold_the_stop() {
    let ms = Duration::from_millis;
    for (is_on_its_way, left, took, saves, reason) in [
        (
            true,
            ms(10_000),
            ms(10_000),
            1,
            "a save did not end in time",
        ),
        (
            false,
            ms(10_000),
            ms(10_000),
            1,
            "the save did not end in time",
        ),
        (
            false,
            LAST_START,
            LAST_START,
            1,
            "the save did not end in time",
        ),
        (
            false,
            LAST_START.checked_sub(ms(1)).unwrap(),
            ms(0),
            0,
            "there was no time left",
        ),
    ] {
        let log = ThreadLog::start();
        let store = FakeStore::new(vec![], vec![]).shut();
        let mut desk = Desk::new(&store).await;
        desk.wait(FRAME).await;
        desk.slot(is_on_its_way).await;
        let begin = Instant::now();
        desk.kept.finish(begin + left).await;
        assert_eq!((begin.elapsed(), store.saved().len()), (took, saves));
        let lines = log.matching(&["WARN", reason, "is lost"]);
        assert_eq!(lines.len(), 1, "{}", log.text());
    }
}

/// A save that has not begun is given up at once when the service stops, and done after the events.
#[tokio::test(start_paused = true)]
async fn a_save_that_waits_for_the_events_does_not_hold_the_stop() {
    let store = FakeStore::new(vec![], vec![]);
    let has_events = Arc::new(AtomicBool::new(false));
    let (stop, seen) = (CancelToken::new(), Arc::clone(&has_events));
    let table: Arc<dyn MaskStore> = Arc::new(Arc::clone(&store));
    let masks = Masks::of(table, move || seen.load(Ordering::SeqCst), &stop);
    let mut desk = Desk::of(masks).await;
    desk.wait(FRAME).await;
    has_events.store(true, Ordering::SeqCst);
    desk.show(true);
    desk.wait(FRAME).await;
    assert_eq!(store.saved().len(), 0);
    stop.cancel();
    let begin = Instant::now();
    desk.kept.finish(soon()).await;
    assert_eq!((begin.elapsed(), store.saved().len()), (Duration::ZERO, 1));
}

/// A bug in a job ends the saving, since it is not known what is stored.
#[tokio::test(start_paused = true)]
async fn a_job_that_fails_ends_the_saving() {
    let log = ThreadLog::start();
    let store = FakeStore::new(vec![], vec![]);
    let mut desk = Desk::new(&store).await;
    desk.wait(FRAME).await;
    let failure = tokio::spawn(async { panic!("synthetic") });
    let failure: Result<Done, _> = failure.await.map(|()| Done::Loaded(None));
    desk.kept.take(failure);
    desk.slot(true).await;
    desk.kept.finish(soon()).await;
    assert_eq!(store.saved().len(), 0);
    assert_eq!(log.matching(&["ERROR", "is_panic=true"]).len(), 1);
}

/// The same for the read at the start: then nothing is filtered either, and the log says so.
#[tokio::test(start_paused = true)]
async fn a_read_that_fails_ends_the_filtering_too() {
    let log = ThreadLog::start();
    let store = FakeStore::new(vec![], vec![]);
    let mut desk = Desk::new(&store).await;
    // As if it had learned that since the start.
    let home = Some((desk.masks.clone(), registration().await));
    desk.kept = Kept::new(cam("cam-a"), learned(), home);
    let _ = desk.kept.job().await;
    let failure = tokio::spawn(async { panic!("synthetic") });
    let failure: Result<Done, _> = failure.await.map(|()| Done::Loaded(None));
    desk.kept.take(failure);
    desk.slot(true).await;
    assert_eq!(desk.kept.text(Mode::Day), "not_used");
    assert!(!desk.kept.mask().area(Mode::Day).is_empty());
    assert!(desk.kept.usable().area(Mode::Day).is_empty());
    desk.kept.finish(soon()).await;
    assert_eq!(store.saved().len(), 0);
    let told = ["ERROR", "is_panic=true", "nothing is filtered or saved"];
    assert_eq!(log.matching(&told).len(), 1, "{}", log.text());
}
