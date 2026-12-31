//! Attacks on what is kept over restarts: seeded runs against a plain model, and the real index at the worst moments.

use super::*;

struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % sides
    }
}

/// One value that outlives the services. A save commits when it gets a permit, unless it is to fail.
#[derive(Default)]
struct Disk {
    value: Mutex<Option<Vec<u8>>>,
    commits: Mutex<Vec<Vec<u8>>>,
    fails: AtomicBool,
    hangs: AtomicBool,
    unreadable: AtomicBool,
}

#[derive(Clone, Default)]
struct OnDisk(Arc<Disk>);

impl MaskStore for OnDisk {
    fn load(&self, _of: &Registration) -> Answer<Stored> {
        let drive = Arc::clone(&self.0);
        Box::pin(async move {
            if drive.unreadable.load(Ordering::SeqCst) {
                return Err(in_use());
            }
            let learned = drive.value.lock().unwrap().clone();
            Ok(learned.map_or_else(nothing, stored_mask))
        })
    }

    fn save(&self, _of: &Registration, learned: Vec<u8>) -> Answer<()> {
        let drive = Arc::clone(&self.0);
        Box::pin(async move {
            while drive.hangs.load(Ordering::SeqCst) {
                tokio::time::sleep(FRAME).await;
            }
            if drive.fails.load(Ordering::SeqCst) {
                return Err(in_use());
            }
            *drive.value.lock().unwrap() = Some(learned.clone());
            drive.commits.lock().unwrap().push(learned);
            Ok(())
        })
    }

    fn save_areas(
        &self,
        _of: &Registration,
        expected: AreasRevision,
        _areas: Vec<u8>,
    ) -> Answer<AreasRevision> {
        Box::pin(async move { Ok(AreasRevision::new(expected.get() + 1)) })
    }

    fn is_registered(&self, _of: &Registration) -> Answer<bool> {
        Box::pin(async { Ok(true) })
    }

    fn has_camera(&self, _id: &CameraId) -> Answer<bool> {
        Box::pin(async { Ok(true) })
    }
}

async fn desk_on(drive: &OnDisk) -> Desk {
    let masks = Masks::of(Arc::new(drive.clone()), || false, &CancelToken::new());
    Desk::of(masks).await
}

/// Restarts at slot ends change nothing, however many there are: the bytes are those of a service that never stopped.
#[tokio::test(start_paused = true)]
async fn many_clean_restarts_learn_the_same_as_none() {
    for seed in 1..=3 {
        let mut dice = Dice(seed);
        let (drive, through) = (OnDisk::default(), FakeStore::new(vec![], vec![]));
        let mut never_stops = Desk::new(&through).await;
        never_stops.wait(FRAME).await;
        let mut desk = desk_on(&drive).await;
        desk.wait(FRAME).await;
        let mut restarts = 0;
        for _ in 0..40 {
            let is_windy = dice.roll(2) == 0;
            desk.slot(is_windy).await;
            never_stops.slot(is_windy).await;
            for _ in 0..dice.roll(3) {
                restarts += 1;
                desk.kept.finish(soon()).await;
                desk = desk_on(&drive).await;
                desk.wait(FRAME).await;
            }
        }
        assert!(restarts > 10);
        desk.kept.finish(soon()).await;
        let last = drive.0.value.lock().unwrap().clone().unwrap();
        assert!(last == never_stops.kept.mask().to_bytes(), "seed {seed}");
    }
}

/// Stops, crashes, a store that fails, hangs or cannot be read, at any point: what is stored never goes back, it is always a
/// state that was learned, and nothing filters that is not read.
#[tokio::test(start_paused = true)]
async fn whatever_happens_the_stored_mask_never_goes_back() {
    let (mut hung_stops, mut crashes, mut unread, mut clean) = (0, 0, 0, 0);
    for seed in 1..=14 {
        let mut dice = Dice(seed * 77);
        let drive = OnDisk::default();
        *drive.0.value.lock().unwrap() = Some(learned().to_bytes());
        // Every state of the learning in order, a restart goes on from the one that is stored.
        let mut line = vec![learned().to_bytes()];
        let mut stored_at = 0;
        for _ in 0..5 {
            let d = &drive.0;
            d.unreadable.store(dice.roll(4) == 0, Ordering::SeqCst);
            d.hangs.store(false, Ordering::SeqCst);
            d.fails.store(false, Ordering::SeqCst);
            let is_read = !d.unreadable.load(Ordering::SeqCst);
            let mut desk = desk_on(&drive).await;
            assert!(desk.kept.usable().area(Mode::Day).is_empty());
            desk.wait(FRAME).await;
            line.truncate(stored_at + 1);
            if is_read {
                assert!(
                    desk.kept.mask().to_bytes() == line[stored_at],
                    "seed {seed}"
                );
                assert_eq!(desk.kept.text(Mode::Day), "active");
            }
            for _ in 0..=dice.roll(4) {
                d.hangs.store(dice.roll(4) == 0, Ordering::SeqCst);
                d.fails.store(dice.roll(4) == 0, Ordering::SeqCst);
                desk.show(dice.roll(3) > 0);
                if is_read {
                    line.push(desk.kept.mask().to_bytes());
                } else {
                    assert!(desk.kept.usable().area(Mode::Day).is_empty());
                }
                let pause = if dice.roll(2) == 0 { FRAME } else { SLOT };
                if is_read {
                    desk.wait(pause).await;
                }
            }
            let begin = Instant::now();
            let has_trouble = d.hangs.load(Ordering::SeqCst) || d.fails.load(Ordering::SeqCst);
            if dice.roll(3) == 0 {
                crashes += 1;
                drop(desk);
            } else {
                desk.kept.finish(soon()).await;
                hung_stops += usize::from(d.hangs.load(Ordering::SeqCst));
                assert!(begin.elapsed() <= Duration::from_secs(10));
                if is_read && !has_trouble {
                    clean += 1;
                    let value = d.value.lock().unwrap().clone().unwrap();
                    assert!(
                        value == *line.last().unwrap(),
                        "seed {seed}: a stop lost something"
                    );
                }
            }
            unread += usize::from(!is_read);
            // What still hung may end now, after the stop.
            d.hangs.store(false, Ordering::SeqCst);
            tokio::time::sleep(FRAME * 3).await;
            for commit in std::mem::take(&mut *d.commits.lock().unwrap()) {
                assert!(is_read, "seed {seed}: saved without having read");
                let from = line
                    .iter()
                    .skip(stored_at)
                    .position(|state| *state == commit);
                stored_at += from.expect("an older or unknown state was stored");
            }
        }
    }
    assert!(hung_stops > 3 && crashes > 10 && unread > 10 && clean > 10);
}

