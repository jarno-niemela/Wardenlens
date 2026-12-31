//! A service that ends and starts again on the same index, from the reports to the socket.

use super::super::store::{Answer, Stored};
use super::*;

/// The slot that [`almost_learned`] still needs.
fn last_slot() -> Vec<Shot> {
    let gust = plant(20);
    let shot = |frame: usize| gust.get(frame % 150).filter(|_| frame < 1200);
    (0..1500)
        .map(|frame| shot(frame).cloned().unwrap_or_default())
        .collect()
}

impl Base {
    pub(super) async fn save(&self, of: &Registration, mask: &MotionMask) {
        let (of, bytes) = (of.clone(), mask.to_bytes());
        let write = self.index.write(move |i| i.save_learned_mask(&of, &bytes));
        write.await.unwrap().unwrap();
    }

    /// `cam-a` starts with this registration. Nothing is known but what is stored.
    pub(super) async fn start(&self, of: Registration) -> World {
        let cameras = vec![("cam-a", MotionMask::new(), Some(of))];
        World::on(self.clone(), cameras, EnginePolicy::default(), None).await
    }
}

impl World {
    /// The verdicts of the first motion of the plant, `frames` after a warm-up.
    pub(super) async fn first_motion(&mut self, frames: usize) -> Vec<String> {
        for _ in 0..25 {
            self.show(0, None);
            tokio::time::sleep(FRAME).await;
        }
        self.play(&quiet(frames)).await;
        self.starts();
        self.play(&plant(10)).await;
        let told = self.told().await;
        told.into_iter().map(|(_, _, verdict, _)| verdict).collect()
    }
}

