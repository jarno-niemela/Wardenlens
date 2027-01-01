//! Reading and saving the masks of all cameras, one at a time and after the events (ADR 0017 section 4, #827).
//!
//! The index is one connection behind one lock, and a write there cannot be interrupted. So the masks take turns, and a
//! turn begins only when no event waits to be written: an event that comes later waits for one mask at most. The calls run on the
//! blocking pool ([`SharedIndex::write`]) and give up after 2.5 s.

use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::{Semaphore, SemaphorePermit};
use wardenlens_core::camera::CameraId;
use wardenlens_core::motion::UserAreas;
use wardenlens_index::{AreasRevision, Index, IndexError, MaskAreas, Registration};
use wardenlens_ingest::CancelToken;

use super::super::index::{RequestError, SharedIndex};

/// How often a turn looks whether the events are written. The writer needs some milliseconds for a batch.
const LOOK_AGAIN: Duration = Duration::from_millis(100);
/// Who did not get its turn by then gives up: a save is left to the next slot, a read to its next try.
pub(super) const LONGEST_TURN: Duration = Duration::from_mins(1);

/// Why a mask was not read or saved.
#[derive(Debug, thiserror::Error)]
pub(super) enum StoreError {
    #[error("the camera was removed or shows another view since the service started")]
    OtherView,
    #[error("events were waiting to be stored all the time")]
    EventsFirst,
    /// It hangs in the store, or waits for the events itself.
    #[error("another camera had the turn all the time")]
    NoTurn,
    #[error("the service is stopping")]
    Stopping,
    #[error("the index was in use for too long")]
    InUse,
    #[error("the index call did not finish")]
    Unfinished,
    /// Nothing is written before they are read again.
    #[error("it is not known which areas are stored")]
    AreasNotKnown,
    #[error("the areas were changed in between")]
    Overtaken,
    #[error(transparent)]
    Index(IndexError),
}

impl StoreError {
    /// After a write of the areas: it is known for certain what is stored now, and that is what was there before.
    const fn is_unchanged(&self) -> bool {
        !matches!(
            self,
            Self::Unfinished
                | Self::Index(
                    IndexError::CommitFailed { .. }
                        | IndexError::OutdatedAreas { .. }
                        | IndexError::CorruptMaskRow { .. }
                )
        )
    }
}

impl From<IndexError> for StoreError {
    fn from(error: IndexError) -> Self {
        match error {
            IndexError::CameraNotRegistered => Self::OtherView,
            error => Self::Index(error),
        }
    }
}

impl From<RequestError> for StoreError {
    fn from(error: RequestError) -> Self {
        match error {
            RequestError::Unavailable => Self::InUse,
            RequestError::Failed => Self::Unfinished,
        }
    }
}

/// The areas that a user drew, as they are stored.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Areas {
    None,
    Some(MaskAreas),
    /// There are some, and a part of the picture may be locked. The reason is for the log.
    Unreadable(String),
}

impl Areas {
    /// They, and the number of their last write.
    fn decode(self) -> Result<(UserAreas, AreasRevision), String> {
        match self {
            Self::None => Ok(Default::default()),
            Self::Some(MaskAreas { bytes, revision }) => match UserAreas::from_bytes(&bytes) {
                Ok(areas) => Ok((areas, revision)),
                Err(error) => Err(error.to_string()),
            },
            Self::Unreadable(reason) => Err(reason),
        }
    }
}

/// What is stored of one camera.
#[derive(Debug)]
pub(super) struct Stored {
    /// The learned value, or that its row is damaged.
    pub(super) learned: Result<Option<Vec<u8>>, IndexError>,
    pub(super) areas: Areas,
}

/// The same, as far as this version understands it.
pub(super) struct Known {
    pub(super) learned: Result<Option<Vec<u8>>, IndexError>,
    /// The error is for the log.
    pub(super) areas: Result<UserAreas, String>,
}

pub(super) type Answer<T> = Pin<Box<dyn Future<Output = Result<T, StoreError>> + Send>>;

/// Where the masks are kept. No call blocks its thread.
pub(super) trait MaskStore: Send + Sync {
    fn load(&self, of: &Registration) -> Answer<Stored>;
    fn save(&self, of: &Registration, learned: Vec<u8>) -> Answer<()>;
    /// Replaces the areas if `expected` was the last write of them, in one transaction with that comparison and the one of
    /// the registration.
    fn save_areas(
        &self,
        of: &Registration,
        expected: AreasRevision,
        areas: Vec<u8>,
    ) -> Answer<AreasRevision>;
    /// Whether the camera is still the one of this registration.
    fn is_registered(&self, of: &Registration) -> Answer<bool>;
    /// Whether there is a camera with this id now.
    fn has_camera(&self, id: &CameraId) -> Answer<bool>;
}

/// The table in the index.
pub(super) struct MaskTable(pub(super) SharedIndex);

