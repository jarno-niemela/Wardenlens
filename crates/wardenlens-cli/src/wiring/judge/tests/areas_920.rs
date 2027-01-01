//! From the change of a user to the verdict of an event, with the real port, judge and index (#920).

use wardenlens_core::motion::{
    AreaMark, AreasEdit, EditableAreas, FilterSwitch, MaskEdit, MaskEffect, MaskError, MaskState,
    MaskView, MotionMasks as _, NotAnalysed,
};
use wardenlens_core::user::{PrincipalKey, UserId};
use wardenlens_index::{AreasRevision, IndexError};

use super::super::store::{Answer, StoreError, Stored};
use super::*;

use FilterSwitch::{Off, On};

/// The cells of the plant and one around them.
fn at_the_plant() -> CellSet {
    area(3, 8, 8, 7)
}

pub(super) fn edit_of(marks: &[(AreaMark, CellSet)], filter: FilterSwitch) -> AreasEdit {
    let marks = marks.iter().flat_map(|(mark, cells)| {
        let places = cells
            .iter()
            .map(|c| (*mark, c.column().into(), c.row().into()));
        places.collect::<Vec<_>>()
    });
    AreasEdit::new(marks, filter).unwrap()
}

pub(super) fn user(view: &MaskView) -> &EditableAreas {
    match &view.state {
        MaskState::Known(_, user) => user,
        state => panic!("{state:?}"),
    }
}

fn effect(view: &MaskView) -> MaskEffect {
    match view.state {
        MaskState::Known(effect, _) => effect,
        ref state => panic!("{state:?}"),
    }
}

fn wanted(revision: &str, marks: &[(AreaMark, CellSet)], filter: FilterSwitch) -> MaskEdit {
    MaskEdit {
        revision: revision.to_owned(),
        areas: edit_of(marks, filter),
        by: "user 7".to_owned(),
    }
}

impl World {
    async fn look(&self) -> Result<MaskView, MaskError> {
        self.masks.view(&cam("cam-a")).await
    }

    /// As a page does it: reads, and writes with the revision it has read.
    async fn change(
        &self,
        marks: &[(AreaMark, CellSet)],
        filter: FilterSwitch,
    ) -> Result<MaskView, MaskError> {
        self.known().await;
        let page = self.look().await?;
        self.change_from(&user(&page).revision, marks, filter).await
    }

    async fn change_from(
        &self,
        revision: &str,
        marks: &[(AreaMark, CellSet)],
        filter: FilterSwitch,
    ) -> Result<MaskView, MaskError> {
        let edit = wanted(revision, marks, filter);
        self.masks.edit(&cam("cam-a"), edit).await
    }

    /// The last verdict of an event with the motion of the plant.
    async fn of_the_plant(&mut self) -> String {
        self.play(&quiet(20)).await;
        self.starts();
        self.play(&plant(10)).await;
        let last = self.told().await.pop().unwrap().2;
        self.stops();
        self.play(&quiet(30)).await;
        let _ = self.told().await;
        last
    }
}

/// A user adds an area in which nothing was learned: its motion is filtered from then on, without a restart and after one. It
/// is so with each other change too.
#[tokio::test(start_paused = true)]
async fn a_change_goes_from_the_write_to_the_verdict_and_survives_a_restart() {
    let base = Base::new();
    let of = base.registration("cam-a").await;
    let mut world = base.start(of.clone()).await;
    assert_ne!(world.of_the_plant().await, USUAL);
    let added = [(AreaMark::Added, at_the_plant())];
    let view = world.change(&added, On).await.unwrap();
    assert_eq!(effect(&view), MaskEffect::Active);
    assert_eq!(user(&view).areas.cells(AreaMark::Added), &at_the_plant());
    assert_eq!(world.of_the_plant().await, USUAL);
    let counts = world.look().await.unwrap().counts;
    assert_eq!(
        (
            counts.filtered.iter().sum::<u64>(),
            counts.real + counts.none
        ),
        (1, 1)
    );
    world.stop().await;

    let mut world = base.start(of.clone()).await;
    assert_eq!(*world.first_motion(20).await.last().unwrap(), USUAL);
    world.stops();
    world.play(&quiet(30)).await;
    let view = world.change(&added, Off).await.unwrap();
    assert_eq!(effect(&view), MaskEffect::Off);
    assert_ne!(world.of_the_plant().await, USUAL);
    let locked = [(AreaMark::Locked, at_the_plant())];
    let view = world.change(&locked, On).await.unwrap();
    assert_eq!(effect(&view), MaskEffect::Learning, "the mask is empty");
    assert_ne!(world.of_the_plant().await, USUAL);
    world.stop().await;

    let mut world = base.start(of).await;
    assert_ne!(*world.first_motion(20).await.last().unwrap(), USUAL);
    let areas = user(&world.look().await.unwrap()).areas.clone();
    assert_eq!(areas.cells(AreaMark::Locked), &at_the_plant());
    assert_eq!(areas.revision(), 3);
    world.stop().await;
}

