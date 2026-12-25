//! The credential of a camera, withheld while it may not be sent (ADR 0012 5.4).
//!
//! [`Gate`] sits between the driver and the real [`CredentialSource`]. The driver reads the
//! credential at every connect attempt before it asks for a connection, so this is the one place
//! every attempt passes: here it waits for its turn at the host ([`Seat`]), and a refused credential
//! gives an error, so nothing is dialled. What the host refused for another camera, and when it may
//! be sent once more, is in [`super::hosts`].
//!
//! A refusal is forgotten only when the camera has accepted another credential: one that was stored
//! and never tried, or was refused as well, does not free an older one.
//!
//! A credential is remembered as its keyed fingerprint, never as its value. ADR 0012 5.4 keeps
//! the fingerprint in an index table under a key in the vault, so that a refusal survives a
//! restart. Neither exists yet: here both live in memory, and each start of the service may send
//! a refused credential once more.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use aws_lc_rs::constant_time::verify_slices_are_equal;
use aws_lc_rs::hmac;
use aws_lc_rs::rand::SystemRandom;
use secrecy::ExposeSecret;
use wardenlens_core::camera::{CameraId, Credential, CredentialSource};

use super::hosts::{Refused, Seat};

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
    pub(super) fn fingerprint(&self, credential: &Credential) -> Fingerprint {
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
pub(super) struct Fingerprint(hmac::Tag);

impl Fingerprint {
    pub(super) fn same(&self, other: &Self) -> bool {
        verify_slices_are_equal(self.0.as_ref(), other.0.as_ref()).is_ok()
    }
}

/// Why the gate gave no credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum GateError {
    /// The host refused this credential.
    #[error("the camera refused the stored credential")]
    Refused,
    /// The credential source failed; the cause was logged.
    #[error("the camera credential could not be read")]
    Unreadable,
}

struct Inner<K> {
    source: K,
    seat: Arc<Seat>,
    /// Whether the log already says that there is no usable credential.
    reported: AtomicBool,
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
    pub(super) fn new(source: K, seat: Arc<Seat>) -> Self {
        Self(Arc::new(Inner {
            source,
            seat,
            reported: AtomicBool::new(false),
        }))
    }

    /// One warning until a credential could be read again.
    fn report(&self, camera: &CameraId, problem: &dyn fmt::Display) {
        if !self.0.reported.swap(true, Ordering::Relaxed) {
            tracing::warn!(camera = %camera, problem = %problem, "the event source cannot log in to the camera");
        }
    }
}

impl<K: CredentialSource + Send + Sync> CredentialSource for Gate<K> {
    type Error = GateError;

    async fn credential(&self, camera: &CameraId) -> Result<Option<Credential>, GateError> {
        self.0.seat.take_turn().await;
        let credential = match self.0.source.credential(camera).await {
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
        self.0.reported.store(false, Ordering::Relaxed);
        self.0
            .seat
            .offer(&credential)
            .map_err(|Refused| GateError::Refused)?;
        Ok(Some(credential))
    }
}

#[cfg(test)]
mod tests;