/// Learn, stop, start: the first usual motion after the warm-up is hidden, whatever the wall clock did meanwhile.
#[tokio::test(start_paused = true)]
async fn what_was_learned_filters_the_first_motion_after_a_restart() {
    let log = ThreadLog::start();
    let base = Base::new();
    let of = base.registration("cam-a").await;
    base.save(&of, &almost_learned()).await;
    let mut world = base.start(of.clone()).await;
    world.nothing(100).await;
    world.play(&last_slot()).await;
    assert_eq!(log.matching(&["usual motion was learned"]).len(), 1);
    world.stop().await;

    let year = 365 * 86_400_000;
    for (nth, step) in [0, -year, year].into_iter().enumerate() {
        let mut world = base.start(of.clone()).await;
        world.step.store(step, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(world.first_motion(20).await, ["pending", USUAL], "{step}");
        world.stop().await;
        let known = log.matching(&["INFO", "camera=cam-a ", "known at the start"]);
        assert_eq!(known.len(), nth + 2, "one line per start");
        let cells = learned().area(Mode::Day).len();
        let last = &known[nth + 1];
        assert!(last.contains(&format!(
            "is_stored=true day_cells={cells} infrared_cells=0 "
        )));
        assert!(last.contains("mask_by_day=\"active\" mask_in_infrared=\"learning\""));
    }
}

/// The background has to be known, and then the 3 s before the event.
#[tokio::test(start_paused = true)]
async fn a_stored_mask_hides_nothing_before_the_warm_up_is_over() {
    let base = Base::new();
    let of = base.registration("cam-a").await;
    base.save(&of, &learned()).await;
    for (frames, verdict) in [(0, "none"), (13, "none"), (14, USUAL)] {
        let mut world = base.start(of.clone()).await;
        let verdicts = world.first_motion(frames).await;
        assert_eq!(verdicts.last().unwrap(), verdict, "{frames}");
        world.stop().await;
    }
}

/// An import put another view under the id: before the start, or between the listing of the cameras and the read.
#[tokio::test(start_paused = true)]
async fn the_mask_of_another_view_hides_nothing_and_is_not_replaced() {
    let base = Base::new();
    let old = base.registration("cam-a").await;
    base.save(&old, &learned()).await;
    let forget = base.index.write(|i| i.forget_view(&cam("cam-a")).unwrap());
    forget.await.unwrap();
    let new = base.registration("cam-a").await;
    assert_ne!(old, new);
    for (of, lines) in [(new.clone(), 0), (old, 1)] {
        let log = ThreadLog::start();
        let mut world = base.start(of).await;
        let verdicts = world.first_motion(20).await;
        assert_eq!(verdicts.last().unwrap(), "real");
        assert!(!verdicts.iter().any(|v| v == USUAL), "{verdicts:?}");
        world.stop().await;
        assert_eq!(log.matching(&["WARN", "shows another view"]).len(), lines);
    }
    assert_eq!(base.stored(&new).await, None);
}

/// The import runs while the service learns: the old view never comes back.
#[tokio::test(start_paused = true)]
async fn a_view_that_changes_while_the_service_runs_gets_no_mask_of_the_old_one() {
    let log = ThreadLog::start();
    let base = Base::new();
    let old = base.registration("cam-a").await;
    base.save(&old, &almost_learned()).await;
    let mut world = base.start(old).await;
    world.nothing(100).await;
    let forget = base.index.write(|i| i.forget_view(&cam("cam-a")).unwrap());
    forget.await.unwrap();
    world.play(&last_slot()).await;
    world.stop().await;
    assert_eq!(log.matching(&["WARN", "no longer saved"]).len(), 1);
    assert_eq!(base.stored(&base.registration("cam-a").await).await, None);
}

/// Power is cut in the slot after a save: the next start has all but that slot.
#[tokio::test(start_paused = true)]
async fn a_crash_between_two_saves_loses_one_slot() {
    let base = Base::new();
    let of = base.registration("cam-a").await;
    base.save(&of, &almost_learned()).await;
    let mut world = base.start(of.clone()).await;
    world.nothing(100).await;
    world.play(&last_slot()).await;
    world.play(&last_slot()[..1400]).await;
    // Nothing is stopped: the tasks are gone in the middle of what they do.
    let judge = world.judges.tasks[0].1.abort_handle();
    judge.abort();
    drop(world);
    let saved = MotionMask::from_bytes(&base.stored(&of).await.unwrap()).unwrap();
    assert!(saved.to_bytes() == learned().to_bytes());
    let mut world = base.start(of).await;
    assert_eq!(world.first_motion(20).await, ["pending", USUAL]);
    world.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_damaged_value_in_the_index_is_told_once_and_the_events_are_shown() {
    let log = ThreadLog::start();
    let base = Base::new();
    let of = base.registration("cam-a").await;
    let damaged = of.clone();
    let write = base
        .index
        .write(move |i| i.save_learned_mask(&damaged, b"WMM\x01 but no mask"));
    write.await.unwrap().unwrap();
    let mut world = base.start(of.clone()).await;
    assert_eq!(world.first_motion(20).await.last().unwrap(), "real");
    world.play(&last_slot()).await;
    world.stop().await;
    assert_eq!(log.matching(&["WARN", "cannot be used"]).len(), 1);
    let stored = base.stored(&of).await.unwrap();
    assert!(MotionMask::from_bytes(&stored).is_ok());
}

/// Areas that a user drew with a later version: some may be locked.
#[tokio::test(start_paused = true)]
async fn with_areas_in_the_index_every_event_is_shown() {
    let base = Base::new();
    let of = base.registration("cam-a").await;
    base.save(&of, &learned()).await;
    let user = of.clone();
    let first = wardenlens_index::AreasRevision::default();
    let write = base
        .index
        .write(move |i| i.save_mask_areas(&user, first, b"areas"));
    write.await.unwrap().unwrap();
    let mut world = base.start(of).await;
    assert_eq!(world.first_motion(20).await.last().unwrap(), "real");
    world.stop().await;
}

/// The index is locked while the service starts, for as long as a read waits (2 s). The mask comes a little later.
#[expect(
    clippy::await_holding_lock,
    reason = "the test keeps the index in use while the service starts"
)]
#[tokio::test(start_paused = true)]
async fn an_index_in_use_at_the_start_only_delays_the_mask() {
    let log = ThreadLog::start();
    let base = Base::new();
    let of = base.registration("cam-a").await;
    base.save(&of, &learned()).await;
    let background = base.background.clone();
    let in_use = background.lock_background();
    let mut world = base.start(of).await;
    let is_told = || log.matching(&["WARN", "could not be read", "in use for too long"]);
    while is_told().is_empty() {
        world.nothing(10).await;
    }
    drop(in_use);
    world.play(&quiet(10)).await;
    assert_eq!(world.first_motion(20).await, ["pending", USUAL]);
    world.stop().await;
    assert_eq!(is_told().len(), 1);
    assert_eq!(log.matching(&["read at last"]).len(), 1);
}

