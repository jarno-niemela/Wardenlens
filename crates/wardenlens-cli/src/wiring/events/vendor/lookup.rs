//! A credential lookup that blocks, made one that can be abandoned ([`OneAtATime`]).
//!
//! The lookup runs on tokio's blocking pool. The task that asks only waits for the answer, so a
//! stop drops the wait, whether the lookup has begun or not, and what then finishes in the pool
//! touches neither the source nor tokio's clock.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;
use wardenlens_core::camera::{CameraId, Credential, CredentialSource};

/// How long one lookup may take, the wait for its turn included. Under the vault's own busy
/// timeout of 5 s, so a vault that another process holds is always reported as
/// [`LookupError::Busy`].
pub(crate) const LOOKUP_WAIT: Duration = Duration::from_secs(4);

/// A credential lookup that blocks its thread.
pub(crate) trait BlockingLookup: Send + Sync + 'static {
    /// As [`CredentialSource::Error`].
    type Error: std::error::Error + Send + 'static;

    /// As [`CredentialSource::credential`]. It has closed every file it opened when it returns.
    ///
    /// # Errors
    /// The lookup failed.
    fn lookup(&self, camera: &CameraId) -> Result<Option<Credential>, Self::Error>;
}

/// Why there is no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum LookupError<E: std::error::Error + 'static> {
    /// No answer within [`LOOKUP_WAIT`].
    #[error("the credential store is busy: no answer in time")]
    Busy,
    /// The lookup panicked, or the runtime is shutting down.
    #[error("the credential lookup ended without an answer")]
    Ended,
    /// The lookup failed.
    #[error(transparent)]
    Failed(E),
}

/// Runs the lookups of all cameras one at a time. A clone is a handle on the same queue, which
/// holds at most one wait per caller, each of at most [`LOOKUP_WAIT`].
pub(crate) struct OneAtATime<L> {
    lookup: Arc<L>,
    /// Held by the lookup itself, not by who asked: an abandoned one still keeps the next out
    /// until it has ended.
    turn: Arc<Mutex<()>>,
}

impl<L> OneAtATime<L> {
    pub(crate) fn new(lookup: L) -> Self {
        Self {
            lookup: Arc::new(lookup),
            turn: Arc::default(),
        }
    }
}

impl<L> Clone for OneAtATime<L> {
    fn clone(&self) -> Self {
        Self {
            lookup: Arc::clone(&self.lookup),
            turn: Arc::clone(&self.turn),
        }
    }
}

impl<L: BlockingLookup> CredentialSource for OneAtATime<L> {
    type Error = LookupError<L::Error>;

    async fn credential(&self, camera: &CameraId) -> Result<Option<Credential>, Self::Error> {
        let answer = async {
            let turn = Arc::clone(&self.turn).lock_owned().await;
            let (lookup, camera) = (Arc::clone(&self.lookup), camera.clone());
            tokio::task::spawn_blocking(move || {
                let _turn = turn;
                lookup.lookup(&camera)
            })
            .await
        };
        match tokio::time::timeout(LOOKUP_WAIT, answer).await {
            Ok(Ok(answer)) => answer.map_err(LookupError::Failed),
            Ok(Err(_)) => Err(LookupError::Ended),
            Err(_) => Err(LookupError::Busy),
        }
    }
}

#[cfg(test)]
mod tests;