/// A user does not watch the place of the plant: whatever moves only there is filtered with that reason, on the socket, in the
/// store and in the counts, also after a restart. The person far from it is still real.
#[tokio::test(start_paused = true)]
async fn what_moves_only_where_nobody_watches_is_filtered_for_that_reason() {
    const NOT_WATCHED: &str = "filtered not_watched";
    let log = ThreadLog::start();
    let base = Base::new();
    let of = base.registration("cam-a").await;
    let mut world = base.start(of.clone()).await;
    let marks = [(AreaMark::NotWatched, at_the_plant())];
    let view = world.change(&marks, On).await.unwrap();
    assert_eq!(effect(&view), MaskEffect::Active);
    world.play(&quiet(20)).await; // the change itself is a doubt for 3 s
    assert_eq!(world.of_the_plant().await, NOT_WATCHED);
    let row = world.stored(1).await;
    assert_eq!(row.verdict().as_str(), "filtered");
    assert_eq!(row.verdict().filter_reason().unwrap().code(), 5);
    assert_eq!(world.look().await.unwrap().counts.filtered, [0, 0, 0, 1]);
    let lines = log.matching(&["motion event judged", "reason=\"not_watched\""]);
    assert_eq!(lines.len(), 1, "{}", log.text());
    world.stop().await;

    let mut world = base.start(of).await;
    assert_eq!(*world.first_motion(20).await.last().unwrap(), NOT_WATCHED);
    world.stops();
    world.play(&quiet(30)).await;
    let _ = world.told().await;
    world.starts();
    world.play(&plant_and_person(20)).await;
    assert_eq!(world.told().await.pop().unwrap().2, "real");
    world.stop().await;
}

/// The change is used by the first frame after the answer: an event that is filtered then is shown with it.
#[tokio::test(start_paused = true)]
async fn the_filter_that_is_switched_off_shows_the_event_of_that_moment() {
    let base = Base::new();
    let of = base.registration("cam-a").await;
    base.save(&of, &learned()).await;
    let mut world = base.start(of).await;
    assert_eq!(*world.first_motion(20).await.last().unwrap(), USUAL);
    let _ = world.change(&[], Off).await.unwrap();
    assert_eq!(world.told().await, []);
    world.play(&plant(1)).await;
    assert_eq!(world.told().await, [told("updated", 1, "none", true)]);
    world.stop().await;
}

/// The event opens before the next frame, and the motion before it would be enough to filter it.
#[tokio::test(start_paused = true)]
async fn an_event_that_opens_right_after_the_switch_is_not_filtered() {
    for filter in [Off, On] {
        let base = Base::new();
        let of = base.registration("cam-a").await;
        base.save(&of, &learned()).await;
        let mut world = base.start(of).await;
        world.play(&quiet(20)).await;
        world.play(&plant(20)).await;
        let _ = world.change(&[], filter).await.unwrap();
        world.starts();
        let told = world.told().await;
        assert_ne!(told, []);
        let is_filtered = told.iter().any(|t| t.2 == USUAL);
        assert_eq!(is_filtered, filter == On, "{told:?}");
        world.stop().await;
    }
}

/// Two pages were read at the same time, and both send at the same time: one of them wins.
#[tokio::test(start_paused = true)]
async fn of_two_changes_at_once_one_is_outdated() {
    let base = Base::new();
    let world = base.start(base.registration("cam-a").await).await;
    world.known().await;
    let page = user(&world.look().await.unwrap()).revision.clone();
    let (first, second) = tokio::join!(
        world.change_from(&page, &[], Off),
        world.change_from(&page, &[], On)
    );
    assert_eq!(user(&first.unwrap()).areas.filter(), Off);
    assert_eq!(second, Err(MaskError::Outdated));
    let view = world.look().await.unwrap();
    assert_eq!(user(&view).areas.revision(), 1);
    world.stop().await;
}

