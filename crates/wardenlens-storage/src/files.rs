//! The core [`SegmentFiles`] port, implemented with the handles of the storage loop
//! (ADR 0005 sections 7 and 11), and the `core::mp4box` byte source over a `Read + Seek` handle.

use std::any::Any;
use std::cell::RefCell;
use std::fs::File;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::sync::Arc;

use wardenlens_core::mp4box::{ByteSource, SourceError};
use wardenlens_core::storage::{
    IndexedSegment, OpenedSegment, SegmentFiles, SegmentId, SegmentIndex, SegmentOpenError, Tier,
};
use wardenlens_fsutil::{FsError, RootDir};

use crate::fs::ArchiveSlot;
use crate::index::{Rel, SharedIndex};

/// The index lookup of a download could not answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LookupError {
    /// No lookup permit or no lock was free by the deadline (a wedged index): the download
    /// answers `503` with `Retry-After`.
    Unavailable,
    /// Any other failure, without detail (SEC-6).
    Failed,
}

/// Where a download reads its segment row (#420). The request path must reach the index through
/// the caller's lookup permits and timed lock, with a deadline (ADR 0007 section 9, ADR 0009
/// section 7), never through the background handle's bare lock. [`Storage::open_on`], the
/// service's constructor, therefore **requires** one and returns a [`RequestFiles`].
///
/// The call runs on a blocking thread (the API calls `open_segment` there), so it may wait.
/// One `open_segment` may call it twice (the re-read after `ENOENT`); an implementation that
/// keeps a deadline takes it from [`scoped_budget`], so that the two calls share one deadline
/// and a download never waits for the index longer than one.
///
/// [`Storage::open_on`]: crate::Storage::open_on
pub trait SegmentLookup: std::fmt::Debug + Send + Sync {
    /// The row of `id`, or `None` when there is none.
    ///
    /// # Errors
    /// [`LookupError::Unavailable`] at the deadline, [`LookupError::Failed`] otherwise.
    fn get(&self, id: SegmentId) -> Result<Option<IndexedSegment>, LookupError>;
}

impl<T: SegmentLookup + ?Sized> SegmentLookup for Arc<T> {
    fn get(&self, id: SegmentId) -> Result<Option<IndexedSegment>, LookupError> {
        (**self).get(id)
    }
}

type Stored = Option<Box<dyn Any>>;

thread_local! {
    /// `None`: no `open_segment` is running on this thread; `Some(None)`: one is, and no lookup
    /// has started a budget yet; `Some(Some(b))`: the budget its first lookup started.
    static SCOPE: RefCell<Option<Stored>> = const { RefCell::new(None) };
}

/// The budget (an absolute deadline in the lookup's own clock) of the `open_segment` running on
/// this thread: the first call of the lookup starts it with `start`, every later call of the
/// same `open_segment` gets the same value back. Outside an `open_segment` (or when `D` is not
/// the type that was stored) it is simply `start()`, a fresh budget.
pub fn scoped_budget<D: Copy + 'static>(start: impl FnOnce() -> D) -> D {
    let stored = SCOPE
        .try_with(|s| {
            s.borrow()
                .as_ref()
                .and_then(|inner| inner.as_ref())
                .and_then(|b| b.downcast_ref::<D>().copied())
        })
        .ok()
        .flatten();
    if let Some(d) = stored {
        return d;
    }
    let d = start();
    // Only inside a scope with nothing stored does this keep it.
    let _ = SCOPE.try_with(|s| {
        if let Some(inner @ None) = s.borrow_mut().as_mut() {
            *inner = Some(Box::new(d));
        }
    });
    d
}

/// Marks the thread as inside one `open_segment`; dropping it restores the enclosing state.
pub(crate) struct LookupScope(Option<Stored>);

impl LookupScope {
    pub(crate) fn enter() -> Self {
        // The state before: restored on drop (a nested scope neither sees nor clobbers it).
        Self(SCOPE.try_with(|s| s.replace(Some(None))).unwrap_or(None))
    }
}

impl Drop for LookupScope {
    fn drop(&mut self) {
        let before = self.0.take();
        let _ = SCOPE.try_with(|s| *s.borrow_mut() = before);
    }
}

/// The row source of [`StorageFiles`]: the storage loop's own handle, the background caller's
/// bare lock with no deadline. Not for the request path.
struct DirectLookup<I>(SharedIndex<I>);

impl<I> std::fmt::Debug for DirectLookup<I> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DirectLookup { .. }")
    }
}

impl<I> Clone for DirectLookup<I> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<I: SegmentIndex + Send> SegmentLookup for DirectLookup<I> {
    fn get(&self, id: SegmentId) -> Result<Option<IndexedSegment>, LookupError> {
        self.0.get(id).map_err(|_| LookupError::Failed)
    }
}

/// What both file ports share: a row source and the two roots.
#[derive(Debug, Clone)]
struct Opener<L> {
    lookup: L,
    hot: Arc<RootDir>,
    archive: Arc<ArchiveSlot>,
}

fn io_kind(e: &FsError) -> SegmentOpenError {
    let kind = match e {
        FsError::NotRegular => ErrorKind::InvalidData,
        other => other.errno().map_or(ErrorKind::Other, |n| {
            std::io::Error::from_raw_os_error(n.raw_os_error()).kind()
        }),
    };
    SegmentOpenError::Io { kind }
}

