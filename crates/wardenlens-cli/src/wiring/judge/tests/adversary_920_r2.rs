//! Seeded orders of changes, slow and lost writes, rereads, lost video and events, with the real judge, engine and index: while
//! the page says "loading" nothing open is hidden, and after it the filter works again (#920, round 2).

use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;

use wardenlens_core::motion::{
    AreaMark, FilterSwitch, MaskEdit, MaskState, MaskView, MotionMasks as _,
};
use wardenlens_index::{AreasRevision, IndexError};

use super::super::store::{Answer, StoreError, Stored};
use super::areas_920::{edit_of, user};
use super::*;

#[derive(Debug, Clone, Copy, Default)]
struct Fate {
    before: Duration,
    after: Duration,
    is_stored: bool,
    is_lost: bool,
    /// The read that follows takes this long.
    read: Duration,
}

/// The table, but each write of a user has its fate.
struct Moody {
    table: MaskTable,
    fates: Mutex<VecDeque<Fate>>,
    read: Arc<Mutex<Duration>>,
}

struct Handle(Arc<Moody>);

impl MaskStore for Handle {
    fn load(&self, of: &Registration) -> Answer<Stored> {
        let (load, wait) = (self.0.table.load(of), Arc::clone(&self.0.read));
        Box::pin(async move {
            let wait = std::mem::take(&mut *wait.lock().unwrap());
            tokio::time::sleep(wait).await;
            load.await
        })
    }

    fn save(&self, of: &Registration, learned: Vec<u8>) -> Answer<()> {
        self.0.table.save(of, learned)
    }

    fn save_areas(
        &self,
        of: &Registration,
        expected: AreasRevision,
        areas: Vec<u8>,
    ) -> Answer<AreasRevision> {
        let write = self.0.table.save_areas(of, expected, areas);
        let Some(fate) = self.0.fates.lock().unwrap().pop_front() else {
            return write;
        };
        let read = Arc::clone(&self.0.read);
        Box::pin(async move {
            tokio::time::sleep(fate.before).await;
            let written = if fate.is_stored {
                Some(write.await?)
            } else {
                None
            };
            tokio::time::sleep(fate.after).await;
            let (op, code) = ("save mask areas", None);
            match written {
                Some(number) if !fate.is_lost => Ok(number),
                None if !fate.is_lost => Err(StoreError::InUse),
                _ => {
                    *read.lock().unwrap() = fate.read;
                    Err(StoreError::Index(IndexError::CommitFailed { op, code }))
                }
            }
        })
    }

    fn is_registered(&self, of: &Registration) -> Answer<bool> {
        self.0.table.is_registered(of)
    }

    fn has_camera(&self, id: &CameraId) -> Answer<bool> {
        self.0.table.has_camera(id)
    }
}

struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % sides
    }

    fn time(&mut self) -> Duration {
        Duration::from_millis(
            [0, 300, 2_000, 4_900, 5_100, 9_000][usize::try_from(self.roll(6)).unwrap()],
        )
    }

    fn fate(&mut self) -> Fate {
        Fate {
            before: self.time(),
            after: self.time(),
            is_stored: self.roll(2) == 0,
            is_lost: self.roll(3) > 0,
            read: self.time(),
        }
    }
}

/// What the socket has told so far: the last verdict of each event, and whether it is open.
#[derive(Default)]
struct Seen(BTreeMap<u64, (String, bool)>);

impl Seen {
    /// Hears what is new. While nobody knows the mask, before and after, no event is hidden.
    async fn hear(&mut self, world: &mut World, was_loading: bool, at: &str) -> bool {
        let told = world.told().await;
        let view = world.masks.view(&cam("cam-a")).await.unwrap();
        let is_loading = view.state == MaskState::Loading;
        let holds = was_loading && is_loading;
        for (_, id, verdict, is_open) in told {
            assert!(
                !holds || verdict != USUAL,
                "{at}: event {id} is hidden while loading"
            );
            self.0.insert(id, (verdict, is_open));
        }
        for (id, (verdict, is_open)) in &self.0 {
            let is_hidden = *is_open && verdict == USUAL;
            assert!(
                !holds || !is_hidden,
                "{at}: event {id} stays hidden while loading"
            );
        }
        is_loading
    }
}