/// Neither while the stored state is read nor after it, from the first frame on.
#[tokio::test(start_paused = true)]
async fn after_a_restart_with_the_filter_off_nothing_is_filtered() {
    let base = Base::new();
    let of = base.registration("cam-a").await;
    base.save(&of, &learned()).await;
    let world = base.start(of.clone()).await;
    let _ = world.change(&[], Off).await.unwrap();
    world.stop().await;
    for frames in [0, 13, 14, 20, 60] {
        let log = ThreadLog::start();
        let mut world = base.start(of.clone()).await;
        let verdicts = world.first_motion(frames).await;
        let line = log.matching(&["known at the start", "mask_by_day=\"off\""]);
        assert_eq!(line.len(), 1, "{}", log.text());
        assert!(!verdicts.contains(&USUAL.to_owned()), "{verdicts:?}");
        world.play(&plant(40)).await;
        assert!(world.told().await.iter().all(|t| t.2 != USUAL));
        assert_eq!(effect(&world.look().await.unwrap()), MaskEffect::Off);
        world.stop().await;
    }
}

/// The plant moves for longer than an event may last. Neither a filter that is off nor one that hides the wind silences the
/// source, so the event that follows has the person in it.
#[tokio::test(start_paused = true)]
async fn after_hours_of_wind_with_the_filter_off_a_person_is_an_event() {
    for filter in [Off, On] {
        let base = Base::new();
        let of = base.registration("cam-a").await;
        base.save(&of, &learned()).await;
        let cameras = vec![("cam-a", MotionMask::new(), Some(of))];
        let mut world = World::on(base, cameras, a_minute(), None).await;
        world.play(&quiet(20)).await;
        let _ = world.change(&[], filter).await.unwrap();
        for _ in 0..13 {
            world.starts(); // the camera says it again every 5 s
            world.play(&plant(25)).await;
        }
        let wind = world.told().await;
        assert!(wind.iter().any(|t| (t.0.as_str(), t.1) == ("closed", 1)));
        world.starts();
        world.play(&plant_and_person(20)).await;
        let last = world.told().await.pop();
        let is_real = last.is_some_and(|t| t.1 == 2 && t.2 == "real");
        assert!(is_real, "{filter:?}");
        world.stop().await;
    }
}

/// What was learned there is gone at once and stays away, also if nothing is saved any more.
#[tokio::test(start_paused = true)]
async fn a_removed_area_does_not_come_back_after_a_crash() {
    let base = Base::new();
    let of = base.registration("cam-a").await;
    base.save(&of, &learned()).await;
    let world = base.start(of.clone()).await;
    let removed = [(AreaMark::Removed, at_the_plant())];
    let view = world.change(&removed, On).await.unwrap();
    assert_eq!(view.learned_by_day, []);
    assert_eq!(effect(&view), MaskEffect::Learning);
    tokio::time::sleep(FRAME * 5).await;
    // The learned value too, so the cells do not come back with the end of the mark.
    let saved = MotionMask::from_bytes(&base.stored(&of).await.unwrap()).unwrap();
    assert!(saved.learned(Mode::Day).is_empty());
    world.judges.tasks[0].1.abort();
    drop(world);
    let mut world = base.start(of).await;
    assert_ne!(*world.first_motion(20).await.last().unwrap(), USUAL);
    world.stop().await;
}

