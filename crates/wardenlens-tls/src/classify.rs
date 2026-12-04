//! Mapping from rustls and I/O errors to the typed [`TlsHandshakeError`] (ERR-6: each variant names the observed cause).

use rustls::{CertificateError, PeerIncompatible};

use crate::TlsHandshakeError;

/// Classify a rustls error. The causes the policy cares about get their own variant; every other TLS refusal is
/// `Refused` with rustls's description (which never contains key material).
pub(crate) fn from_rustls(error: &rustls::Error) -> TlsHandshakeError {
    match error {
        rustls::Error::PeerIncompatible(PeerIncompatible::NoKxGroupsInCommon) => {
            TlsHandshakeError::NoKxGroupsInCommon
        }
        rustls::Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure) => {
            TlsHandshakeError::PinnedLeafMismatch
        }
        // A signature the pinned key does not verify, including a key of another algorithm than the pinned
        // certificate's (an impostor holding the public leaf and signing with, say, an Ed25519 or P-384 key).
        rustls::Error::InvalidCertificate(
            CertificateError::BadSignature
            | CertificateError::UnsupportedSignatureAlgorithmForPublicKeyContext { .. }
            | CertificateError::UnsupportedSignatureAlgorithmContext { .. },
        ) => TlsHandshakeError::BadSignature,
        other => TlsHandshakeError::Refused {
            cause: other.to_string(),
        },
    }
}

/// Classify the error of a `tokio-rustls` handshake: a TLS error travels inside an `io::Error` (kind `InvalidData`),
/// anything else is the transport failing.
pub(crate) fn from_io(error: &std::io::Error) -> TlsHandshakeError {
    match error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>())
    {
        Some(tls) => from_rustls(tls),
        None => TlsHandshakeError::Transport {
            kind: error.kind(),
            cause: error.to_string(),
        },
    }
}
