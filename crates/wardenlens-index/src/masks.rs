//! The motion mask of each camera (ADR 0017 section 4, "Storage"; ticket #826).
//!
//! Two values that never touch each other: what the service **learned**, and the **areas** a user
//! drew. Each has its own column, its own statements and its own faults, so a damaged or newer
//! learned value leaves the areas readable. To this crate both are bytes with a size limit. **The
//! format version is inside each value** and whoever decodes it checks it: core's `MotionMask` has it
//! in byte 3 of the learned state.
//!
//! A camera without a row is normal. The mask is removed with its camera, and a write names the
//! [`Registration`] it is for: `camera remove` and `camera add` work beside a running service, whose
//! next save would otherwise give what it learned from the old view to the new camera.

use std::fmt;

use rusqlite::types::ValueRef;
use rusqlite::{OptionalExtension as _, params};
use wardenlens_core::camera::CameraId;
use wardenlens_core::motion::MASK_BYTES;

use crate::cameras::Registration;
use crate::error::IndexError;
use crate::{Index, sql};

/// The most bytes of learned state for one camera (ADR 0017 section 4).
pub const MAX_LEARNED_BYTES: usize = 48 * 1024;

/// The most bytes of user areas for one camera (ADR 0017 section 4).
pub const MAX_AREAS_BYTES: usize = 4 * 1024;

const _: () = assert!(MASK_BYTES <= MAX_LEARNED_BYTES);

/// Counts the writes of one camera's areas. The default, 0, is that of a camera whose areas were
/// never written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AreasRevision(u64);

impl AreasRevision {
    /// The revision with this number, for example from a request.
    #[must_use]
    pub const fn new(number: u64) -> Self {
        Self(number)
    }

    /// The number.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for AreasRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// The stored areas of a camera.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaskAreas {
    /// The areas as they were written.
    pub bytes: Vec<u8>,
    /// What the next write must name.
    pub revision: AreasRevision,
}

fn corrupt(field: &'static str) -> IndexError {
    IndexError::CorruptMaskRow { field }
}

/// A stored value, copied only when its size is allowed; `None` for NULL.
fn bytes_col(
    value: ValueRef<'_>,
    field: &'static str,
    max: usize,
) -> Result<Option<Vec<u8>>, IndexError> {
    match value {
        ValueRef::Null => Ok(None),
        ValueRef::Blob(bytes) if (1..=max).contains(&bytes.len()) => Ok(Some(bytes.to_vec())),
        _ => Err(corrupt(field)),
    }
}

fn revision_col(value: ValueRef<'_>) -> Result<AreasRevision, IndexError> {
    match value {
        ValueRef::Integer(n) => u64::try_from(n)
            .map(AreasRevision)
            .map_err(|_| corrupt("areas_revision")),
        _ => Err(corrupt("areas_revision")),
    }
}

/// Refuses a value of a size that the schema would refuse, before anything is locked.
fn check_size(bytes: &[u8], field: &'static str, max: usize) -> Result<(), IndexError> {
    if (1..=max).contains(&bytes.len()) {
        Ok(())
    } else {
        Err(IndexError::InvalidRecord { field })
    }
}

fn check_registered(db: &sql::Db, of: &Registration, op: &'static str) -> Result<(), IndexError> {
    let found: i64 = sql::query_row(
        db,
        sql::REGISTRATION_EXISTS,
        params![of.camera.as_str(), of.created_at.as_i64()],
        |r| r.get(0),
    )
    .map_err(IndexError::sqlite(op))?;
    if found == 0 {
        return Err(IndexError::CameraNotRegistered);
    }
    Ok(())
}