impl<L: SegmentLookup> Opener<L> {
    fn row(&self, id: SegmentId) -> Result<IndexedSegment, SegmentOpenError> {
        match self.lookup.get(id) {
            Ok(Some(row)) => Ok(row),
            Ok(None) => Err(SegmentOpenError::NotFound),
            Err(LookupError::Unavailable) => Err(SegmentOpenError::IndexUnavailable),
            Err(LookupError::Failed) => Err(SegmentOpenError::Io {
                kind: ErrorKind::Other,
            }),
        }
    }

    /// Open the file of the tier the row names. A missing file is `NotFound` here; only
    /// [`open_segment`](Self::open_segment) knows whether that is final.
    fn open_tier(&self, row: &IndexedSegment) -> Result<OpenedSegment<File>, SegmentOpenError> {
        let rel = Rel::of(row).ok_or(SegmentOpenError::Io {
            kind: ErrorKind::InvalidData,
        })?;
        let root = match row.tier {
            Tier::Hot => Arc::clone(&self.hot),
            Tier::Archive => self
                .archive
                .get()
                .ok_or(SegmentOpenError::ArchiveUnavailable)?,
            _ => {
                return Err(SegmentOpenError::Io {
                    kind: ErrorKind::Unsupported,
                });
            }
        };
        match root.open_read(&rel.comps()) {
            Ok(r) => OpenedSegment::from_handle(r.file, row.tier),
            Err(e) if e.is_not_found() => Err(SegmentOpenError::NotFound),
            Err(e) => Err(io_kind(&e)),
        }
    }

    fn open_segment(&self, id: SegmentId) -> Result<OpenedSegment<File>, SegmentOpenError> {
        // The two row reads of one open share one lookup budget (`scoped_budget`).
        let _scope = LookupScope::enter();
        let row = self.row(id)?;
        match self.open_tier(&row) {
            Err(SegmentOpenError::NotFound) => {}
            other => return other,
        }
        // ENOENT: the move may have finished between the row read and the open. Re-read the row
        // once; open the other tier only if it changed; never loop.
        let again = self.row(id)?;
        if again.tier == row.tier {
            return Err(SegmentOpenError::NotFound);
        }
        self.open_tier(&again)
    }
}

/// Opens segment files for tools and tests, with the storage loop's own index handle (the bare
/// lock, no deadline). **Not for the request path:** the service builds [`RequestFiles`] with
/// `Storage::open_on`, which cannot be called without a [`SegmentLookup`].
#[derive(Debug)]
pub struct StorageFiles<I> {
    opener: Opener<DirectLookup<I>>,
}

impl<I> Clone for StorageFiles<I> {
    fn clone(&self) -> Self {
        Self {
            opener: self.opener.clone(),
        }
    }
}

impl<I: SegmentIndex> StorageFiles<I> {
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn new(index: SharedIndex<I>, hot: Arc<RootDir>, archive: Arc<ArchiveSlot>) -> Self {
        Self {
            opener: Opener {
                lookup: DirectLookup(index),
                hot,
                archive,
            },
        }
    }
}

impl<I: SegmentIndex + Send> SegmentFiles for StorageFiles<I> {
    type Handle = File;

    fn open_segment(&self, id: SegmentId) -> Result<OpenedSegment<File>, SegmentOpenError> {
        self.opener.open_segment(id)
    }
}

/// Opens segment files for the API by id (the request path). It holds no path, and a caller of
/// the port gets none: the path is derived from the row, the hot file is opened through the hot
/// root handle and the archive file only through the archive handle of the latest successful
/// probe. The row comes from the [`SegmentLookup`] it was built with: it cannot be built without
/// one, and it never touches the storage loop's own index handle.
#[derive(Debug, Clone)]
pub struct RequestFiles {
    opener: Opener<Arc<dyn SegmentLookup>>,
}

impl RequestFiles {
    pub(crate) fn new(
        lookup: Arc<dyn SegmentLookup>,
        hot: Arc<RootDir>,
        archive: Arc<ArchiveSlot>,
    ) -> Self {
        Self {
            opener: Opener {
                lookup,
                hot,
                archive,
            },
        }
    }

    /// The same roots with another row source (a test wraps the real lookup).
    #[must_use]
    pub fn with_lookup(mut self, lookup: Arc<dyn SegmentLookup>) -> Self {
        self.opener.lookup = lookup;
        self
    }
}

impl SegmentFiles for RequestFiles {
    type Handle = File;

    fn open_segment(&self, id: SegmentId) -> Result<OpenedSegment<File>, SegmentOpenError> {
        self.opener.open_segment(id)
    }
}

/// A [`ByteSource`] over any `Read + Seek` handle, for the `core::mp4box` walk. The length is
/// measured once from the handle itself and the walk reads header by header; nothing is read
/// into memory beyond what the walk asks for.
#[derive(Debug)]
pub struct ReadSeekSource<R> {
    inner: R,
    len: u64,
}

impl<R: Read + Seek> ReadSeekSource<R> {
    /// Wrap `inner`, measuring its length by seeking to the end.
    ///
    /// # Errors
    /// The seek failure.
    pub fn new(mut inner: R) -> std::io::Result<Self> {
        let len = inner.seek(SeekFrom::End(0))?;
        Ok(Self { inner, len })
    }
}

impl<R: Read + Seek> ByteSource for ReadSeekSource<R> {
    fn byte_len(&self) -> u64 {
        self.len
    }

    fn read_exact_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), SourceError> {
        let end = offset
            .checked_add(u64::try_from(buf.len()).map_err(|_| SourceError)?)
            .ok_or(SourceError)?;
        if end > self.len {
            return Err(SourceError);
        }
        self.inner
            .seek(SeekFrom::Start(offset))
            .map_err(|_| SourceError)?;
        self.inner.read_exact(buf).map_err(|_| SourceError)
    }
}
