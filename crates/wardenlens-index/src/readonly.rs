//! The read-only open of the index (#163): a reader that never writes.
//!
//! [`Index::open_read_only`] is for a caller that only wants to look (the dry run of `import`). It
//! runs **no migration, sets no pragma, creates no file, takes no `flock` and begins no write
//! transaction**, so the main file, the `-wal` and every other file are byte-identical before and
//! after. The one exception: SQLite updates the `-shm` of a live `-wal` when it reads through it, as
//! any reader does (see below). It keeps the checks
//! of [`Index::open`]: the private parent, our own `O_NOFOLLOW` descriptor (never created), the
//! owner and mode of the file and of every sidecar, the sidecar table (`check_sidecars`), the
//! `-wal` header, the schema identity and `integrity_check`, and the registry of open files (a file
//! this process has open is refused with [`IndexError::AlreadyOpenInProcess`]). A refusal of the
//! read-write open that these checks make is the same refusal here.
//!
//! A missing file is [`IndexError::Fs`] (not found), or `StraySidecar` when a sidecar is there.
//!
//! What the read-write open would do first, and this one reports instead (typed, nothing written):
//! - [`IndexError::Uninitialised`]: a zero-length file, which the read-write open formats;
//! - [`IndexError::NeedsMigration`]: a schema older than this build's, which it migrates. (Reading
//!   the rows of an older schema would need a decoder per version; the simpler correct choice is to
//!   say that the real run migrates first.);
//! - [`IndexError::NeedsRecovery`]: a non-empty valid `-wal` with no `-shm`: opening it, even
//!   read-only, creates the `-shm`.
//!
//! Without a usable `-wal` **and without a `-shm`** the main file is read with `immutable=1` (a
//! settled file, no locks at all). With a valid non-empty `-wal` (and its `-shm`, a live or
//! crashed writer), or with an empty or not yet valid `-wal` **and** a `-shm` (a live connection
//! between commits), a `SQLITE_OPEN_READ_ONLY` connection with `NO_CKPT_ON_CLOSE` takes the view
//! through SQLite's own locks (replaying a `-wal` in memory); SQLite then updates the existing
//! `-shm` (reader marks), which is state of the running writer, not of the index. That read
//! **may wait for those locks, up to the busy timeout (5 s), and then reports `Busy`**. It
//! creates no file: both sidecars are looked at again right before it opens, and the judgement
//! starts over if either is gone (a close in the instant between that look and SQLite's open can
//! still leave an empty `-wal` and `-shm`, harmless).
//!
//! **No lock is taken, and the result is advisory.** A concurrent writer or a read-write open can
//! change the file while the reader looks:
//! - on the locked paths SQLite's own locks give each statement a consistent view;
//! - on the **immutable path there are no locks at all**, so a writer that appears meanwhile can
//!   make a read fail (corruption or an I/O error) or return stale rows; the caller sees a typed
//!   error or an old answer, never a write;
//! - a writer that closes between the sidecar read and the open can leave an empty `-wal` or
//!   `-shm` behind (SQLite's own close); that is harmless, and the next read-write open settles it.
//!
//! See ADR 0005 section 5 ("The read-only open").

use std::path::Path;

use wardenlens_core::camera::CameraId;
use wardenlens_core::catalogue::CatalogueEntry;
use wardenlens_fsutil::check_parent;

use crate::Index;
use crate::cameras::{self, StoredCamera};
use crate::error::IndexError;
use crate::migrate;
use crate::open::{
    Confirm, Fingerprint, Sidecars, Stage, Step, check_sidecars, judge_view, open_immutable,
    open_wal_probe, read_header, settle_refusal, wal_is_usable, wal_verdict,
};
use crate::registry::{Held, open_registered_existing};
use crate::sql::Db;

/// A read-only view of the index (see the module docs). Reads cameras only.
pub struct ReadOnlyIndex {
    // The connection closes first, then the descriptor and the registry entry.
    conn: Db,
    _held: Held,
}

impl std::fmt::Debug for ReadOnlyIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ReadOnlyIndex { .. }")
    }
}

impl ReadOnlyIndex {
    /// The camera with `id`, or `None`; as [`Index::get_camera`].
    ///
    /// # Errors
    /// The errors of [`Index::get_camera`].
    pub fn get_camera(
        &self,
        id: &CameraId,
        catalogue: &[CatalogueEntry],
    ) -> Result<Option<StoredCamera>, IndexError> {
        cameras::get_camera(&self.conn, id, catalogue)
    }

    /// Every camera, ordered by id; as [`Index::list_cameras`].
    ///
    /// # Errors
    /// The errors of [`Index::list_cameras`].
    pub fn list_cameras(
        &self,
        catalogue: &[CatalogueEntry],
    ) -> Result<Vec<StoredCamera>, IndexError> {
        cameras::list_cameras(&self.conn, catalogue)
    }
}

impl Index {
    /// Opens the index at `path` for reading only; see the `readonly` module docs for what it
    /// does not do and what it reports instead of doing.
    ///
    /// # Errors
    /// Every refusal of [`Index::open`] that its read-only checks make (symlink, owner, mode,
    /// sidecars, `-wal`, schema identity, damage, a schema too new), [`IndexError::Fs`] with a
    /// not-found error for a missing file (nothing is created), and
    /// [`IndexError::Uninitialised`], [`IndexError::NeedsMigration`],
    /// [`IndexError::NeedsRecovery`] for the states the read-write open would first change.
    pub fn open_read_only(path: &Path) -> Result<ReadOnlyIndex, IndexError> {
        open_read_only_with(path, migrate::MIGRATIONS)
    }
}

