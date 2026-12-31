//! Attacks on the edits of a user: seeded runs of edits, slots, failures and restarts against a table with real
//! compare-and-swap (#920).

use wardenlens_core::motion::{AreaMark, FilterSwitch, MaskEdit, MaskError, MaskState};

use super::super::super::edit::{Asked, Look, Waiter};
use super::super::super::port::LIMIT;
use super::super::areas_920::{edit_of, user};
use super::*;

/// How the next write of the areas ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fate {
    /// Refused before anything was written.
    Refused,
    /// The answer is lost; the write is there, or not.
    Lost(bool),
    /// It takes this long.
    Slow(Duration),
}

#[derive(Default)]
struct Table {
    learned: Mutex<Option<Vec<u8>>>,
    areas: Mutex<Option<MaskAreas>>,
    fates: Mutex<VecDeque<Fate>>,
    /// Every state of the areas that was committed.
    commits: Mutex<Vec<UserAreas>>,
}

#[derive(Clone, Default)]
struct OnTable(Arc<Table>);

impl OnTable {
    fn areas(&self) -> UserAreas {
        let stored = self.0.areas.lock().unwrap().clone();
        stored.map_or_else(UserAreas::default, |a| {
            UserAreas::from_bytes(&a.bytes).unwrap()
        })
    }

    /// The revisions that were committed.
    fn numbers(&self) -> Vec<u64> {
        let commits = self.0.commits.lock().unwrap();
        commits.iter().map(UserAreas::revision).collect()
    }
}

impl MaskStore for OnTable {
    fn load(&self, _of: &Registration) -> Answer<Stored> {
        let table = Arc::clone(&self.0);
        Box::pin(async move {
            let areas = table.areas.lock().unwrap().clone();
            Ok(Stored {
                learned: Ok(table.learned.lock().unwrap().clone()),
                areas: areas.map_or(Areas::None, Areas::Some),
            })
        })
    }

    fn save(&self, _of: &Registration, learned: Vec<u8>) -> Answer<()> {
        let table = Arc::clone(&self.0);
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            *table.learned.lock().unwrap() = Some(learned);
            Ok(())
        })
    }

    fn save_areas(
        &self,
        _of: &Registration,
        expected: AreasRevision,
        areas: Vec<u8>,
    ) -> Answer<AreasRevision> {
        let table = Arc::clone(&self.0);
        Box::pin(async move {
            let fate = table.fates.lock().unwrap().pop_front();
            tokio::time::sleep(Duration::from_millis(20)).await;
            match fate {
                Some(Fate::Refused) => return Err(in_use()),
                Some(Fate::Lost(false)) => return Err(StoreError::Unfinished),
                Some(Fate::Slow(time)) => tokio::time::sleep(time).await,
                _ => {}
            }
            let next = {
                let mut stored = table.areas.lock().unwrap();
                let current = stored
                    .as_ref()
                    .map_or(AreasRevision::default(), |a| a.revision);
                if current != expected {
                    return Err(StoreError::Index(IndexError::OutdatedAreas { current }));
                }
                let revision = AreasRevision::new(current.get() + 1);
                let decoded = UserAreas::from_bytes(&areas).unwrap();
                table.commits.lock().unwrap().push(decoded);
                *stored = Some(MaskAreas {
                    bytes: areas,
                    revision,
                });
                revision
            };
            if fate == Some(Fate::Lost(true)) {
                return Err(StoreError::Unfinished);
            }
            Ok(next)
        })
    }

    fn is_registered(&self, _of: &Registration) -> Answer<bool> {
        Box::pin(async { Ok(true) })
    }

    fn has_camera(&self, _id: &CameraId) -> Answer<bool> {
        Box::pin(async { Ok(true) })
    }
}

async fn desk_on(table: &OnTable) -> Desk {
    let masks = Masks::of(Arc::new(table.clone()), || false, &CancelToken::new());
    let mut desk = Desk::of(masks).await;
    desk.serve(FRAME).await;
    desk
}

fn asks(desk: &Desk, areas: wardenlens_core::motion::AreasEdit) -> (Asked, Waiter) {
    let view = desk.kept.view(None, None).unwrap();
    Asked::new(MaskEdit {
        revision: user(&view).revision.clone(),
        areas,
        by: "user 7".to_owned(),
    })
}

impl Desk {
    /// As the keeper does it: whoever waits is told.
    async fn serve(&mut self, time: Duration) {
        let end = Instant::now() + time;
        while let Ok(done) = tokio::time::timeout_at(end, self.kept.job()).await {
            if let Some(ended) = self.kept.take(done) {
                ended.tell(|| self.kept.view(None, None));
            }
        }
    }