impl MaskStore for MaskTable {
    fn load(&self, of: &Registration) -> Answer<Stored> {
        let (index, of) = (self.0.clone(), of.clone());
        Box::pin(async move { Ok(index.read(move |index| read(index, &of)).await??) })
    }

    fn save(&self, of: &Registration, learned: Vec<u8>) -> Answer<()> {
        let (index, of) = (self.0.clone(), of.clone());
        let work = move |index: &mut Index| index.save_learned_mask(&of, &learned);
        Box::pin(async move { Ok(index.write(work).await??) })
    }

    fn save_areas(
        &self,
        of: &Registration,
        expected: AreasRevision,
        areas: Vec<u8>,
    ) -> Answer<AreasRevision> {
        let (index, of) = (self.0.clone(), of.clone());
        let work = move |index: &mut Index| index.save_mask_areas(&of, expected, &areas);
        Box::pin(async move { Ok(index.write(work).await??) })
    }

    fn is_registered(&self, of: &Registration) -> Answer<bool> {
        let (index, of) = (self.0.clone(), of.clone());
        Box::pin(async move { Ok(index.read(move |index| index.is_registered(&of)).await??) })
    }

    fn has_camera(&self, id: &CameraId) -> Answer<bool> {
        let (index, id) = (self.0.clone(), id.clone());
        let work = move |index: &Index| index.get_camera(&id, &[]).map(|camera| camera.is_some());
        Box::pin(async move { Ok(index.read(work).await??) })
    }
}

fn read(index: &Index, of: &Registration) -> Result<Stored, IndexError> {
    stored(index.learned_mask(of), index.mask_areas(of))
}

/// Damage to a value is an answer, since reading it again gives the same.
pub(super) fn stored(
    learned: Result<Option<Vec<u8>>, IndexError>,
    areas: Result<Option<MaskAreas>, IndexError>,
) -> Result<Stored, IndexError> {
    let learned = match learned {
        Err(damage @ IndexError::CorruptMaskRow { .. }) => Err(damage),
        learned => Ok(learned?),
    };
    let areas = match areas {
        Ok(None) => Areas::None,
        Ok(Some(areas)) => Areas::Some(areas),
        Err(damage @ IndexError::CorruptMaskRow { .. }) => Areas::Unreadable(damage.to_string()),
        Err(error) => return Err(error),
    };
    Ok(Stored { learned, areas })
}

/// The store as all cameras share it.
#[derive(Clone)]
pub(in super::super) struct Masks {
    store: Arc<dyn MaskStore>,
    one_at_a_time: Arc<Semaphore>,
    /// Whether an event waits to be written.
    has_events: Arc<dyn Fn() -> bool + Send + Sync>,
    stop: CancelToken,
}

impl Masks {
    /// `has_events` is [`events::Service::has_unwritten`](super::super::events::Service::has_unwritten). After `stop`
    /// only [`Place::save_last`] saves.
    pub(in super::super) fn new(
        index: SharedIndex,
        has_events: impl Fn() -> bool + Send + Sync + 'static,
        stop: &CancelToken,
    ) -> Self {
        Self::of(Arc::new(MaskTable(index)), has_events, stop)
    }

    pub(super) fn of(
        store: Arc<dyn MaskStore>,
        has_events: impl Fn() -> bool + Send + Sync + 'static,
        stop: &CancelToken,
    ) -> Self {
        Self {
            store,
            one_at_a_time: Arc::new(Semaphore::new(1)),
            has_events: Arc::new(has_events),
            stop: stop.clone(),
        }
    }

    /// Waits for at most [`LONGEST_TURN`] in all.
    async fn turn(&self) -> Result<SemaphorePermit<'_>, StoreError> {
        let mut missing = StoreError::NoTurn;
        let turn = async {
            // Nobody closes the semaphore, so this error never comes.
            let turn = self.one_at_a_time.acquire().await;
            let turn = turn.map_err(|_| StoreError::NoTurn)?;
            missing = StoreError::EventsFirst;
            while (self.has_events)() {
                tokio::time::sleep(LOOK_AGAIN).await;
            }
            Ok(turn)
        };
        let turn = tokio::time::timeout(LONGEST_TURN, turn).await;
        turn.unwrap_or(Err(missing))
    }

    async fn load(&self, of: &Registration) -> Result<Stored, StoreError> {
        let _turn = self.turn().await?;
        self.store.load(of).await
    }

    /// A turn to save, unless the service stops.
    async fn turn_to_save(&self) -> Result<SemaphorePermit<'_>, StoreError> {
        tokio::select! {
            biased;
            () = self.stop.cancelled() => Err(StoreError::Stopping),
            turn = self.turn() => turn,
        }
    }

    /// Whether there is a camera with this id now, whatever its registration is.
    pub(super) async fn has_camera(&self, id: &CameraId) -> Result<bool, StoreError> {
        self.store.has_camera(id).await
    }

    pub(super) async fn is_registered(&self, of: &Registration) -> Result<bool, StoreError> {
        self.store.is_registered(of).await
    }
}

