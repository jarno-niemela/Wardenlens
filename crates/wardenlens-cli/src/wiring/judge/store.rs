//! Reading and saving the masks of all cameras, one at a time and after the events (ADR 0017 section 4, #827).
//!
//! The index is one connection behind one lock, and a write there cannot be interrupted. So the masks take turns, and a
//! turn begins only when no event waits to be written: an event that comes later waits for one mask at most. The calls run on the
//! blocking pool ([`SharedIndex::write`]) and give up after 2.5 s.

use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Semaphore, SemaphorePermit};
use wardenlens_index::{Index, IndexError, Registration};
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
    #[error(transparent)]
    Index(IndexError),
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

/// The areas that a user drew, as far as they are understood: not at all before #920.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Areas {
    None,
    /// There are some, and a part of the picture may be locked. The reason is for the log.
    Unknown(String),
}

/// What is stored of one camera.
#[derive(Debug)]
pub(super) struct Stored {
    /// The learned value, or that its row is damaged.
    pub(super) learned: Result<Option<Vec<u8>>, IndexError>,
    pub(super) areas: Areas,
}

pub(super) type Answer<T> = Pin<Box<dyn Future<Output = Result<T, StoreError>> + Send>>;

/// Where the masks are kept. No call blocks its thread.
pub(super) trait MaskStore: Send + Sync {
    fn load(&self, of: &Registration) -> Answer<Stored>;
    fn save(&self, of: &Registration, learned: Vec<u8>) -> Answer<()>;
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
}

fn read(index: &Index, of: &Registration) -> Result<Stored, IndexError> {
    stored(
        index.learned_mask(of),
        index.mask_areas(of).map(|areas| areas.is_some()),
    )
}

/// Damage to a value is an answer, since reading it again gives the same. `has_areas` tells whether there are any.
pub(super) fn stored(
    learned: Result<Option<Vec<u8>>, IndexError>,
    has_areas: Result<bool, IndexError>,
) -> Result<Stored, IndexError> {
    let learned = match learned {
        Err(damage @ IndexError::CorruptMaskRow { .. }) => Err(damage),
        learned => Ok(learned?),
    };
    let areas = match has_areas {
        Ok(false) => Areas::None,
        Ok(true) => Areas::Unknown("this version cannot read them".to_owned()),
        Err(damage @ IndexError::CorruptMaskRow { .. }) => Areas::Unknown(damage.to_string()),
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
    /// only [`save_last`](Self::save_last) saves.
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

    pub(super) async fn load(&self, of: &Registration) -> Result<Stored, StoreError> {
        let _turn = self.turn().await?;
        self.store.load(of).await
    }

    /// Once the store has begun, the caller must wait for the answer before it saves again: the write cannot be called back,
    /// and would replace the newer mask.
    pub(super) async fn save(&self, of: &Registration, learned: Vec<u8>) -> Result<(), StoreError> {
        let _turn = tokio::select! {
            biased;
            () = self.stop.cancelled() => return Err(StoreError::Stopping),
            turn = self.turn() => turn?,
        };
        self.store.save(of, learned).await
    }

    /// Saves without a turn, for the stop: the events are written, and the judges are asked one after the other.
    pub(super) async fn save_last(
        &self,
        of: &Registration,
        learned: Vec<u8>,
    ) -> Result<(), StoreError> {
        self.store.save(of, learned).await
    }
}