/// `learn-again` runs beside the service: no page may read or write the mask of the old view, and after the restart no page
/// that was open before.
#[tokio::test(start_paused = true)]
async fn after_learn_again_every_page_is_refused_until_it_reads_again() {
    let base = Base::new();
    let of = base.registration("cam-a").await;
    let world = base.start(of.clone()).await;
    world.known().await;
    let first = user(&world.look().await.unwrap()).clone();
    let page = first.revision.clone();
    let _ = world.change_from(&page, &[], Off).await.unwrap();
    let outdated = world.change_from(&page, &[], On).await;
    assert_eq!(
        outdated,
        Err(MaskError::Outdated),
        "another edit came first"
    );
    let second = user(&world.look().await.unwrap()).clone();
    assert_eq!(first.view, second.view, "an edit is no other view");
    assert_ne!(first.view, "");
    let page = second.revision;
    let forget = base.index.write(|i| i.forget_view(&cam("cam-a")).unwrap());
    forget.await.unwrap();
    assert_eq!(world.look().await, Err(MaskError::OtherView));
    let refused = world.change_from(&page, &[], On).await;
    assert_eq!(refused, Err(MaskError::OtherView));
    world.stop().await;

    let new = base.registration("cam-a").await;
    let world = base.start(new).await;
    // Another service with as many edits: only the registration tells them apart.
    let _ = world.change(&[], Off).await.unwrap();
    let view = world.look().await.unwrap();
    assert_eq!(user(&view).areas.revision(), 1);
    assert_ne!(user(&view).view, first.view, "a page can tell why");
    assert!(page.ends_with("-1") && user(&view).revision.ends_with("-1"));
    let refused = world.change_from(&page, &[], On).await;
    assert_eq!(refused, Err(MaskError::Outdated));
    assert_eq!(effect(&world.look().await.unwrap()), MaskEffect::Off);
    world.stop().await;
    // The service still runs with the old registration when it starts to read.
    let world = base.start(of).await;
    assert_eq!(world.look().await, Err(MaskError::OtherView));
    world.nothing_for(FRAME * 5).await; // the judge has read it too
    let refused = world.change_from(&page, &[], On).await;
    assert_eq!(refused, Err(MaskError::OtherView));
    world.stop().await;
}

impl World {
    /// Waits until the stored state is read, or cannot be used.
    async fn known(&self) {
        let is_loading = |look: &Result<MaskView, _>| {
            look.as_ref()
                .is_ok_and(|view| view.state == MaskState::Loading)
        };
        self.look_until(|look| !is_loading(look)).await;
    }

    async fn look_until(&self, is_it: impl Fn(&Result<MaskView, MaskError>) -> bool) {
        for _ in 0..100 {
            if is_it(&self.look().await) {
                return;
            }
            tokio::time::sleep(FRAME).await;
        }
        panic!("{:?}", self.look().await);
    }
}

/// A later version, or damage. Nothing of it is overwritten, whatever is learned.
#[tokio::test(start_paused = true)]
async fn areas_that_cannot_be_read_are_told_and_stay() {
    let log = ThreadLog::start();
    let base = Base::new();
    let of = base.registration("cam-a").await;
    base.save(&of, &almost_learned()).await;
    let user = of.clone();
    let first = AreasRevision::default();
    let write = base
        .index
        .write(move |i| i.save_mask_areas(&user, first, b"areas"));
    let _ = write.await.unwrap().unwrap();
    let mut world = base.start(of.clone()).await;
    world.nothing(100).await;
    let gust = plant(20);
    for frame in 0..1500 {
        let shot = gust.get(frame % 150).filter(|_| frame < 1200);
        world.play(&[shot.cloned().unwrap_or_default()]).await;
    }
    let view = world.look().await.unwrap();
    assert_eq!(view.state, MaskState::AreasUnreadable);
    assert!(!view.learned_by_day.is_empty() && !view.learned_by_day[0].is_new);
    let refused = world.change_from("", &[], On).await;
    assert_eq!(refused, Err(MaskError::AreasUnreadable));
    world.stop().await;
    assert_eq!(
        log.matching(&[
            "WARN",
            "drawn by hand cannot be read",
            "use the version that wrote them, or `camera learn-again`"
        ])
        .len(),
        1
    );
    // What was learned is saved all the same.
    let saved = MotionMask::from_bytes(&base.stored(&of).await.unwrap()).unwrap();
    assert!(!saved.learned(Mode::Day).is_empty());
    let read = base.index.read(move |i| i.mask_areas(&of).unwrap());
    let areas = read.await.unwrap().unwrap();
    assert_eq!((areas.bytes, areas.revision.get()), (b"areas".to_vec(), 1));
}