/// The two values of one camera in the store. Whoever writes the areas does it through this, one after the other.
#[derive(Clone)]
pub(super) struct Place {
    masks: Masks,
    of: Registration,
    areas: Arc<AreasThere>,
}

/// What is known of the stored areas of one camera.
struct AreasThere {
    one_writer: Semaphore,
    /// `None`: it is not known what is stored, so nothing is written until it is read. Only whoever has the permit
    /// changes it.
    written: Mutex<Option<Written>>,
}

impl AreasThere {
    async fn turn(&self) -> Result<SemaphorePermit<'_>, StoreError> {
        // Nobody closes the semaphore, so this error never comes.
        let turn = self.one_writer.acquire().await;
        turn.map_err(|_| StoreError::AreasNotKnown)
    }

    fn written(&self) -> Option<Written> {
        *self.written.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set(&self, written: Option<Written>) {
        *self.written.lock().unwrap_or_else(PoisonError::into_inner) = written;
    }
}

/// The areas as they were written last.
#[derive(Clone, Copy)]
struct Written {
    number: AreasRevision,
    /// The edits of users in them ([`UserAreas::revision`]).
    edits: u64,
}

impl Place {
    pub(super) fn new((masks, of): (Masks, Registration)) -> Self {
        let areas = Arc::new(AreasThere {
            one_writer: Semaphore::new(1),
            written: Mutex::new(None),
        });
        Self { masks, of, areas }
    }

    /// What a page has to name when it changes areas with so many edits. It is never the same again after
    /// `learn-again`, or for another camera under the id.
    pub(super) fn revision(&self, areas: &UserAreas) -> String {
        format!("{}-{}", self.view(), areas.revision())
    }

    /// The name of the view of the camera. Another one after `learn-again`, and for another camera under the id.
    pub(super) fn view(&self) -> String {
        format!("{:016x}", self.of.number())
    }

    /// Whether the last write of the areas left it open what is stored. Not while one is under way.
    pub(super) fn is_unsure(&self) -> bool {
        let turn = self.areas.one_writer.try_acquire();
        turn.is_ok() && self.areas.written().is_none()
    }

    /// Reads both values. The areas can be written from then on, if they can be read.
    pub(super) async fn load(&self) -> Result<Known, StoreError> {
        let Stored { learned, areas } = self.masks.load(&self.of).await?;
        // Not before: a save that has the turn of all cameras waits for this one.
        let _turn = self.areas.turn().await?;
        let areas = areas.decode().map(|(areas, number)| {
            let edits = areas.revision();
            self.areas.set(Some(Written { number, edits }));
            areas
        });
        Ok(Known { learned, areas })
    }

    /// Saves at the end of a slot, in turn. The `areas` go first, because every mark in them is applied again to what was
    /// learned. If an edit was stored meanwhile, they are out of date and left out.
    ///
    /// Once the store has begun, the caller must wait for the answer before it saves again: the write cannot be called back,
    /// and would replace the newer mask.
    pub(super) async fn save(
        &self,
        areas: Option<UserAreas>,
        learned: Vec<u8>,
    ) -> Result<(), StoreError> {
        let _turn = self.masks.turn_to_save().await?;
        self.save_last(areas, learned).await
    }

    /// The same without a turn, for the stop: the events are written, and the judges are asked one after the other.
    pub(super) async fn save_last(
        &self,
        areas: Option<UserAreas>,
        learned: Vec<u8>,
    ) -> Result<(), StoreError> {
        if let Some(areas) = areas {
            match self.write(&areas, areas.revision()).await {
                Ok(()) | Err(StoreError::Overtaken) => {}
                Err(error) => return Err(error),
            }
        }
        self.masks.store.save(&self.of, learned).await
    }

    /// Stores the areas after the edit of a user, without a turn, because somebody waits for it.
    pub(super) async fn save_edit(&self, areas: &UserAreas) -> Result<(), StoreError> {
        self.write(areas, areas.revision().saturating_sub(1)).await
    }

    /// Writes the areas if the stored ones have so many edits.
    async fn write(&self, areas: &UserAreas, edits: u64) -> Result<(), StoreError> {
        let _turn = self.areas.turn().await?;
        let before = self.areas.written().ok_or(StoreError::AreasNotKnown)?;
        if before.edits != edits {
            return Err(StoreError::Overtaken);
        }
        self.areas.set(None); // until there is an answer
        let store = &self.masks.store;
        let write = store.save_areas(&self.of, before.number, areas.to_bytes());
        match write.await {
            Ok(number) => {
                let edits = areas.revision();
                self.areas.set(Some(Written { number, edits }));
                Ok(())
            }
            Err(error) => {
                if error.is_unchanged() {
                    self.areas.set(Some(before));
                }
                Err(error)
            }
        }
    }
}
