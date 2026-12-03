//! The second, read-only handle of the index (ADR 0009 section 7, form B; ticket #434) and the
//! first-start `auth_keys` row (ADR 0009 section 3.2).
//!
//! **The reader.** [`Index::open_reader`] returns an [`IndexReader`]: a `SQLITE_OPEN_READ_ONLY`
//! connection to the file the `Index` already verified, in WAL mode, so it reads the committed
//! state of the main handle without waiting for its writes. It has no write method (a distinct
//! type), and SQLite refuses a write on it at run time (`SQLITE_READONLY`).
//!
//! **Why this is allowed next to the registry (ADR 0005 section 5).** The registry refuses a
//! second [`Index`] because closing *any* descriptor of the file drops the process's POSIX locks,
//! SQLite's included. The reader therefore opens **no descriptor of its own**: it makes one more
//! SQLite connection (SQLite's unix VFS shares the per-inode lock state between the connections of
//! a process and closes the descriptors itself), and it compares the path against the descriptor
//! the `Index` holds ([`wardenlens_fsutil::PrivateFile::verify_path_unchanged`]) so a swapped path
//! is refused. It shares **both** descriptors of the inode that the `Index` keeps, the registry
//! entry's descriptor and the `flock` descriptor (a dup of it), as one `Arc` (`crate::Shared`),
//! so no descriptor of the inode closes while any connection lives, whichever handle drops
//! first: closing any of them would drop every POSIX lock the process holds on the inode,
//! including the reader's WAL shared lock, and the reader would go stale without an error. The
//! file also stays registered until the last handle drops, so **while a reader is alive
//! `Index::open` in this process returns `AlreadyOpenInProcess`.**
//!
//! **The key.** [`CsrfKey`] never shows its bytes in `Debug` (SEC-6).

use std::sync::Arc;

use wardenlens_core::auth_store::CorruptRow;
use wardenlens_core::user::UserRecord;

use crate::auth;
use crate::error::IndexError;
use crate::sql::{self, Db};
use crate::{Index, Shared, open};

/// Length of the CSRF key (the `auth_keys` `CHECK`).
const KEY_LEN: usize = 32;

/// The per-install CSRF key (ADR 0009 section 3.2). Its `Debug` shows nothing of the bytes; it is
/// not `Clone` or comparable, so it is not copied or compared by accident.
pub struct CsrfKey([u8; KEY_LEN]);

impl CsrfKey {
    /// The key bytes, for the HMAC.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; KEY_LEN] {
        &self.0
    }
}

impl std::fmt::Debug for CsrfKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CsrfKey(..)")
    }
}

/// A stored key that is not 32 bytes is a corrupt row (the `CHECK` makes it unreachable unless
/// the file was edited outside SQLite).
pub(crate) fn decode_key(bytes: &[u8]) -> Result<CsrfKey, IndexError> {
    <[u8; KEY_LEN]>::try_from(bytes)
        .map(CsrfKey)
        .map_err(|_| IndexError::CorruptAuthRow {
            cause: CorruptRow::InvalidField,
        })
}

fn read_key(db: &Db) -> Result<Option<CsrfKey>, IndexError> {
    use rusqlite::OptionalExtension;
    let bytes: Option<Vec<u8>> = sql::query_row(db, sql::CSRF_KEY, [], |r| r.get(0))
        .optional()
        .map_err(IndexError::sqlite("read csrf key"))?;
    bytes.as_deref().map(decode_key).transpose()
}

fn read_generation(db: &Db) -> Result<u64, IndexError> {
    let n: i64 = sql::query_row(db, sql::AUTH_GENERATION, [], |r| r.get(0))
        .map_err(IndexError::sqlite("read auth generation"))?;
    decode_generation(n)
}

/// A negative generation is a corrupt row, not zero (a reader must not take it for "unchanged").
pub(crate) fn decode_generation(n: i64) -> Result<u64, IndexError> {
    u64::try_from(n).map_err(|_| IndexError::CorruptAuthRow {
        cause: CorruptRow::InvalidField,
    })
}

/// The operating system's random bytes, or [`IndexError::RandomUnavailable`].
pub(crate) fn os_random(bytes: &mut [u8; KEY_LEN]) -> Result<(), IndexError> {
    getrandom::fill(bytes).map_err(|_| IndexError::RandomUnavailable)
}

/// A read-only view of the index next to the open [`Index`] (see the module docs). Reads the
/// authentication tables only.
pub struct IndexReader {
    // The connection closes first, then our share of the descriptor and the registry entry.
    conn: Db,
    _shared: Arc<Shared>,
}

impl std::fmt::Debug for IndexReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("IndexReader { .. }")
    }
}