/// The events come first, so the mask is not read yet. Then somebody holds the index.
#[expect(clippy::await_holding_lock, reason = "the test keeps the index in use")]
#[tokio::test(start_paused = true)]
async fn a_store_in_use_is_loading_at_the_start_and_unavailable_for_a_change() {
    let base = Base::new();
    let of = base.registration("cam-a").await;
    base.save(&of, &learned()).await;
    let background = base.background.clone();
    let in_use = background.lock_background();
    let mut world = base.start(of).await;
    let loading = world.look().await.unwrap();
    assert_eq!(loading.state, MaskState::Loading);
    assert!(loading.learned_by_day.is_empty() && loading.progress.is_none());
    let refused = world.change_from("", &[], On).await;
    assert_eq!(refused, Err(MaskError::Loading));
    drop(in_use);
    world
        .look_until(|look| look.as_ref().is_ok_and(|v| v.state != MaskState::Loading))
        .await;
    assert_eq!(*world.first_motion(20).await.last().unwrap(), USUAL);

    let page = user(&world.look().await.unwrap()).revision.clone();
    let log = ThreadLog::start();
    let in_use = background.lock_background();
    let refused = world.change_from(&page, &[], Off).await;
    assert_eq!(refused, Err(MaskError::Unavailable));
    drop(in_use);
    let view = world.look().await.unwrap();
    assert_eq!(user(&view).revision, page, "nothing has changed");
    assert_eq!(log.matching(&["the motion mask was changed"]).len(), 0);
    let _ = world.change_from(&page, &[], Off).await.unwrap();
    world.stop().await;
}

/// The table, but the answer to the first change gets lost; the change itself is stored, or not.
struct Loses {
    table: MaskTable,
    is_stored: bool,
    is_lost: std::sync::atomic::AtomicBool,
    /// The first answer never comes, instead of a failure.
    hangs: bool,
    /// Only so many reads get an answer; the others wait for more.
    reads: Arc<Semaphore>,
}

impl Loses {
    fn new(base: &Base, is_stored: bool) -> Self {
        Self {
            table: MaskTable(base.index.clone()),
            is_stored,
            is_lost: false.into(),
            hangs: false,
            reads: Arc::new(Semaphore::new(1_000)),
        }
    }
}

impl MaskStore for Loses {
    fn load(&self, of: &Registration) -> Answer<Stored> {
        let (load, reads) = (self.table.load(of), Arc::clone(&self.reads));
        Box::pin(async move {
            reads.acquire().await.unwrap().forget();
            load.await
        })
    }

    fn save(&self, of: &Registration, learned: Vec<u8>) -> Answer<()> {
        self.table.save(of, learned)
    }

    fn save_areas(
        &self,
        of: &Registration,
        expected: AreasRevision,
        areas: Vec<u8>,
    ) -> Answer<AreasRevision> {
        if self.is_lost.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return self.table.save_areas(of, expected, areas);
        }
        let write = self.table.save_areas(of, expected, areas);
        let (is_stored, hangs) = (self.is_stored, self.hangs);
        Box::pin(async move {
            if is_stored {
                write.await?;
            }
            if hangs {
                std::future::pending::<()>().await;
            }
            let (op, code) = ("save mask areas", None);
            Err(StoreError::Index(IndexError::CommitFailed { op, code }))
        })
    }

    fn is_registered(&self, of: &Registration) -> Answer<bool> {
        self.table.is_registered(of)
    }

    fn has_camera(&self, id: &CameraId) -> Answer<bool> {
        self.table.has_camera(id)
    }
}

/// Nobody knows whether the change is stored. Nothing is filtered until that is read, and then the line is written if it is.
#[tokio::test(start_paused = true)]
async fn a_change_without_an_answer_is_read_again_before_anything_is_filtered() {
    for is_stored in [false, true] {
        let log = ThreadLog::start();
        let base = Base::new();
        let of = base.registration("cam-a").await;
        base.save(&of, &learned()).await;
        let store = Loses::new(&base, is_stored);
        let cameras = vec![("cam-a", MotionMask::new(), Some(of))];
        let policy = EnginePolicy::default();
        let mut world = World::on(base, cameras, policy, Some(Arc::new(store))).await;
        world.play(&quiet(20)).await;
        let locked = [(AreaMark::Locked, at_the_plant())];
        let unknown = world.change(&locked, On).await;
        assert_eq!(unknown, Err(MaskError::NotKnownYet));
        let changed = || log.matching(&["INFO", "camera=cam-a ", "the motion mask was changed"]);
        world.nothing(50).await;
        assert_eq!(changed().len(), usize::from(is_stored));
        let view = world.look().await.unwrap();
        assert_eq!(user(&view).areas.revision(), u64::from(is_stored));
        let is_filtered = world.of_the_plant().await == USUAL;
        assert_eq!(is_filtered, !is_stored);
        let _ = world.change(&[], Off).await.unwrap();
        assert_eq!(changed().len(), usize::from(is_stored) + 1);
        world.stop().await;
    }
}

