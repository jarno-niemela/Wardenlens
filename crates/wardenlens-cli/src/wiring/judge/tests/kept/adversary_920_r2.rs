//! The mark "new" over writes that are lost one after the other, and over a change that takes the place away (#920, round 2).

use wardenlens_core::motion::{AreaMark, FilterSwitch, MaskEdit};

use super::super::super::edit::Asked;
use super::super::areas_920::{edit_of, user};
use super::*;

/// Keeps what is stored. The next writes are lost, each stored or not.
#[derive(Default)]
struct Loses {
    learned: Mutex<Option<Vec<u8>>>,
    areas: Mutex<Option<MaskAreas>>,
    lost: Mutex<VecDeque<bool>>,
}

impl MaskStore for Arc<Loses> {
    fn load(&self, _of: &Registration) -> Answer<Stored> {
        let areas = self.areas.lock().unwrap().clone();
        let stored = Stored {
            learned: Ok(self.learned.lock().unwrap().clone()),
            areas: areas.map_or(Areas::None, Areas::Some),
        };
        Box::pin(async move { Ok(stored) })
    }

    fn save(&self, _of: &Registration, learned: Vec<u8>) -> Answer<()> {
        *self.learned.lock().unwrap() = Some(learned);
        Box::pin(async { Ok(()) })
    }

    fn save_areas(
        &self,
        _of: &Registration,
        expected: AreasRevision,
        bytes: Vec<u8>,
    ) -> Answer<AreasRevision> {
        let lost = self.lost.lock().unwrap().pop_front();
        let revision = AreasRevision::new(expected.get() + 1);
        if lost != Some(false) {
            let mut areas = self.areas.lock().unwrap();
            assert_eq!(
                areas.as_ref().map_or(0, |a| a.revision.get()),
                expected.get()
            );
            *areas = Some(MaskAreas { bytes, revision });
        }
        let answer = lost.map_or(Ok(revision), |_| Err(StoreError::Unfinished));
        Box::pin(async move { answer })
    }

    fn is_registered(&self, _of: &Registration) -> Answer<bool> {
        Box::pin(async { Ok(true) })
    }

    fn has_camera(&self, _id: &CameraId) -> Answer<bool> {
        Box::pin(async { Ok(true) })
    }
}

async fn desk_on(store: &Arc<Loses>) -> Desk {
    let masks = Masks::of(Arc::new(Arc::clone(store)), || false, &CancelToken::new());
    let mut desk = Desk::of(masks).await;
    desk.wait(FRAME).await;
    desk
}

/// `Removed` and `Locked` take the news away, an `Added` or no mark leaves it; whether the slot's own write was lost before, and
/// whether that of the change is, makes no difference. The next start says the same.
#[tokio::test(start_paused = true)]
async fn a_lost_write_neither_forgets_nor_revives_what_is_new() {
    for lost in [
        vec![],
        vec![false],
        vec![true],
        vec![false, false],
        vec![false, true],
        vec![true, true],
    ] {
        for mark in [
            None,
            Some(AreaMark::Added),
            Some(AreaMark::Removed),
            Some(AreaMark::Locked),
        ] {
            let store = Arc::new(Loses::default());
            *store.learned.lock().unwrap() = Some(almost_learned().to_bytes());
            let mut desk = desk_on(&store).await;
            store.lost.lock().unwrap().extend(lost.clone());
            desk.slot(true).await;
            assert!(
                !desk.kept.mask().new_cells(Mode::Day).is_empty(),
                "{lost:?}"
            );
            let marks: Vec<_> = mark
                .map(|mark| (mark, area(3, 8, 8, 7)))
                .into_iter()
                .collect();
            // One attempt may be lost and not stored; a person tries again then.
            for _ in 0..3 {
                let view = desk.kept.view(None, None).unwrap();
                if user(&view).areas.revision() == 1 {
                    break;
                }
                let (asked, _caller) = Asked::new(MaskEdit {
                    revision: user(&view).revision.clone(),
                    areas: edit_of(&marks, FilterSwitch::On),
                    by: "user 7".to_owned(),
                });
                desk.kept.begin(asked);
                desk.wait(FRAME).await;
            }
            desk.slot(false).await;
            let is_new = !matches!(mark, Some(AreaMark::Removed | AreaMark::Locked));
            let told = !desk.kept.mask().new_cells(Mode::Day).is_empty();
            assert_eq!(told, is_new, "{lost:?} {mark:?}");
            assert!(store.lost.lock().unwrap().is_empty());
            let areas = desk.kept.mask().areas().clone();
            assert_eq!(areas.revision(), 1);
            desk.kept.finish(soon()).await;
            let desk = desk_on(&store).await;
            assert_eq!(
                desk.kept.usable().areas(),
                &areas,
                "{lost:?} {mark:?}: after a restart"
            );
        }
    }
}