/// Locks the place of the plant, or unlocks it if it is locked.
fn lock_or_unlock(page: &MaskView) -> MaskEdit {
    let is_locked = !user(page).areas.cells(AreaMark::Locked).is_empty();
    let marks = [(AreaMark::Locked, area(3, 8, 8, 7))];
    let marks = if is_locked { &marks[..0] } else { &marks[..] };
    MaskEdit {
        revision: user(page).revision.clone(),
        areas: edit_of(marks, FilterSwitch::On),
        by: "user 7".to_owned(),
    }
}

/// The last verdict of one more event of the plant, which is over then.
async fn next_event(world: &mut World) -> String {
    let _ = world.told().await;
    world.starts();
    world.play(&plant(12)).await;
    let last = world.told().await.pop().unwrap().2;
    world.stops();
    world.play(&quiet(35)).await;
    let _ = world.told().await;
    last
}

#[tokio::test(start_paused = true)]
async fn in_every_order_nothing_is_hidden_while_loading_and_the_filter_works_again_after_it() {
    let (mut loading, mut hidden_before, mut works) = (0, 0, 0);
    for seed in 0..2_u64 {
        let mut dice = Dice(seed * 104_729 + 3);
        let base = Base::new();
        let of = base.registration("cam-a").await;
        base.save(&of, &learned()).await;
        let store = Arc::new(Moody {
            table: MaskTable(base.index.clone()),
            fates: Mutex::default(),
            read: Arc::default(),
        });
        let cameras = vec![("cam-a", MotionMask::new(), Some(of))];
        let handle: Arc<dyn MaskStore> = Arc::new(Handle(Arc::clone(&store)));
        let mut world = World::on(base, cameras, EnginePolicy::default(), Some(handle)).await;
        for round in 0..5 {
            let mut seen = Seen::default();
            world.play(&quiet(20)).await;
            let _ = world.told().await;
            let (fate, source) = (
                dice.fate(),
                [EventSource::Analysis, EventSource::Onvif][usize::try_from(dice.roll(2)).unwrap()],
            );
            let (starts, ends) = (dice.roll(60), dice.roll(100));
            let (lost_at, back_at) = (dice.roll(120), dice.roll(120));
            let at = format!(
                "seed {seed} round {round}: {fate:?} {source:?} starts {starts} ends {ends} lost {lost_at} back {back_at}"
            );
            let page = world.masks.view(&cam("cam-a")).await.unwrap();
            let before = user(&page).areas.clone();
            let mut edit = Some(lock_or_unlock(&page));
            store.fates.lock().unwrap().push_back(fate);
            let shots = plant(120);
            let mut was_loading = false;
            for step in 0..120_u64 {
                if step == starts {
                    world.moves(&[source]);
                }
                if step == starts + ends {
                    world.signal_of(source, "cam-a", EventKind::Motion, SignalState::Inactive);
                }
                if step == 25
                    && let Some(edit) = edit.take()
                {
                    hidden_before += u32::from(seen.0.values().any(|e| e.1 && e.0 == USUAL));
                    let port = world.masks.clone();
                    tokio::spawn(async move { port.edit(&cam("cam-a"), edit).await });
                }
                let has_video = step < lost_at || step >= lost_at + back_at;
                if has_video {
                    world.show(0, Some(&shots[usize::try_from(step).unwrap()]));
                }
                tokio::time::sleep(FRAME).await;
                was_loading = seen.hear(&mut world, was_loading, &at).await;
                loading += u32::from(was_loading);
            }
            world.signal_of(source, "cam-a", EventKind::Motion, SignalState::Inactive);
            world.play(&quiet(60)).await; // the longest fate is 27 s, and it began 19 s before this
            let view = world.masks.view(&cam("cam-a")).await.unwrap();
            assert_ne!(
                view.state,
                MaskState::Loading,
                "{at}: the store has answered"
            );
            let is_locked = !user(&view).areas.cells(AreaMark::Locked).is_empty();
            let is_changed = user(&view).areas.revision() == before.revision() + 1;
            assert_eq!(is_changed, fate.is_stored, "{at}");
            let last = next_event(&mut world).await;
            assert_eq!(last == USUAL, !is_locked, "{at}: {last}");
            works += u32::from(last == USUAL);
        }
        world.stop().await;
    }
    assert!(
        loading > 30 && hidden_before > 0 && works > 1,
        "{loading} {hidden_before} {works}"
    );
}
