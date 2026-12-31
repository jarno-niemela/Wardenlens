//! Attacks on the time in which nobody knows what is stored, with the real judge, engine and index (#920).

use std::sync::atomic::{AtomicU32, Ordering};

use wardenlens_core::motion::{AreaMark, FilterSwitch, MaskError, MaskState, MotionMasks as _};
use wardenlens_index::{AreasRevision, IndexError};

use super::super::store::{Answer, StoreError, Stored};
use super::areas_920::{edit_of, user};
use super::*;

/// The table. The first change is stored and its answer is lost; whoever reads after that waits.
struct Forgets {
    table: MaskTable,
    writes: AtomicU32,
    loads: AtomicU32,
}

impl MaskStore for Forgets {
    fn load(&self, of: &Registration) -> Answer<Stored> {
        if self.loads.fetch_add(1, Ordering::SeqCst) == 0 {
            return self.table.load(of);
        }
        Box::pin(std::future::pending())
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
        let write = self.table.save_areas(of, expected, areas);
        let is_lost = self.writes.fetch_add(1, Ordering::SeqCst) == 0;
        Box::pin(async move {
            let number = write.await?;
            let (op, code) = ("save mask areas", None);
            if is_lost {
                return Err(StoreError::Index(IndexError::CommitFailed { op, code }));
            }
            Ok(number)
        })
    }

    fn is_registered(&self, of: &Registration) -> Answer<bool> {
        self.table.is_registered(of)
    }

    fn has_camera(&self, id: &CameraId) -> Answer<bool> {
        self.table.has_camera(id)
    }
}

/// The plant has moved, a lock of its place got no answer, and nobody knows what is stored. An event that opens now, at once or
/// after some quiet frames, is not filtered by what the mask was before.
#[tokio::test(start_paused = true)]
async fn an_event_that_opens_while_the_areas_are_not_known_is_not_filtered() {
    let mut wrong = Vec::new();
    for still in [0, 1, 5, 10] {
        let base = Base::new();
        let of = base.registration("cam-a").await;
        base.save(&of, &learned()).await;
        let store = Forgets {
            table: MaskTable(base.index.clone()),
            writes: AtomicU32::new(0),
            loads: AtomicU32::new(0),
        };
        let cameras = vec![("cam-a", MotionMask::new(), Some(of))];
        let policy = EnginePolicy::default();
        let mut world = World::on(base, cameras, policy, Some(Arc::new(store))).await;
        world.play(&quiet(20)).await;
        world.play(&plant(20)).await;
        let page = world.masks.view(&cam("cam-a")).await.unwrap();
        let edit = wardenlens_core::motion::MaskEdit {
            revision: user(&page).revision.clone(),
            areas: edit_of(&[(AreaMark::Locked, area(3, 8, 8, 7))], FilterSwitch::On),
            by: "user 7".to_owned(),
        };
        let unknown = world.masks.edit(&cam("cam-a"), edit).await;
        assert_eq!(unknown, Err(MaskError::NotKnownYet));
        world.play(&quiet(still)).await;
        let state = world.masks.view(&cam("cam-a")).await.unwrap().state;
        assert_eq!(
            state,
            MaskState::Loading,
            "it is told that nothing is filtered"
        );
        world.starts();
        world.play(&quiet(3)).await;
        let told = world.told().await;
        assert_ne!(told, [], "there is an event");
        let state = world.masks.view(&cam("cam-a")).await.unwrap().state;
        assert_eq!(state, MaskState::Loading);
        if told.iter().any(|t| t.2 == USUAL) {
            wrong.push((still, told));
        }
    }
    assert_eq!(wrong, [], "filtered while loading");
}
