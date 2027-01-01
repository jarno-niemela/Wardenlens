//! The SQLite index of recorded segments (ADR 0005 section 5; ticket #49).
//!
//! [`Index`] is one SQLite file in WAL mode with `synchronous = FULL`, opened only through the
//! checked sequence in `open`: a private parent directory, our own `O_NOFOLLOW` descriptor, every
//! sidecar checked for kind, owner and mode, and the identity of the file and of its `-wal` proven
//! read-only (header, an immutable open, or a read-only connection when a `-wal` is present) before any read-write connection exists,
//! then `SQLITE_OPEN_NOFOLLOW` and a device and inode comparison. The schema is versioned with
//! `PRAGMA user_version`; an older file is migrated step by step, a newer one is refused and left
//! untouched. [`Index`] implements the core port [`wardenlens_core::storage::SegmentIndex`].
//!
//! The events table of ADR 0007 section 8 (migration 5) has its synchronous store and lister methods
//! in `events` (apply, touch, recovery, the orphan sweep, list, get, the start-up count repair) and
//! its retention in `prune`; the cli wraps them in the async core ports. The verdicts of ADR 0017
//! section 6 (migration 7) are written and listed there too; `crash` resets those that a crash cut off.
//! The motion mask of each camera (ADR 0017 section 4, migration 8) is in `masks`, and how motion is
//! detected in its video (ADR 0019 section 6, migration 9) is in `motion`.
//!
//! The users, sessions, `auth_keys` and `auth_generation` tables and the token role of ADR 0009
//! section 2.7 (migration 6) are in `auth` and `tokens`: plain data access, no secret is hashed or
//! compared here. [`TokenIndex`] implements the core token, user and session ports. What a start
//! of the service does to stored sessions (ADR 0020 section 1) is in `session_start`.
//!
//! The API is synchronous. Async callers wrap it in `spawn_blocking`. One process owns the file
//! (ADR 0005 section 7: an exclusive lock held by the cli).
//!
//! Every SQL statement is a `&'static str` in `sql`; values travel only as bound parameters.
//! Errors carry no path and no row data (SEC-6).

mod auth;
mod cameras;
mod crash;
mod cursor;
mod error;
mod events;
mod masks;
mod migrate;
mod motion;
mod open;
mod ops;
mod prune;
mod reader;
mod readonly;
mod registry;
mod rows;
mod session_start;
mod sql;
mod tokens;
mod user_changes;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::registry::Held;
use crate::sql::Db;
use wardenlens_fsutil::FileLock;

pub use auth::{add_user_error, store_error, user_change_error};
pub use cameras::{CameraRecord, MAX_CAMERAS, MaskFate, Registration, StoredCamera};
pub use crash::CrashWindow;
pub use error::{CursorFault, IndexError};
pub use events::{CountRepair, EVENT_BATCH_ROWS, MAX_EVENT_IDS, SWEEP_STALE_MS, SweepPlan};
pub use masks::{AreasRevision, MAX_AREAS_BYTES, MAX_LEARNED_BYTES, MaskAreas};
pub use motion::{ChangedSetting, MotionSettingsChange, StoredMotionSettings};
pub use open::BUSY_TIMEOUT;
pub use prune::{PrunePlan, PruneRun, STEP_READS};
pub use reader::{CsrfKey, IndexReader};
pub use readonly::ReadOnlyIndex;
pub use session_start::OldSessions;
pub use tokens::{TOUCH_INTERVAL_MS, TokenIndex};

/// An open index. Holds the connection and, until it is dropped, the descriptor whose identity
/// was checked at open (so the inode cannot be recycled under the comparison).
pub struct Index {
    // Where the next retention run continues when the last one could not read every camera (a
    // plain field: no descriptor, so its drop order does not matter).
    prune_after: std::cell::Cell<Option<String>>,
    // Field order is the drop order: the connection closes first, then the descriptors. Closing
    // any descriptor of the main file drops the process's POSIX locks on it, including SQLite's
    // WAL shared lock, so none of them may close while the connection is live.
    conn: Db,
    // The `flock` descriptor (a dup of the index descriptor) and the registry entry with its
    // descriptor, **together**, shared with the `IndexReader`s (#434): no descriptor of the inode
    // closes while any connection to it lives, whichever handle is dropped first. Inside, the lock
    // drops first, then `Held` closes its descriptor and removes the registry entry under the
    // registry mutex (#210).
    shared: Arc<Shared>,
    // The path the checked open used, for `open_reader` (verified against `held` each time).
    path: PathBuf,
}

/// Every descriptor of the index inode that outlives the connection (see `Index::shared`).
/// Field order is the drop order.
pub(crate) struct Shared {
    _lock: FileLock,
    held: Held,
}

impl fmt::Debug for Index {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Index { .. }")
    }
}

