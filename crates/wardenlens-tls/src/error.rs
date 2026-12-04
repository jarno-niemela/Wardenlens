//! Typed errors of the TLS policy crate (ERR-2, ERR-6). No variant carries key material (SEC-6): the text of a
//! rustls or PEM error names a cause, never the bytes that were parsed.

use thiserror::Error;

use crate::identity::{MAX_CERTIFICATES, MAX_PEM_BYTES};

/// Building a TLS policy object failed: an identity, a pinned leaf, a trust anchor or a config.
#[derive(Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum TlsPolicyError {
    /// A PEM input is longer than the cap, so it was not parsed at all.
    #[error("pem input is {len} bytes, over the {MAX_PEM_BYTES}-byte cap")]
    PemTooLarge {
        /// The length of the rejected input.
        len: usize,
    },
    /// The certificate PEM holds no certificate.
    #[error("the certificate pem holds no certificate")]
    NoCertificate,
    /// The certificate PEM holds more certificates than the cap.
    #[error("the certificate pem holds more than {MAX_CERTIFICATES} certificates")]
    TooManyCertificates,
    /// The certificate PEM is not valid PEM, or a block is not a certificate.
    #[error("the certificate pem is malformed: {cause}")]
    BadCertificatePem {
        /// The parser's description (fixed text, never the input).
        cause: String,
    },
    /// A certificate was read but cannot be parsed as an X.509 certificate.
    #[error("a certificate cannot be parsed: {cause}")]
    BadCertificate {
        /// The parser's description (fixed text, never the input).
        cause: String,
    },
    /// The key PEM holds no private key.
    #[error("the key pem holds no private key")]
    NoPrivateKey,
    /// The key PEM holds an encrypted private key (PKCS#8 `ENCRYPTED PRIVATE KEY` or a legacy `Proc-Type` header),
    /// which this crate cannot use without a passphrase: decrypt it or provide an unencrypted key file.
    #[error("the key pem holds an encrypted private key; provide an unencrypted key")]
    EncryptedPrivateKey,
    /// The key PEM is not valid PEM, or its block is not a private key.
    #[error("the key pem is malformed: {cause}")]
    BadPrivateKeyPem {
        /// The parser's description (fixed text, never the input).
        cause: String,
    },
    /// The provider cannot use the private key (an unsupported algorithm, or a malformed key).
    #[error("the private key cannot be used: {cause}")]
    UnsupportedKey {
        /// The provider's description (never the key).
        cause: String,
    },
    /// The private key does not belong to the first certificate: the public keys differ.
    #[error("the private key does not match the first certificate")]
    KeyMismatch,
    /// The trust-anchor input is empty, so no server could ever be verified.
    #[error("no trust anchor was given")]
    NoTrustAnchor,
    /// A trust anchor was refused by the verifier's store.
    #[error("a trust anchor was refused: {cause}")]
    BadTrustAnchor {
        /// The store's description.
        cause: String,
    },
    /// The server name is not a valid DNS name or IP address.
    #[error("the server name is not a valid dns name or ip address")]
    BadServerName,
    /// rustls refused to build a config from the policy (the protocol versions or the provider).
    #[error("the tls config cannot be built: {cause}")]
    Config {
        /// rustls's description.
        cause: String,
    },
}

/// A TLS handshake did not complete. The variant names the observed cause (ERR-6).
#[derive(Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum TlsHandshakeError {
    /// The client and the server share no key-exchange group (a client offering only groups outside the policy list).
    #[error("no key-exchange group in common with the peer")]
    NoKxGroupsInCommon,
    /// The server's end-entity certificate is not the pinned leaf (the health probe, ADR 0016 section 4a).
    #[error("pinned leaf mismatch: the server presented a different certificate")]
    PinnedLeafMismatch,
    /// The server proved a signature the pinned leaf's key does not verify (a presented leaf with another key).
    #[error("bad handshake signature: the peer does not hold the certificate's private key")]
    BadSignature,
    /// The local policy or the peer refused the handshake for another TLS reason (version, ALPN, name, issuer).
    #[error("tls handshake refused: {cause}")]
    Refused {
        /// rustls's description of the cause (a protocol alert or a policy refusal; never key material).
        cause: String,
    },
    /// The transport failed before the handshake finished (the stream closed or errored).
    #[error("transport error during the tls handshake ({kind:?}): {cause}")]
    Transport {
        /// The I/O error kind.
        kind: std::io::ErrorKind,
        /// The I/O error's text.
        cause: String,
    },
}