impl IndexReader {
    /// The generation counter that moves on every change that matters to authentication.
    ///
    /// # Errors
    /// [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn auth_generation(&self) -> Result<u64, IndexError> {
        read_generation(&self.conn)
    }

    /// Every user, oldest id first; as [`Index::list_users`].
    ///
    /// # Errors
    /// The errors of [`Index::list_users`].
    pub fn list_users(&self) -> Result<Vec<UserRecord>, IndexError> {
        auth::list_users_on(&self.conn)
    }

    /// The CSRF key, or `None` before the first start created it.
    ///
    /// # Errors
    /// [`IndexError::CorruptAuthRow`], [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn csrf_key(&self) -> Result<Option<CsrfKey>, IndexError> {
        read_key(&self.conn)
    }

    /// Tests only: the raw connection, to prove that SQLite refuses a write.
    #[cfg(test)]
    pub(crate) fn raw(&self) -> &Db {
        &self.conn
    }
}

impl Index {
    /// Opens the read-only handle for the authentication snapshot (ADR 0009 section 7, form B). It
    /// shares this index's descriptor and registry entry, so it works while this `Index` is open
    /// (unlike [`Index::open_read_only`], which the registry refuses then), and it outlives it
    /// safely: the reader keeps both descriptors of the inode, so its WAL lock stays. Note that a
    /// live reader keeps the registry entry: [`Index::open`] in this process returns
    /// [`IndexError::AlreadyOpenInProcess`] until every reader is dropped.
    ///
    /// # Errors
    /// [`IndexError::Fs`] when the path no longer names the verified file (swapped, removed or
    /// replaced), [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn open_reader(&self) -> Result<IndexReader, IndexError> {
        let shared = Arc::clone(&self.shared);
        let conn = open::open_reader_connection(&self.path, shared.held.file()?)?;
        Ok(IndexReader {
            conn,
            _shared: shared,
        })
    }

    /// The generation counter of the authentication tables; as [`IndexReader::auth_generation`].
    ///
    /// # Errors
    /// [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn auth_generation(&self) -> Result<u64, IndexError> {
        read_generation(&self.conn)
    }

    /// The CSRF key, or `None` before [`ensure_auth_keys`](Self::ensure_auth_keys) ran.
    ///
    /// # Errors
    /// [`IndexError::CorruptAuthRow`], [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn csrf_key(&self) -> Result<Option<CsrfKey>, IndexError> {
        read_key(&self.conn)
    }

    /// Test support (feature `test-support`): replaces the CSRF key row with one of 31 bytes,
    /// which the `CHECK` would refuse, so a service test can start over a corrupt `auth_keys`
    /// row. Never part of a production build.
    ///
    /// # Errors
    /// [`IndexError::Sqlite`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn plant_malformed_csrf_key(&mut self) -> Result<(), IndexError> {
        open::plant_malformed_csrf_key(&self.conn)
    }

    /// Tests only: the raw connection of the main handle, to build a hostile fixture.
    #[cfg(test)]
    pub(crate) fn raw_for_test(&self) -> &Db {
        &self.conn
    }

    /// First start: creates the per-install CSRF key from the operating system's random source
    /// when `auth_keys` has no row, and keeps the existing key otherwise (`INSERT OR IGNORE`: a
    /// second start, a restart and a race all keep the first key). Call it once at start-up
    /// (`serve`); it is not run by [`Index::open`], which stays free of writes.
    ///
    /// Reads first, so a start that finds the key takes no write lock and writes nothing. The
    /// insert does not move `auth_generation` (its triggers fire on `UPDATE`, ADR 0009 section 2.7).
    ///
    /// # Errors
    /// [`IndexError::RandomUnavailable`] (nothing written), [`IndexError::Busy`],
    /// [`IndexError::Sqlite`].
    pub fn ensure_auth_keys(&mut self) -> Result<(), IndexError> {
        self.ensure_auth_keys_with(os_random)
    }

    /// [`ensure_auth_keys`](Self::ensure_auth_keys) with the random source injected (tests).
    pub(crate) fn ensure_auth_keys_with(
        &mut self,
        fill: impl FnOnce(&mut [u8; KEY_LEN]) -> Result<(), IndexError>,
    ) -> Result<(), IndexError> {
        if read_key(&self.conn)?.is_some() {
            return Ok(());
        }
        let mut key = [0u8; KEY_LEN];
        fill(&mut key)?;
        self.insert_auth_key(key)?;
        Ok(())
    }

    /// `INSERT OR IGNORE` of the key; `true` when a row was added. A no-change transaction is
    /// rolled back, so an ignored insert leaves no frame.
    pub(crate) fn insert_auth_key(&mut self, key: [u8; KEY_LEN]) -> Result<bool, IndexError> {
        let op = "create csrf key";
        let added = sql::write_tx_opt(&mut self.conn, op, |w| {
            let n = w
                .write(sql::INSERT_AUTH_KEY, [key.as_slice()])
                .map_err(IndexError::sqlite(op))?;
            Ok((n > 0).then_some(()))
        })?;
        Ok(added.is_some())
    }
}