impl Index {
    /// What was learned for `camera`, as it was saved; `None` when nothing was.
    ///
    /// # Errors
    /// [`IndexError::CorruptMaskRow`], [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn learned_mask(&self, camera: &CameraId) -> Result<Option<Vec<u8>>, IndexError> {
        let read = sql::query_row(&self.conn, sql::LEARNED_MASK, [camera.as_str()], |r| {
            Ok(bytes_col(r.get_ref(0)?, "learned", MAX_LEARNED_BYTES))
        });
        read.optional()
            .map_err(IndexError::sqlite("read learned mask"))?
            .unwrap_or(Ok(None))
    }

    /// Saves what was learned for a camera, whatever was saved before; its areas stay as they are.
    /// One write transaction with one row.
    ///
    /// # Errors
    /// - [`IndexError::InvalidRecord`]: `learned` is empty or over [`MAX_LEARNED_BYTES`].
    /// - [`IndexError::CameraNotRegistered`]: the camera is gone, or was added again since.
    /// - [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn save_learned_mask(
        &mut self,
        of: &Registration,
        learned: &[u8],
    ) -> Result<(), IndexError> {
        let op = "save learned mask";
        check_size(learned, "learned", MAX_LEARNED_BYTES)?;
        sql::write_tx(&mut self.conn, op, |w| {
            check_registered(w.read_conn(), of, op)?;
            w.write(sql::SAVE_LEARNED_MASK, params![of.camera.as_str(), learned])
                .map(|_| ())
                .map_err(IndexError::sqlite(op))
        })
    }

    /// The areas a user drew for `camera`; `None` when there never were any, which is
    /// [`AreasRevision::default`].
    ///
    /// # Errors
    /// [`IndexError::CorruptMaskRow`], [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn mask_areas(&self, camera: &CameraId) -> Result<Option<MaskAreas>, IndexError> {
        let read = sql::query_row(&self.conn, sql::MASK_AREAS, [camera.as_str()], |r| {
            Ok((
                revision_col(r.get_ref(0)?),
                bytes_col(r.get_ref(1)?, "areas", MAX_AREAS_BYTES),
            ))
        });
        let Some((revision, bytes)) = read
            .optional()
            .map_err(IndexError::sqlite("read mask areas"))?
        else {
            return Ok(None);
        };
        let revision = revision?;
        match (bytes?, revision == AreasRevision::default()) {
            (None, true) => Ok(None),
            (Some(bytes), false) => Ok(Some(MaskAreas { bytes, revision })),
            _ => Err(corrupt("areas_revision")),
        }
    }

    /// Replaces the areas of a camera if they still have the revision `expected`, and returns the new
    /// revision; what was learned stays as it is. The comparison and the write are one write
    /// transaction, so of two editors that read the same revision one is refused.
    ///
    /// # Errors
    /// - [`IndexError::InvalidRecord`]: `areas` is empty or over [`MAX_AREAS_BYTES`].
    /// - [`IndexError::CameraNotRegistered`]: the camera is gone, or was added again since.
    /// - [`IndexError::OutdatedAreas`]: the areas have another revision, which it names.
    /// - [`IndexError::CorruptMaskRow`]: the stored revision is no revision.
    /// - [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn save_mask_areas(
        &mut self,
        of: &Registration,
        expected: AreasRevision,
        areas: &[u8],
    ) -> Result<AreasRevision, IndexError> {
        let op = "save mask areas";
        check_size(areas, "areas", MAX_AREAS_BYTES)?;
        let camera = of.camera.as_str();
        sql::write_tx(&mut self.conn, op, |w| {
            check_registered(w.read_conn(), of, op)?;
            let current = sql::query_row(w.read_conn(), sql::AREAS_REVISION, [camera], |r| {
                Ok(revision_col(r.get_ref(0)?))
            })
            .optional()
            .map_err(IndexError::sqlite(op))?
            .unwrap_or(Ok(AreasRevision::default()))?;
            if current != expected {
                return Err(IndexError::OutdatedAreas { current });
            }
            // No count of writes gets there; a damaged row can.
            let next = i64::try_from(current.0.saturating_add(1))
                .map_err(|_| corrupt("areas_revision"))?;
            w.write(sql::SAVE_MASK_AREAS, params![camera, next, areas])
                .map_err(IndexError::sqlite(op))?;
            Ok(AreasRevision(current.0.saturating_add(1)))
        })
    }
}