/// The mask that hid an event, or would hide it, is in doubt from the moment on in which nobody knows any more what is stored.
/// The event is shown at once, without another frame, and lost video does not call it complete.
#[tokio::test(start_paused = true)]
async fn what_the_old_mask_has_hidden_is_shown_once_nobody_knows_what_is_stored() {
    const OURS: EventSource = EventSource::Analysis;
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum When {
        Hidden,
        ThenLost,
        AfterLost,
        OpensAfter,
    }
    for hangs in [false, true] {
        for when in [
            When::Hidden,
            When::ThenLost,
            When::AfterLost,
            When::OpensAfter,
        ] {
            let base = Base::new();
            let of = base.registration("cam-a").await;
            base.save(&of, &learned()).await;
            let store = Loses {
                hangs,
                reads: Arc::new(Semaphore::new(1)),
                ..Loses::new(&base, true)
            };
            let cameras = vec![("cam-a", MotionMask::new(), Some(of))];
            let policy = EnginePolicy::default();
            let mut world = World::on(base, cameras, policy, Some(Arc::new(store))).await;
            world.play(&quiet(20)).await;
            if when != When::OpensAfter {
                world.moves(&[OURS]);
            }
            world.play(&plant(20)).await;
            if when == When::AfterLost {
                world.nothing(2_000).await;
            }
            let before = world.told().await.pop();
            let is_hidden = before.is_some_and(|t| t.2 == USUAL);
            assert_eq!(is_hidden, when != When::OpensAfter, "{hangs} {when:?}");
            let page = user(&world.look().await.unwrap()).revision.clone();
            let locked = wanted(&page, &[(AreaMark::Locked, at_the_plant())], On);
            let port = world.masks.clone();
            let answer = tokio::spawn(async move { port.edit(&cam("cam-a"), locked).await });
            if hangs && when != When::AfterLost {
                world.play(&plant(26)).await; // 5.2 s
            }
            assert_eq!(answer.await.unwrap(), Err(MaskError::NotKnownYet));
            assert_eq!(world.look().await.unwrap().state, MaskState::Loading);
            match when {
                When::Hidden | When::AfterLost => {}
                When::ThenLost => world.nothing(20_000).await,
                When::OpensAfter => world.moves(&[OURS]),
            }
            let last = world.told().await.pop().map(|t| t.2);
            assert_eq!(last.as_deref(), Some("none"), "{hangs} {when:?}");
            world.nothing(20_000).await;
            assert!(world.told().await.iter().all(|t| t.2 != USUAL));
            world.stop().await;
        }
    }
}