    /// The judge uses the areas that are stored.
    fn uses(&self, after: &UserAreas, at: &str) {
        let used = self.kept.usable().areas();
        assert_ne!(
            self.kept.view(None, None).unwrap().state,
            MaskState::Loading
        );
        for mark in [AreaMark::Added, AreaMark::Removed, AreaMark::Locked] {
            assert_eq!(used.cells(mark), after.cells(mark), "{at} {mark:?}");
        }
        assert_eq!(used.filter(), after.filter(), "{at}");
        assert_eq!(used.revision(), after.revision(), "{at}");
    }

    /// One edit, as a page makes it that has just read.
    async fn edits(&mut self, areas: wardenlens_core::motion::AreasEdit) -> Look {
        let (asked, caller) = asks(self, areas);
        self.kept.begin(asked);
        let answer = tokio::spawn(caller.answer(LIMIT));
        self.serve(LIMIT + FRAME).await;
        answer.await.unwrap()
    }
}

/// The plant is learned now, and with it is noted that nobody has seen it. The write of that note ends without an answer and is
/// not there. The camera goes on, so the note is still told and stored with the next slot.
#[tokio::test(start_paused = true)]
async fn a_new_place_is_still_new_when_the_write_of_it_is_lost() {
    for fate in [Fate::Refused, Fate::Lost(true), Fate::Lost(false)] {
        let table = OnTable::default();
        *table.0.learned.lock().unwrap() = Some(almost_learned().to_bytes());
        let mut desk = desk_on(&table).await;
        table.0.fates.lock().unwrap().push_back(fate);
        desk.show(true);
        assert!(!desk.kept.mask().new_cells(Mode::Day).is_empty());
        desk.serve(SLOT).await;
        assert_eq!(desk.kept.text(Mode::Day), "active", "{fate:?}");
        assert!(
            !desk.kept.mask().new_cells(Mode::Day).is_empty(),
            "{fate:?}: a place is filtered and no admin is ever told"
        );
        desk.show(false);
        desk.serve(SLOT).await;
        assert_eq!(&table.areas(), desk.kept.mask().areas());
    }
}

/// A write hangs for longer than the caller waits, who is told that nobody knows. Nothing is filtered in the place he locked
/// until somebody knows.
#[tokio::test(start_paused = true)]
async fn after_not_known_yet_nothing_is_filtered_until_the_write_has_ended() {
    let table = OnTable::default();
    *table.0.learned.lock().unwrap() = Some(learned().to_bytes());
    let mut desk = desk_on(&table).await;
    let slow = Fate::Slow(Duration::from_secs(60));
    table.0.fates.lock().unwrap().push_back(slow);
    let answer = desk
        .edits(edit_of(
            &[(AreaMark::Locked, area(3, 8, 8, 7))],
            FilterSwitch::On,
        ))
        .await;
    assert_eq!(answer, Err(MaskError::NotKnownYet));
    let filtered = desk.kept.usable().area(Mode::Day);
    desk.serve(SLOT).await;
    assert!(desk.kept.usable().area(Mode::Day).is_empty());
    assert!(filtered.is_empty(), "{} cells", filtered.len());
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

    fn edit(&mut self) -> wardenlens_core::motion::AreasEdit {
        let filter = if self.roll(3) == 0 {
            FilterSwitch::Off
        } else {
            FilterSwitch::On
        };
        let marks = [AreaMark::Added, AreaMark::Removed, AreaMark::Locked];
        // Three places that never overlap, one of them that of the plant.
        let places = [area(3, 8, 8, 7), area(15, 2, 3, 3), area(24, 18, 4, 2)];
        let marks: Vec<_> = places
            .into_iter()
            .filter_map(|place| {
                let mark = marks.get(usize::try_from(self.roll(4)).unwrap())?;
                Some((*mark, place))
            })
            .collect();
        edit_of(&marks, filter)
    }

    fn fate(&mut self) -> Option<Fate> {
        Some(match self.roll(8) {
            0 => Fate::Refused,
            1 => Fate::Lost(true),
            2 => Fate::Lost(false),
            3 => Fate::Slow(Duration::from_secs(1 + self.roll(8))),
            _ => return None,
        })
    }
}

