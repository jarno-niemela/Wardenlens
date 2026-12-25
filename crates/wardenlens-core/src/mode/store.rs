//! The audit record of a mode change and the port that stores it (ADR 0014 section 5).

use super::{EgressPair, Mode, ModeChange};
use crate::time::UnixMs;
use crate::user::PrincipalKey;

/// The most records one [`ModeStore::history`] call returns.
pub const MODE_HISTORY_MAX: usize = 100;

/// Who changed the mode. Ids only: never a token, a user name or a name from the environment (SEC-6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Actor {
    /// `wardenlens mode set` on the host.
    Cli {
        /// The numeric uid of the operator's process.
        uid: u32,
    },
    /// The admin API: the user id of a session or the public id of a token.
    Api(PrincipalKey),
    /// The service, lowering a stored mode that is above the ceiling of the config file.
    ConfigCeiling,
}

/// One row of the append-only audit of mode changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeChangeRecord {
    /// When the change was made.
    pub at: UnixMs,
    /// The mode before the change.
    pub from: Mode,
    /// The mode after it.
    pub to: Mode,
    /// Who made it.
    pub actor: Actor,
    /// What it disabled, in table order.
    pub disabled: Vec<EgressPair>,
}

impl ModeChange {
    /// The audit record of this change.
    #[must_use]
    pub fn into_record(self, at: UnixMs, actor: Actor) -> ModeChangeRecord {
        ModeChangeRecord {
            at,
            from: self.from,
            to: self.to,
            actor,
            disabled: self.disabled,
        }
    }
}

impl ModeChangeRecord {
    /// Checks that this change was planned on the mode the store holds now. Every
    /// [`ModeStore::apply`] calls it with the value read inside its write transaction, so a
    /// change planned on an outdated mode is never stored.
    ///
    /// # Errors
    /// [`ModeStoreError::Stale`] when the stored mode is not `from`.
    pub fn check_from(&self, stored: Option<Mode>) -> Result<(), ModeStoreError> {
        if or_default(stored) == self.from {
            Ok(())
        } else {
            Err(ModeStoreError::Stale)
        }
    }
}

/// Why a mode store call failed. No variant yields a mode, so a failed read cannot be taken for one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ModeStoreError {
    /// The store stayed locked past its busy timeout.
    #[error("mode store busy")]
    Busy,
    /// The backing store failed (I/O, schema or constraint).
    #[error("mode store unavailable")]
    Unavailable,
    /// The stored mode or an audit row is not valid, or the two disagree.
    #[error("stored operating mode is corrupt")]
    Corrupt,
    /// The mode changed after this change was planned; nothing was written.
    #[error("the operating mode changed meanwhile: read it again and repeat the change")]
    Stale,
}

/// Stores the effective mode and the audit of its changes. The calls block.
pub trait ModeStore {
    /// The stored effective mode; `None` when none was ever stored. Callers that need a mode use
    /// [`effective_or_default`].
    ///
    /// # Errors
    /// [`ModeStoreError`] when the read fails or the stored value is corrupt; never a guessed mode.
    fn effective(&self) -> Result<Option<Mode>, ModeStoreError>;

    /// Atomically sets the effective mode to `record.to` and appends `record` to the audit, or
    /// does neither. The implementation reads the stored mode in the same transaction and calls
    /// [`ModeChangeRecord::check_from`] first.
    ///
    /// # Errors
    /// [`ModeStoreError`]; nothing was written.
    fn apply(&self, record: &ModeChangeRecord) -> Result<(), ModeStoreError>;

    /// The latest records, newest first: at most `limit` and never more than
    /// [`MODE_HISTORY_MAX`]. A `limit` of 0 returns none.
    ///
    /// # Errors
    /// [`ModeStoreError`] when the read fails or a row is corrupt.
    fn history(&self, limit: usize) -> Result<Vec<ModeChangeRecord>, ModeStoreError>;
}

/// The effective mode, or the default of a fresh install when none was ever stored.
///
/// # Errors
/// The error of [`ModeStore::effective`]: a failed read is not a fresh install.
pub fn effective_or_default<S: ModeStore>(store: &S) -> Result<Mode, ModeStoreError> {
    store.effective().map(or_default)
}

/// The only place the default mode is constructed (ADR 0014 section 5).
fn or_default(stored: Option<Mode>) -> Mode {
    stored.unwrap_or(Mode::Privacy)
}

#[cfg(any(test, feature = "test-support"))]
pub use fake::MemoryModeStore;

/// In-memory fake, behind the `test-support` feature (and `cfg(test)`) like `MemoryRemoteStatus`.
#[cfg(any(test, feature = "test-support"))]
mod fake {
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

    use super::{MODE_HISTORY_MAX, Mode, ModeChangeRecord, ModeStore, ModeStoreError};

    #[derive(Debug, Default)]
    struct State {
        effective: Option<Mode>,
        /// Oldest first.
        records: Vec<ModeChangeRecord>,
        failure: Option<ModeStoreError>,
    }

    /// An in-memory [`ModeStore`], empty like a fresh install. Clones share the state.
    #[derive(Debug, Clone, Default)]
    pub struct MemoryModeStore {
        state: Arc<Mutex<State>>,
    }

    impl MemoryModeStore {
        /// Makes every later call fail with `failure`, until it is set to `None`.
        pub fn set_failure(&self, failure: Option<ModeStoreError>) {
            self.lock().failure = failure;
        }

        fn lock(&self) -> MutexGuard<'_, State> {
            self.state.lock().unwrap_or_else(PoisonError::into_inner)
        }

        /// The state, or the injected failure.
        fn open(&self) -> Result<MutexGuard<'_, State>, ModeStoreError> {
            let state = self.lock();
            match state.failure {
                Some(failure) => Err(failure),
                None => Ok(state),
            }
        }
    }

    impl ModeStore for MemoryModeStore {
        fn effective(&self) -> Result<Option<Mode>, ModeStoreError> {
            Ok(self.open()?.effective)
        }

        fn apply(&self, record: &ModeChangeRecord) -> Result<(), ModeStoreError> {
            let mut state = self.open()?;
            record.check_from(state.effective)?;
            state.effective = Some(record.to);
            state.records.push(record.clone());
            Ok(())
        }

        fn history(&self, limit: usize) -> Result<Vec<ModeChangeRecord>, ModeStoreError> {
            let state = self.open()?;
            let newest = state.records.iter().rev();
            Ok(newest.take(limit.min(MODE_HISTORY_MAX)).cloned().collect())
        }
    }
}

#[cfg(test)]
mod tests;