/// A user says that an event is no false alarm (#841) before nobody knows the mask any more, while that is so, or when it is known
/// again. That is final: neither the doubt nor the areas that are read again nor lost video say anything else, and the event does not
/// open again.
#[tokio::test(start_paused = true)]
async fn what_a_user_calls_real_stays_so_whatever_becomes_of_the_mask() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum When {
        BeforeTheDoubt,
        InDoubt,
        KnownAgain,
    }
    for source in [EventSource::Onvif, EventSource::Analysis] {
        for (when, is_closed) in [
            (When::BeforeTheDoubt, false),
            (When::InDoubt, false),
            (When::KnownAgain, false),
            (When::BeforeTheDoubt, true),
            (When::InDoubt, true),
        ] {
            let at = format!("{source:?} {when:?} {is_closed}");
            let base = Base::new();
            let of = base.registration("cam-a").await;
            base.save(&of, &learned()).await;
            let reads = Arc::new(Semaphore::new(1));
            let store = Loses {
                reads: Arc::clone(&reads),
                ..Loses::new(&base, false)
            };
            let cameras = vec![("cam-a", MotionMask::new(), Some(of))];
            let policy = EnginePolicy::default();
            let mut world = World::on(base, cameras, policy, Some(Arc::new(store))).await;
            world.play(&quiet(20)).await;
            world.moves(&[source]);
            world.play(&plant(20)).await;
            if is_closed {
                world.signal_of(source, "cam-a", EventKind::Motion, SignalState::Inactive);
                world.play(&plant(5)).await;
            }
            assert_eq!(world.told().await.pop().unwrap().2, USUAL, "{at}");
            if when == When::BeforeTheDoubt {
                world.calls_real(1).await;
            }
            assert_eq!(world.change(&[], On).await, Err(MaskError::NotKnownYet));
            assert_eq!(world.look().await.unwrap().state, MaskState::Loading);
            if when == When::InDoubt {
                world.calls_real(1).await;
            }
            world.play(&plant(5)).await;
            reads.add_permits(9);
            world.play(&plant(5)).await;
            assert_eq!(effect(&world.look().await.unwrap()), MaskEffect::Active);
            if when == When::KnownAgain {
                world.calls_real(1).await;
            }
            let told = world.told().await;
            assert_eq!(told.last().unwrap().2, "real", "{at}: {told:?}");
            // The plant goes on, the mask would hide it, and then video is lost.
            world.play(&plant(30)).await;
            world.nothing(20_000).await;
            let told = [told, world.told().await].concat();
            let after = told.iter().skip_while(|t| t.2 != "real");
            assert!(after.clone().all(|t| t.2 == "real"), "{at}: {told:?}");
            assert!(
                told.iter().all(|t| t.1 == 1 && t.0 != "opened"),
                "{at}: {told:?}"
            );
            assert_eq!(world.stored_verdict(1).await, "real", "{at}");
            world.stop().await;
        }
    }
}

impl World {
    /// As the button "Not a false alarm" does it.
    async fn calls_real(&self, id: u64) {
        use wardenlens_core::events::EventReview as _;
        let by = PrincipalKey::User(UserId::new(7).unwrap());
        let event = self.ports.make_real(EventId::new(id).unwrap(), by).await;
        assert_eq!(event.unwrap().verdict().as_str(), "real");
    }
}