/// The directory that holds `path` (`.` for a bare file name).
pub(crate) fn parent_of(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

/// Restores the busy timeout that was in force when the scope began (also when the scoped
/// closure panics): the default at the outermost level, the enclosing scope's value in a nested one.
struct BusyScope<'a> {
    index: &'a mut Index,
    previous: Duration,
}

impl Drop for BusyScope<'_> {
    fn drop(&mut self) {
        // The setter only stores the timeout in the open connection; it has nothing to report.
        let _ = self.index.conn.set_busy_timeout(self.previous);
    }
}

impl Index {
    /// The busy timeout of the connection right now (5 s unless inside
    /// [`with_busy_timeout`](Self::with_busy_timeout)).
    ///
    /// # Errors
    /// [`IndexError::Sqlite`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn busy_timeout(&self) -> Result<Duration, IndexError> {
        self.current_busy_timeout()
    }

    fn current_busy_timeout(&self) -> Result<Duration, IndexError> {
        let ms: i64 = sql::query_row(&self.conn, sql::GET_BUSY, [], |r| r.get(0))
            .map_err(IndexError::sqlite("busy timeout"))?;
        Ok(Duration::from_millis(u64::try_from(ms).unwrap_or(0)))
    }

    /// Runs `f` with the connection's busy timeout set to `timeout` (ADR 0009 section 5.2: 0.5 s
    /// on the request path), and restores the value in force before it (so [`BUSY_TIMEOUT`] at the
    /// outermost level, the enclosing scope's value in a nested call) before returning, also when
    /// `f` panics, so no other caller of the shared handle ever sees the short value.
    ///
    /// # Errors
    /// [`IndexError::PragmaRefused`] when `timeout` is more than SQLite's `int` milliseconds
    /// (`i32::MAX`; the setter would panic on it); [`IndexError::Sqlite`] when the current value
    /// cannot be read or the new one cannot be set. `f` is then not run.
    pub fn with_busy_timeout<R>(
        &mut self,
        timeout: Duration,
        f: impl FnOnce(&mut Self) -> R,
    ) -> Result<R, IndexError> {
        if i32::try_from(timeout.as_millis()).is_err() {
            return Err(IndexError::PragmaRefused {
                pragma: "busy_timeout",
            });
        }
        let previous = self.current_busy_timeout()?;
        self.conn
            .set_busy_timeout(timeout)
            .map_err(IndexError::sqlite("busy timeout"))?;
        let scope = BusyScope {
            index: self,
            previous,
        };
        let out = f(&mut *scope.index);
        drop(scope);
        Ok(out)
    }

    /// Opens the index at `path`, creating it (mode `0600`) when the file is missing or empty,
    /// and migrates it to the schema of this build.
    ///
    /// Concurrent openers are serialised by an exclusive `flock` on the verified file descriptor
    /// (waiting up to [`BUSY_TIMEOUT`]); every process must open through this function, or hold the
    /// service's process lock around it (ADR 0005 section 5, #68).
    ///
    /// # Errors
    /// Every variant of [`IndexError`] that `open` can return:
    /// - [`IndexError::Fs`]: a symlink, a directory, a FIFO, a wrong owner or mode, a parent
    ///   directory that is not ours or is group- or world-writable, a missing parent, or a path
    ///   that changed while it was opened.
    /// - [`IndexError::Io`]: a file-system call on the file or a sidecar failed.
    /// - [`IndexError::NotAnIndex`], [`IndexError::WrongApplicationId`]: the file is not an index.
    /// - [`IndexError::BadSidecar`], [`IndexError::InsecureSidecar`], [`IndexError::StraySidecar`],
    ///   [`IndexError::PendingJournal`], [`IndexError::InvalidWal`], [`IndexError::ForeignWal`]:
    ///   a sidecar does not belong to the file.
    /// - [`IndexError::UnexpectedSchema`], [`IndexError::Damaged`]: the schema differs from its
    ///   version, or the integrity check failed.
    /// - [`IndexError::SchemaTooNew`], [`IndexError::InvalidSchemaVersion`]: the stored version.
    /// - [`IndexError::Migration`], [`IndexError::MigrationDidNotAdvance`]: a step failed and was
    ///   rolled back; earlier steps stay committed.
    /// - [`IndexError::PragmaRefused`]: a pragma did not take its value.
    /// - [`IndexError::SidecarsChanging`]: the index kept changing while it was checked (another
    ///   process is writing or closing it) for every one of the bounded attempts; nothing was
    ///   modified, try again.
    /// - [`IndexError::ChangingWhileUnverified`]: the same, but some read looked damaged: the
    ///   index is not verified and may be damaged; stop the writer and run again.
    /// - [`IndexError::AlreadyOpenInProcess`]: this process already has that file open (by any
    ///   name); the first handle is untouched.
    /// - [`IndexError::Busy`]: another opener or writer held the file past the timeout.
    /// - [`IndexError::Sqlite`]: any other SQLite failure.
    ///
    /// Every refusal in the first six groups leaves the main file and the `-wal` unmodified (a
    /// `-shm` that did not exist is not left behind); each message names a lossless remedy.
    pub fn open(path: &Path) -> Result<Self, IndexError> {
        Self::open_with(path, migrate::MIGRATIONS, || {})
    }

    pub(crate) fn open_with(
        path: &Path,
        migrations: &[migrate::Migration],
        between: impl FnOnce(),
    ) -> Result<Self, IndexError> {
        Self::open_with_lock_wait(path, migrations, between, BUSY_TIMEOUT)
    }

    pub(crate) fn open_with_lock_wait(
        path: &Path,
        migrations: &[migrate::Migration],
        between: impl FnOnce(),
        lock_wait: std::time::Duration,
    ) -> Result<Self, IndexError> {
        Self::open_with_hooks(path, migrations, between, lock_wait, &mut |_| {})
    }

    pub(crate) fn open_with_hooks(
        path: &Path,
        migrations: &[migrate::Migration],
        between: impl FnOnce(),
        lock_wait: std::time::Duration,
        hook: &mut dyn FnMut(open::Stage),
    ) -> Result<Self, IndexError> {
        let opened = open::open(path, migrations, between, lock_wait, hook)?;
        Ok(Self {
            prune_after: std::cell::Cell::new(None),
            conn: opened.conn,
            shared: Arc::new(Shared {
                _lock: opened.lock,
                held: opened.held,
            }),
            path: path.to_path_buf(),
        })
    }
}