/// A store that hangs for good, from the first read or from the first save on.
struct Hangs(Option<MaskTable>);

impl MaskStore for Hangs {
    fn load(&self, of: &Registration) -> Answer<Stored> {
        match &self.0 {
            Some(table) => table.load(of),
            None => Box::pin(std::future::pending()),
        }
    }

    fn save(&self, _of: &Registration, _learned: Vec<u8>) -> Answer<()> {
        Box::pin(std::future::pending())
    }

    fn save_areas(
        &self,
        of: &Registration,
        expected: wardenlens_index::AreasRevision,
        areas: Vec<u8>,
    ) -> Answer<wardenlens_index::AreasRevision> {
        self.0.as_ref().unwrap().save_areas(of, expected, areas)
    }

    fn is_registered(&self, of: &Registration) -> Answer<bool> {
        self.0.as_ref().unwrap().is_registered(of)
    }

    fn has_camera(&self, id: &CameraId) -> Answer<bool> {
        self.0.as_ref().unwrap().has_camera(id)
    }
}

/// Events, verdicts and the learning go on, and the stop keeps its deadline.
#[tokio::test(start_paused = true)]
async fn a_store_that_hangs_delays_no_event_and_no_verdict() {
    for (can_read, verdict) in [(true, USUAL), (false, "real")] {
        let base = Base::new();
        let of = base.registration("cam-a").await;
        base.save(&of, &almost_learned()).await;
        let store = Hangs(can_read.then(|| MaskTable(base.index.clone())));
        let cameras = vec![("cam-a", MotionMask::new(), Some(of))];
        let policy = EnginePolicy::default();
        let mut world = World::on(base, cameras, policy, Some(Arc::new(store))).await;
        world.nothing(100).await;
        world.play(&last_slot()).await;
        // The save of that slot hangs now.
        world.starts();
        assert_eq!(world.told().await, [told("opened", 1, "pending", true)]);
        world.play(&plant(10)).await;
        let last = world.told().await.pop();
        assert_eq!(last, Some(told("updated", 1, verdict, true)));
        assert!(world.stored(1).await.is_open());
        let begin = Instant::now();
        world.stop().await;
        assert!(begin.elapsed() <= Duration::from_secs(10));
    }
}

/// Two cameras, one index: each gets its own mask back.
#[tokio::test(start_paused = true)]
async fn each_camera_gets_its_own_mask() {
    let log = ThreadLog::start();
    let base = Base::new();
    let (a, b) = (
        base.registration("cam-a").await,
        base.registration("cam-b").await,
    );
    base.save(&b, &learned()).await;
    let cameras = vec![
        ("cam-a", MotionMask::new(), Some(a)),
        ("cam-b", MotionMask::new(), Some(b)),
    ];
    let world = World::on(base, cameras, EnginePolicy::default(), None).await;
    tokio::time::sleep(FRAME).await;
    world.stop().await;
    for (camera, is_stored) in [("cam-a", false), ("cam-b", true)] {
        let is_stored = format!("is_stored={is_stored} ");
        let line = [
            &*format!("camera={camera} "),
            &is_stored,
            "known at the start",
        ];
        assert_eq!(log.matching(&line).len(), 1, "{}", log.text());
    }
}
