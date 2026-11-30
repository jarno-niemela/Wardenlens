//! The `SegmentLister` port: the recordings API's read-only, asynchronous view of
//! [`SegmentIndex::list`](super::SegmentIndex::list) (ticket #62).
//!
//! The index itself is a synchronous, mutable port (SQLite). The API never holds it: it takes this
//! read port as a generic, and the composition root adapts the index to it.
//!
//! An adapter over the synchronous index must run each call on the blocking pool (SQLite blocks) and
//! must map a cursor refusal to [`SegmentListError::InvalidCursor`], not `Failed`, or a client
//! error becomes a `500`.
//!
//! The contract of the listing (the half-open overlap range, the order, the page size) is that of
//! `SegmentIndex::list`.

use std::future::Future;

use crate::camera::CameraId;
use crate::time::Timestamp;

use super::index::{SegmentCursor, SegmentPage};

/// Why a listing failed. Carries no detail: no row data, path or storage text (SEC-6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SegmentListError {
    /// The cursor is malformed or was issued for another camera. A client error.
    #[error("invalid cursor")]
    InvalidCursor,
    /// Any other failure (storage, a corrupt row, a limit the implementation refuses). A
    /// server error.
    #[error("segment listing failed")]
    Failed,
    /// The index could not be reached before the request's deadline (no lookup permit, or the
    /// lock stayed held). A transient condition: the API answers `503` (ADR 0009 section 7).
    #[error("the index is unavailable")]
    Unavailable,
}

/// Read access to the segment listing.
pub trait SegmentLister {
    /// Lists the segments of `camera` overlapping `[from, to)` as
    /// [`SegmentIndex::list`](super::SegmentIndex::list) does. `limit` is 1 to
    /// [`MAX_LIST_LIMIT`](super::MAX_LIST_LIMIT); the caller checks it.
    ///
    /// # Errors
    /// [`SegmentListError::InvalidCursor`] for a cursor the implementation refuses,
    /// [`SegmentListError::Unavailable`] when the request's deadline passed before a lookup
    /// permit or the index lock was free (the API answers `503`),
    /// [`SegmentListError::Failed`] for anything else.
    fn list(
        &self,
        camera: &CameraId,
        from: Timestamp,
        to: Timestamp,
        limit: usize,
        cursor: Option<&SegmentCursor>,
    ) -> impl Future<Output = Result<SegmentPage, SegmentListError>> + Send;
}