/// Test only: the parts of an [`Index`] with its registry entry released, standing in for
/// another process that has the file open (the registry refuses a second handle in this one).
#[cfg(test)]
pub(crate) struct Foreign {
    _conn: Db,
    _lock: Option<FileLock>,
    _file: Option<wardenlens_fsutil::PrivateFile>,
}

#[cfg(test)]
impl Index {
    pub(crate) fn into_foreign(self) -> Foreign {
        let Self {
            prune_after: _,
            conn,
            shared,
            path: _,
        } = self;
        let (lock, file) = match Arc::into_inner(shared) {
            Some(Shared { _lock: lock, held }) => (Some(lock), held.into_file()),
            None => (None, None),
        };
        Foreign {
            _conn: conn,
            _lock: lock,
            _file: file,
        }
    }
}

#[cfg(test)]
#[expect(
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::too_many_lines,
    reason = "tests: small bounded synthetic values, and one long table per invariant (TEST-9)"
)]
mod tests;

/// SQLite's writer lock of the database at a path, held through **another** connection until the
/// value is dropped (a rollback releases it). It is how a test makes a store statement meet
/// `SQLITE_BUSY` the way a CLI process running `user passwd` would (ADR 0009 section 5.2). The
/// connection is raw and has no busy timeout, so taking the lock never waits.
#[cfg(feature = "test-support")]
pub struct WriteLockHolder {
    conn: rusqlite::Connection,
}

#[cfg(feature = "test-support")]
impl WriteLockHolder {
    /// Opens a second connection to `path` and begins an immediate transaction on it.
    ///
    /// # Errors
    /// [`IndexError::Busy`] when the writer lock is already held, [`IndexError::Sqlite`] otherwise.
    pub fn acquire(path: &Path) -> Result<Self, IndexError> {
        const OP: &str = "hold the writer lock";
        let conn = rusqlite::Connection::open(path).map_err(IndexError::sqlite(OP))?;
        conn.execute_batch("PRAGMA busy_timeout = 0; BEGIN IMMEDIATE")
            .map_err(IndexError::sqlite(OP))?;
        Ok(Self { conn })
    }
}

#[cfg(feature = "test-support")]
impl Drop for WriteLockHolder {
    fn drop(&mut self) {
        // Nothing was written; a failed rollback leaves the connection to close, which also ends
        // the transaction.
        let _ = self.conn.execute_batch("ROLLBACK");
    }
}

/// The number of rows in `sessions` at `path`, through a plain second connection (a read; tests
/// use it to prove a failed login wrote nothing).
///
/// # Errors
/// [`IndexError::Sqlite`] when the count cannot be read.
#[cfg(feature = "test-support")]
pub fn session_rows(path: &Path) -> Result<i64, IndexError> {
    const OP: &str = "count session rows";
    let conn = rusqlite::Connection::open(path).map_err(IndexError::sqlite(OP))?;
    conn.query_row("SELECT count(*) FROM sessions", [], |r| r.get(0))
        .map_err(IndexError::sqlite(OP))
}