pub(crate) fn open_read_only_with(
    path: &Path,
    migrations: &[migrate::Migration],
) -> Result<ReadOnlyIndex, IndexError> {
    open_read_only_hooked(path, migrations, || {}, || {}, &mut |_| {})
}

/// [`open_read_only_with`] with three hooks for tests (production passes no-ops): `hook` runs at
/// the [`Stage`]s of each judgement, as for `classify`; `after_open`
/// runs once our descriptor is open and registered, before the link count is read; `before_verify`
/// runs after the connection is open, before the path is compared with the descriptor again.
/// They stand for a hard link or a swap of the path in those windows (same user, private
/// directory), which the checks below catch.
pub(crate) fn open_read_only_hooked(
    path: &Path,
    migrations: &[migrate::Migration],
    after_open: impl FnOnce(),
    before_verify: impl FnOnce(),
    hook: &mut dyn FnMut(Stage),
) -> Result<ReadOnlyIndex, IndexError> {
    check_parent(crate::parent_of(path))?;
    let held = match open_registered_existing(path) {
        Ok(held) => held,
        // A missing main file with a sidecar: the read-write open would create the file and then
        // refuse the sidecar, so the refusal is the same here (and nothing is created).
        Err(IndexError::Fs(e)) if e.is_not_found() => {
            return Err(match Sidecars::read(path)?.first_present() {
                Some(suffix) => IndexError::StraySidecar { suffix },
                None => IndexError::Fs(e),
            });
        }
        Err(e) => return Err(e),
    };
    let file = held.file()?;
    after_open();
    // The registry refuses a path with several links before it opens it; this is the same check
    // on the descriptor we hold, for a link made in between (hooked in tests).
    if std::os::unix::fs::MetadataExt::nlink(
        &file
            .file()
            .metadata()
            .map_err(IndexError::io("inspecting index file"))?,
    ) > 1
    {
        return Err(IndexError::HardLinkedIndex);
    }
    // This open holds no `flock`: any process may open, commit and close (creating and deleting the
    // sidecars and checkpointing the main file) while we read. A verdict reached across such a
    // change is not trusted (`Fingerprint`), and with a `-shm` present the judgement goes through
    // the SQLite-locked probe (see `judge`), which sees a consistent snapshot. Remaining gap: with
    // no `-shm`, a cycle that changes no fingerprint field, three times in a row.
    let mut before_verify = Some(before_verify);
    let mut state = Confirm::default();
    for attempt in 0..crate::open::MAX_CLASSIFY_ATTEMPTS {
        hook(Stage::BeforeRead(attempt));
        let sc = Sidecars::read(path)?;
        let fp = Fingerprint::read(path, file)?;
        hook(Stage::AfterRead(attempt));
        match judge(sc, path, file, migrations) {
            Ok(conn) => {
                if let Some(hook) = before_verify.take() {
                    hook();
                }
                // SQLite opened the path by name: it must still be the file we checked.
                file.verify_path_unchanged(path)?;
                return Ok(ReadOnlyIndex { conn, _held: held });
            }
            Err(Step::Vanished) => state.changed(),
            Err(Step::Refused(e)) => settle_refusal(path, file, sc, fp, e, &mut state)?,
        }
    }
    Err(state.exhausted())
}

fn judge(
    sc: Sidecars,
    path: &Path,
    file: &wardenlens_fsutil::PrivateFile,
    migrations: &[migrate::Migration],
) -> Result<Db, Step> {
    let len = file
        .file()
        .metadata()
        .map_err(IndexError::io("inspecting index file"))?
        .len();
    if len == 0 {
        return Err(match sc.first_present() {
            Some(suffix) => IndexError::StraySidecar { suffix },
            None => IndexError::Uninitialised,
        }
        .into());
    }
    let (head, wal_mode) = read_header(file.file())?;
    check_sidecars(wal_mode, sc)?;
    let conn = if wal_is_usable(sc, path, &head)? {
        if sc.shm.is_none() {
            return Err(IndexError::NeedsRecovery.into());
        }
        wal_verdict(path, file, migrations)?;
        open_wal_probe(path, file)?
    } else if wal_mode && sc.wal.is_some() && sc.shm.is_some() {
        // A live connection exists (`-wal` and `-shm` both there, the `-wal` empty or not yet
        // valid): its checkpoint can overlap a lock-free read of the main file, so the view is
        // taken through SQLite's own locks (and may wait for them, up to the busy timeout). The
        // probe must create no file: SQLite would create a missing `-wal` or `-shm`, so both are
        // looked at again right before it opens; if either is gone the judgement starts over.
        // Residual: a close in the instant between that look and SQLite's open leaves an empty
        // `-wal` and `-shm`, as in the other windows of this open (see the module doc).
        let now = Sidecars::read(path)?;
        if now.wal.is_none() || now.shm.is_none() {
            return Err(Step::Vanished);
        }
        let conn = open_wal_probe(path, file)?;
        judge_view(&conn, migrations)?;
        conn
    } else {
        let conn = open_immutable(path, file)?;
        judge_view(&conn, migrations)?;
        conn
    };
    if migrate::user_version(&conn)? < migrate::latest(migrations) {
        return Err(IndexError::NeedsMigration.into());
    }
    Ok(conn)
}
