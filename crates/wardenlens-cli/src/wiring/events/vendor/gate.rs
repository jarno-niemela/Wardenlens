//! The credential of a camera, withheld once the camera has refused it (ADR 0012 5.4).
//!
//! [`Gate`] sits between the driver and the real [`CredentialSource`]. The driver reads the
//! credential at every connect attempt before it asks for a connection, so this is the one place
//! every attempt passes: a refused credential gives an error here, and nothing is dialled.
//!
//! A credential is remembered as its keyed fingerprint, never as its value. ADR 0012 5.4 keeps
//! the fingerprint in an index table under a key in the vault, so that a refusal survives a
//! restart. Neither exists yet: here both live in memory, and each start of the service may send
//! the refused credential once more.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use aws_lc_rs::constant_time::verify_slices_are_equal;
use aws_lc_rs::hmac;
use aws_lc_rs::rand::SystemRandom;
use secrecy::ExposeSecret;
use wardenlens_core::camera::{CameraId, Credential, CredentialSource};

/// The system gave no random bytes for the key: no fingerprint, so no login (fail closed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("no random key for the camera-credential fingerprints")]
pub(crate) struct FingerprintKeyUnavailable;

/// The key of the camera-credential fingerprints.
#[derive(Clone)]
pub(crate) struct FingerprintKey(hmac::Key);

impl FingerprintKey {
    /// A key for this run of the service.
    ///
    /// # Errors
    /// [`FingerprintKeyUnavailable`].
    pub(crate) fn random() -> Result<Self, FingerprintKeyUnavailable> {
        hmac::Key::generate(hmac::HMAC_SHA256, &SystemRandom::new())
            .map(Self)
            .map_err(|_| FingerprintKeyUnavailable)
    }

    /// `HMAC-SHA256(key, "wl-camera-cred-v1" || 0 || len(user) || user || len(password) ||
    /// password)`, the lengths as big-endian `u32` (ADR 0012 5.4).
    fn fingerprint(&self, credential: &Credential) -> Fingerprint {
        let mut mac = hmac::Context::with_key(&self.0);
        mac.update(b"wl-camera-cred-v1\0");
        for part in [
            credential.user.as_bytes(),
            credential.password.expose_secret().as_bytes(),
        ] {
            // The vault holds at most 4,096 bytes per part.
            mac.update(&u32::try_from(part.len()).unwrap_or(u32::MAX).to_be_bytes());
            mac.update(part);
        }
        Fingerprint(mac.sign())
    }
}

#[derive(Clone, Copy)]
struct Fingerprint(hmac::Tag);

impl Fingerprint {
    fn same(&self, other: &Self) -> bool {
        verify_slices_are_equal(self.0.as_ref(), other.0.as_ref()).is_ok()
    }
}

/// Why the gate gave no credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum GateError {
    /// The camera refused this credential.
    #[error("the camera refused the stored credential")]
    Refused,
    /// The credential source failed; the cause was logged.
    #[error("the camera credential could not be read")]
    Unreadable,
}

#[derive(Default)]
struct State {
    /// The credential of the latest attempt.
    offered: Option<Fingerprint>,
    /// The credential the camera refused.
    refused: Option<Fingerprint>,
    /// Whether the log already says that there is no usable credential.
    reported: bool,
}

struct Inner<K> {
    source: K,
    key: FingerprintKey,
    state: Mutex<State>,
}

/// See the module documentation. A clone is a handle on the same gate.
pub(crate) struct Gate<K>(Arc<Inner<K>>);

impl<K> Clone for Gate<K> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<K> fmt::Debug for Gate<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Gate").finish_non_exhaustive()
    }
}

impl<K> Gate<K> {
    pub(crate) fn new(source: K, key: FingerprintKey) -> Self {
        Self(Arc::new(Inner {
            source,
            key,
            state: Mutex::default(),
        }))
    }

    /// The camera refused the credential of the latest attempt.
    pub(crate) fn refuse(&self) {
        let mut state = self.state();
        state.refused = state.offered;
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // Every update is one assignment, so a poisoned state is still a valid one.
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One warning until a credential could be read again.
    fn report(&self, camera: &CameraId, problem: &dyn fmt::Display) {
        if !std::mem::replace(&mut self.state().reported, true) {
            tracing::warn!(camera = %camera, problem = %problem, "the event source cannot log in to the camera");
        }
    }
}

impl<K: CredentialSource> CredentialSource for Gate<K> {
    type Error = GateError;

    fn credential(&self, camera: &CameraId) -> Result<Option<Credential>, GateError> {
        let credential = match self.0.source.credential(camera) {
            Ok(Some(credential)) => credential,
            Ok(None) => {
                self.report(camera, &"the camera has no stored credential");
                return Ok(None);
            }
            Err(e) => {
                self.report(camera, &e);
                return Err(GateError::Unreadable);
            }
        };
        let fingerprint = self.0.key.fingerprint(&credential);
        let mut state = self.state();
        state.reported = false;
        if let Some(refused) = state.refused {
            if refused.same(&fingerprint) {
                return Err(GateError::Refused);
            }
            state.refused = None;
            tracing::info!(camera = %camera, "the stored credential of the camera changed; its event source tries it");
        }
        state.offered = Some(fingerprint);
        Ok(Some(credential))
    }
}

#[cfg(test)]
mod tests;