/// Who, which camera, how many cells of each kind, and the switch.
#[tokio::test(start_paused = true)]
async fn a_change_has_one_line_and_a_refused_one_has_none() {
    let log = ThreadLog::start();
    let base = Base::new();
    let world = base.start(base.registration("cam-a").await).await;
    let marks = [
        (AreaMark::Added, area(0, 0, 3, 1)),
        (AreaMark::Removed, area(5, 5, 2, 1)),
        (AreaMark::Locked, area(9, 9, 1, 1)),
        (AreaMark::NotWatched, area(0, 20, 32, 2)),
    ];
    let _ = world.change(&marks, Off).await.unwrap();
    let refused = world.change_from("1-1", &marks, On).await;
    assert_eq!(refused, Err(MaskError::Outdated));
    let lines = log.matching(&["the motion mask was changed"]);
    assert_eq!(lines.len(), 1, "{lines:?}");
    for part in [
        "INFO",
        "camera=cam-a ",
        "by=\"user 7\"",
        "added=3 ",
        "removed=2 ",
        "locked=1 ",
        "not_watched=64 ",
        "filter=false",
    ] {
        assert!(lines[0].contains(part), "{part}: {}", lines[0]);
    }
    world.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_camera_without_a_task_is_unknown_or_has_to_wait_for_a_restart() {
    let base = Base::new();
    let world = base.start(base.registration("cam-a").await).await;
    for (id, error) in [
        ("cam-b", MaskError::OtherView),
        ("cam-x", MaskError::UnknownCamera),
    ] {
        assert_eq!(world.masks.view(&cam(id)).await, Err(error));
        let edit = wanted("", &[], On);
        assert_eq!(world.masks.edit(&cam(id), edit).await, Err(error));
    }
    world.stop().await;
}

/// What is learned becomes new, is stored with it, and is new after a restart until the filter is off.
#[tokio::test(start_paused = true)]
async fn a_new_area_is_still_new_after_a_restart() {
    let base = Base::new();
    let of = base.registration("cam-a").await;
    base.save(&of, &almost_learned()).await;
    let mut world = base.start(of.clone()).await;
    world.nothing(100).await;
    let page = user(&world.look().await.unwrap()).revision.clone();
    let gust = plant(20);
    for frame in 0..1500 {
        let shot = gust.get(frame % 150).filter(|_| frame < 1200);
        world.play(&[shot.cloned().unwrap_or_default()]).await;
    }
    let is_new = |view: &MaskView| {
        view.learned_by_day
            .iter()
            .map(|a| a.is_new)
            .collect::<Vec<_>>()
    };
    assert_eq!(is_new(&world.look().await.unwrap()), [true]);
    world.judges.tasks[0].1.abort();
    drop(world);
    let world = base.start(of).await;
    world.nothing_for(FRAME).await;
    let view = world.look().await.unwrap();
    assert_eq!(is_new(&view), [true]);
    assert_eq!(user(&view).revision, page, "an open page stays valid");
    assert!(view.progress.is_some());
    let view = world.change(&[], Off).await.unwrap();
    assert_eq!(is_new(&view), [false]);
    world.stop().await;
}

impl World {
    async fn nothing_for(&self, time: Duration) {
        tokio::time::sleep(time).await;
    }
}

/// It is not analysed, but the user can still say what holds when it is.
#[tokio::test(start_paused = true)]
async fn the_mask_of_a_camera_that_is_not_analysed_can_be_read_and_changed() {
    for (state, cause) in [
        (State::Disabled, NotAnalysed::Disabled),
        (State::NoSubStream, NotAnalysed::NoSubStream),
        (State::DecoderMissing, NotAnalysed::DecoderMissing),
    ] {
        let base = Base::new();
        let of = base.registration("cam-a").await;
        base.save(&of, &learned()).await;
        let stop = CancelToken::new();
        let masks = Masks::new(base.index.clone(), || false, &stop);
        let (_state, seen) = watch::channel(state);
        let mut service = Service::default();
        let input = Input {
            camera: cam("cam-a"),
            view: View {
                state: seen,
                reports: Writer::new().1,
            },
            mask: MotionMask::new(),
            home: Some((masks.clone(), of.clone())),
        };
        service.keep(input, &stop);
        let port = service.port(masks, |_| VerdictCounts::default());
        tokio::time::sleep(FRAME).await;
        let view = port.view(&cam("cam-a")).await.unwrap();
        assert_eq!(effect(&view), MaskEffect::NotAnalysed(cause));
        assert_eq!((view.progress, view.mode), (None, None));
        assert_eq!(view.learned_by_day.len(), 1);
        let edit = wanted(&user(&view).revision, &[], Off);
        let view = port.edit(&cam("cam-a"), edit).await.unwrap();
        assert_eq!(effect(&view), MaskEffect::NotAnalysed(cause));
        assert_eq!(user(&view).areas.filter(), Off);
        stop.cancel();
        let deadline = Instant::now() + Duration::from_secs(10);
        assert!(service.stop(deadline).await);
        assert_eq!(port.view(&cam("cam-a")).await, Err(MaskError::Unavailable));
        let world = base.start(of).await;
        world.nothing_for(FRAME).await;
        assert_eq!(effect(&world.look().await.unwrap()), MaskEffect::Off);
        world.stop().await;
    }
}

/// Every other state of the analysis is told too.
#[tokio::test(start_paused = true)]
async fn the_state_of_the_analysis_is_told_before_that_of_the_mask() {
    let world = World::new().await;
    let known = effect(&world.look().await.unwrap());
    assert_eq!(known, MaskEffect::Active);
    for (state, cause) in [
        (State::WarmingUp, NotAnalysed::WarmingUp),
        (State::CodecUnsupported, NotAnalysed::CodecUnsupported),
        (State::SourceDown, NotAnalysed::SourceDown),
        (State::SandboxUnavailable, NotAnalysed::SandboxUnavailable),
        (State::DecoderFailed, NotAnalysed::DecoderFailed),
    ] {
        world.cameras[0].state.send_replace(state);
        let view = world.look().await.unwrap();
        assert_eq!(effect(&view), MaskEffect::NotAnalysed(cause));
        assert!(view.progress.is_some());
    }
    world.stop().await;
}