/// Edits with every end that the store can give them, callers that leave, slots in between, stops and crashes. After each step
/// the answer is true, and what the judge uses is what is stored.
#[tokio::test(start_paused = true)]
async fn whatever_becomes_of_the_writes_the_judge_uses_what_is_stored_and_every_answer_is_true() {
    let mut seen = std::collections::BTreeMap::<String, u32>::new();
    for seed in 0..12 {
        let mut dice = Dice(seed * 7919 + 1);
        let table = OnTable::default();
        *table.0.learned.lock().unwrap() = Some(almost_learned().to_bytes());
        let mut desk = desk_on(&table).await;
        for step in 0..14 {
            let at = format!("seed {seed} step {step}");
            let log = ThreadLog::start();
            let before = table.areas();
            let edit = dice.edit();
            table.0.fates.lock().unwrap().extend(dice.fate());
            let (asked, caller) = asks(&desk, edit.clone());
            desk.kept.begin(asked);
            if dice.roll(3) == 0 {
                desk.show(true); // a slot ends while it is written
            }
            let is_gone = dice.roll(4) == 0;
            let answer = if is_gone {
                drop(caller);
                None
            } else {
                Some(tokio::spawn(caller.answer(LIMIT)))
            };
            desk.serve(Duration::from_secs(30)).await;
            let answer = match answer {
                Some(answer) => Some(answer.await.unwrap()),
                None => None,
            };
            let after = table.areas();
            let is_stored = after.revision() == before.revision() + 1;
            assert!(is_stored || after.revision() == before.revision(), "{at}");
            let name = match &answer {
                None => "gone".to_owned(),
                Some(Ok(view)) => {
                    assert!(is_stored, "{at}");
                    if view.state != MaskState::Loading {
                        assert_eq!(user(view).areas.revision(), after.revision(), "{at}");
                    }
                    "ok".to_owned()
                }
                Some(Err(error)) => {
                    let may_be_stored = *error == MaskError::NotKnownYet;
                    assert!(!is_stored || may_be_stored, "{at}: {error:?}");
                    format!("{error:?} {is_stored}")
                }
            };
            *seen.entry(name).or_default() += 1;
            let lines = log.matching(CHANGED).len();
            assert_eq!(lines, usize::from(is_stored), "{at}: {}", log.text());
            desk.uses(&after, &at);
            table.0.fates.lock().unwrap().clear();
            match dice.roll(5) {
                0 => {
                    desk.kept.finish(soon()).await;
                    desk = desk_on(&table).await;
                    assert_eq!(desk.kept.usable().areas(), &table.areas(), "{at}: stop");
                }
                1 => {
                    drop(desk);
                    desk = desk_on(&table).await;
                }
                _ => {}
            }
        }
        let numbers = table.numbers();
        assert!(numbers.is_sorted(), "{numbers:?}");
    }
    for name in [
        "ok",
        "gone",
        "Unavailable false",
        "NotKnownYet true",
        "NotKnownYet false",
    ] {
        assert!(seen.get(name).is_some_and(|n| *n > 2), "{name}: {seen:?}");
    }
}

const CHANGED: &[&str] = &["INFO", "camera=cam-a ", "the motion mask was changed"];

/// A stop at every moment of a change: what the caller was told, and what the next start uses, agree.
#[tokio::test(start_paused = true)]
async fn a_stop_at_any_moment_of_a_change_never_contradicts_its_answer() {
    for fate in [
        None,
        Some(Fate::Refused),
        Some(Fate::Lost(true)),
        Some(Fate::Lost(false)),
    ] {
        for wait in [0, 10, 19, 20, 21, 40, 60] {
            let table = OnTable::default();
            *table.0.learned.lock().unwrap() = Some(learned().to_bytes());
            let mut desk = desk_on(&table).await;
            table.0.fates.lock().unwrap().extend(fate);
            let removed = [(AreaMark::Removed, area(3, 8, 8, 7))];
            let (asked, caller) = asks(&desk, edit_of(&removed, FilterSwitch::On));
            let answer = tokio::spawn(caller.answer(LIMIT));
            desk.kept.begin(asked);
            desk.serve(Duration::from_millis(wait)).await;
            desk.kept.finish(soon()).await;
            let answer = answer.await.unwrap();
            let is_stored = table.areas().revision() == 1;
            match answer {
                Ok(_) => assert!(is_stored),
                Err(MaskError::NotKnownYet) => {}
                Err(error) => assert!(!is_stored, "{fate:?} {wait}: {error:?}"),
            }
            let desk = desk_on(&table).await;
            assert_eq!(desk.kept.usable().area(Mode::Day).is_empty(), is_stored);
        }
    }
}