/// The save of another camera takes too long, and no event waits: the log must not blame the events (ERR-6).
#[tokio::test(start_paused = true)]
async fn a_turn_that_another_camera_holds_is_not_blamed_on_the_events() {
    let log = ThreadLog::start();
    let store = FakeStore::new(vec![], vec![]).shut();
    let mut first = Desk::new(&store).await;
    let mut second = Desk::of(first.masks.clone()).await;
    for desk in [&mut first, &mut second] {
        desk.wait(FRAME).await;
        desk.show(true);
        tokio::time::sleep(FRAME).await;
    }
    second.wait(SLOT).await;
    assert_eq!(log.matching(&["WARN", "was not saved"]).len(), 1);
    let blamed = log.matching(&["events were waiting"]);
    assert_eq!(blamed.len(), 0, "no event ever waited: {blamed:?}");
}

/// An import changes the camera while the save of the old view already waits for the index.
#[expect(clippy::await_holding_lock, reason = "the test keeps the index in use")]
#[tokio::test(start_paused = true)]
async fn a_view_that_changes_under_a_save_on_its_way_gets_nothing() {
    for ends in ["slot", "stop"] {
        let log = ThreadLog::start();
        let base = Base::new();
        let old = base.registration("cam-a").await;
        let masks = Masks::new(base.index.clone(), || false, &CancelToken::new());
        let home = Some((masks.clone(), old.clone()));
        let mut desk = Desk {
            kept: Kept::new(cam("cam-a"), MotionMask::new(), home),
            film: Film::default(),
            masks,
        };
        let done = desk.kept.job().await;
        desk.kept.take(done);
        let background = base.background.clone();
        let mut in_use = background.lock_background();
        desk.show(ends == "slot");
        let stop = if ends == "slot" {
            None
        } else {
            let kept =
                std::mem::replace(&mut desk.kept, Kept::new(cam("x"), MotionMask::new(), None));
            Some(tokio::spawn(kept.finish(soon())))
        };
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        // What `camera import` does from its own process, before the save gets the index.
        let _ = in_use.forget_view(&cam("cam-a")).unwrap();
        drop(in_use);
        if let Some(stop) = stop {
            stop.await.unwrap();
        } else {
            let done = desk.kept.job().await;
            desk.kept.take(done);
        }
        assert_eq!(
            log.matching(&["WARN", "shows another view"]).len(),
            1,
            "{}",
            log.text()
        );
        let new = base.registration("cam-a").await;
        assert_ne!(new, old);
        assert_eq!(base.stored(&new).await, None, "{ends}");
    }
}

/// The service stops while events wait and the mask is not read yet: it stops at once and leaves the mask alone.
#[tokio::test(start_paused = true)]
async fn a_stop_before_the_mask_is_read_is_immediate_and_writes_nothing() {
    let drive = OnDisk::default();
    *drive.0.value.lock().unwrap() = Some(learned().to_bytes());
    let masks = Masks::of(Arc::new(drive.clone()), || true, &CancelToken::new());
    let mut desk = Desk::of(masks).await;
    for _ in 0..3 {
        desk.slot(true).await;
    }
    assert_eq!(desk.kept.text(Mode::Day), "loading");
    let begin = Instant::now();
    desk.kept.finish(soon()).await;
    assert_eq!(begin.elapsed(), Duration::ZERO);
    tokio::time::sleep(SLOT).await;
    assert!(drive.0.commits.lock().unwrap().is_empty());
}
