//! Certificate material parsed from PEM bytes inside the crate: the server identity, the pinned leaf and trust anchors.
//! No file I/O: the caller (through `wardenlens-fsutil`, ADR 0009 section 8.3) passes bytes in. Input is bounded
//! (SEC-2): at most [`MAX_PEM_BYTES`] bytes per input and [`MAX_CERTIFICATES`] certificates per chain.

use std::fmt;
use std::sync::Arc;

use rustls::InconsistentKeys;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::{PemObject, SectionKind};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::sign::CertifiedKey;
use zeroize::Zeroizing;

use crate::TlsPolicyError;

/// The cap on one PEM input (64 KiB, ADR 0016 section 4a and ADR 0009 section 8.3).
pub(crate) const MAX_PEM_BYTES: usize = 64 * 1024;
/// The cap on certificates in one chain (ADR 0016 section 4a).
pub(crate) const MAX_CERTIFICATES: usize = 4;

/// Fixed text for a PEM parser error. **Never** the parser's `Display` or `Debug`: in rustls-pki-types 1.16.0 the
/// `MissingSectionEnd` and `IllegalSectionStart` variants carry input bytes (a malformed key with its newlines
/// flattened puts the whole base64 key in the message), and `Base64Decode` carries the decoder's description of the
/// offending byte. SEC-6.
fn pem_error_text(error: &rustls::pki_types::pem::Error) -> &'static str {
    use rustls::pki_types::pem::Error;
    match error {
        Error::MissingSectionEnd { .. } => "a pem section has no end marker line",
        Error::IllegalSectionStart { .. } => "a pem section start line is malformed",
        Error::Base64Decode(_) => "a pem section is not valid base64",
        Error::SectionTooLarge => "a pem section is too large",
        Error::Io(_) => "the pem input could not be read",
        _ => "the pem input is malformed",
    }
}

/// Whether the PEM holds an encrypted private key (PKCS#8 `ENCRYPTED PRIVATE KEY`, or the legacy `Proc-Type` header).
fn holds_encrypted_key(pem: &[u8]) -> bool {
    let has = |needle: &[u8]| pem.windows(needle.len()).any(|w| w == needle);
    has(b"-----BEGIN ENCRYPTED PRIVATE KEY-----") || has(b"Proc-Type: 4,ENCRYPTED")
}

/// Parse the certificates of a PEM input, in order, within the caps.
pub(crate) fn parse_certificates(
    pem: &[u8],
) -> Result<Vec<CertificateDer<'static>>, TlsPolicyError> {
    if pem.len() > MAX_PEM_BYTES {
        return Err(TlsPolicyError::PemTooLarge { len: pem.len() });
    }
    let mut chain = Vec::new();
    for item in CertificateDer::pem_slice_iter(pem) {
        let cert = item.map_err(|e| TlsPolicyError::BadCertificatePem {
            cause: pem_error_text(&e).to_owned(),
        })?;
        if chain.len() == MAX_CERTIFICATES {
            return Err(TlsPolicyError::TooManyCertificates);
        }
        chain.push(cert);
    }
    if chain.is_empty() {
        return Err(TlsPolicyError::NoCertificate);
    }
    Ok(chain)
}

fn parse_private_key(pem: &[u8]) -> Result<PrivateKeyDer<'static>, TlsPolicyError> {
    if pem.len() > MAX_PEM_BYTES {
        return Err(TlsPolicyError::PemTooLarge { len: pem.len() });
    }
    PrivateKeyDer::from_pem_slice(pem).map_err(|e| {
        if holds_encrypted_key(pem) {
            return TlsPolicyError::EncryptedPrivateKey;
        }
        match e {
            rustls::pki_types::pem::Error::NoItemsFound => TlsPolicyError::NoPrivateKey,
            other => TlsPolicyError::BadPrivateKeyPem {
                cause: pem_error_text(&other).to_owned(),
            },
        }
    })
}

/// How many private-key sections (PKCS#8 `PRIVATE KEY`, SEC1 `EC PRIVATE KEY`, PKCS#1 `RSA PRIVATE KEY`) the PEM
/// parser itself yields from `pem`, counted by the very parser [`ServerIdentity::from_pem`] uses, so the count cannot
/// differ from what the parser sees (line ends, spaced dashes). A caller that wants exactly one key refuses a count
/// above 1 before the parse, because the parse takes the first key and ignores the rest. Fails closed (ADR 0009
/// section 8.3, "exactly one key"): a file that holds an encrypted key anywhere, beside a plain key or not, and a file
/// with any section the parser cannot read, even one after the first key, is refused, so nothing past a broken
/// section goes uncounted. Each decoded DER buffer is zeroized as it is dropped.
///
/// # Errors
/// [`TlsPolicyError::PemTooLarge`] when `pem` is over the 64 KiB limit; [`TlsPolicyError::EncryptedPrivateKey`] when
/// it holds an encrypted key; [`TlsPolicyError::BadPrivateKeyPem`] with the parser's error text (never key bytes) for
/// the first section that does not parse.
pub fn private_key_section_count(pem: &[u8]) -> Result<usize, TlsPolicyError> {
    if pem.len() > MAX_PEM_BYTES {
        return Err(TlsPolicyError::PemTooLarge { len: pem.len() });
    }
    if holds_encrypted_key(pem) {
        return Err(TlsPolicyError::EncryptedPrivateKey);
    }
    let mut count = 0_usize;
    for item in <(SectionKind, Vec<u8>)>::pem_slice_iter(pem) {
        let (kind, der) = item.map_err(|e| TlsPolicyError::BadPrivateKeyPem {
            cause: pem_error_text(&e).to_owned(),
        })?;
        let der = Zeroizing::new(der);
        if matches!(
            kind,
            SectionKind::PrivateKey | SectionKind::EcPrivateKey | SectionKind::RsaPrivateKey
        ) {
            count = count.saturating_add(1);
        }
        drop(der);
    }
    Ok(count)
}

/// A server certificate chain and its private key, parsed and checked. Opaque: it holds no raw bytes a caller can read
/// back, and its `Debug` output names no key material (SEC-6).
#[derive(Clone)]
pub struct ServerIdentity {
    pub(crate) certified: Arc<CertifiedKey>,
}

impl ServerIdentity {
    /// Parse a certificate chain (leaf first) and a private key (PKCS#8, SEC1 `EC PRIVATE KEY` or PKCS#1) from PEM
    /// bytes, and check that the key belongs to the leaf.
    ///
    /// # Errors
    /// [`TlsPolicyError::PemTooLarge`], [`NoCertificate`](TlsPolicyError::NoCertificate),
    /// [`TooManyCertificates`](TlsPolicyError::TooManyCertificates),
    /// [`BadCertificatePem`](TlsPolicyError::BadCertificatePem), [`NoPrivateKey`](TlsPolicyError::NoPrivateKey),
    /// [`BadPrivateKeyPem`](TlsPolicyError::BadPrivateKeyPem), [`UnsupportedKey`](TlsPolicyError::UnsupportedKey),
    /// [`BadCertificate`](TlsPolicyError::BadCertificate) or [`KeyMismatch`](TlsPolicyError::KeyMismatch).
    pub fn from_pem(cert_pem: &[u8], key_pem: &[u8]) -> Result<Self, TlsPolicyError> {
        Self::build(cert_pem, key_pem, true)
    }

    /// As [`from_pem`](Self::from_pem) without the key-to-leaf check: the impostor server of the health-probe tests.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn from_pem_unchecked(
        cert_pem: &[u8],
        key_pem: &[u8],
    ) -> Result<Self, TlsPolicyError> {
        Self::build(cert_pem, key_pem, false)
    }

    fn build(cert_pem: &[u8], key_pem: &[u8], check_match: bool) -> Result<Self, TlsPolicyError> {
        let chain = parse_certificates(cert_pem)?;
        let key = parse_private_key(key_pem)?;
        let provider: Arc<CryptoProvider> = crate::provider::provider();
        let signer = provider.key_provider.load_private_key(key).map_err(|e| {
            TlsPolicyError::UnsupportedKey {
                cause: e.to_string(),
            }
        })?;
        let certified = CertifiedKey::new(chain, signer);
        if check_match {
            match certified.keys_match() {
                // `Unknown`: the signer cannot give its public key; rustls itself accepts that (`CertifiedKey::from_der`).
                Ok(()) | Err(rustls::Error::InconsistentKeys(InconsistentKeys::Unknown)) => {}
                Err(rustls::Error::InconsistentKeys(_)) => return Err(TlsPolicyError::KeyMismatch),
                Err(other) => {
                    return Err(TlsPolicyError::BadCertificate {
                        cause: other.to_string(),
                    });
                }
            }
        }
        Ok(Self {
            certified: Arc::new(certified),
        })
    }
}

impl fmt::Debug for ServerIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerIdentity")
            .field("certificates", &self.certified.cert.len())
            .finish_non_exhaustive()
    }
}

/// The certificate the health probe expects the server to present: the first certificate of `api.tls_cert_file`
/// (ADR 0016 section 4a). Opaque.
#[derive(Clone, PartialEq, Eq)]
pub struct ExpectedLeaf {
    pub(crate) der: CertificateDer<'static>,
}

impl ExpectedLeaf {
    /// Parse the PEM bytes of the certificate file; the first certificate is the leaf. The same caps as the server
    /// identity apply (64 KiB, 4 certificates).
    ///
    /// # Errors
    /// [`TlsPolicyError::PemTooLarge`], [`NoCertificate`](TlsPolicyError::NoCertificate),
    /// [`TooManyCertificates`](TlsPolicyError::TooManyCertificates) or
    /// [`BadCertificatePem`](TlsPolicyError::BadCertificatePem) or
    /// [`BadCertificate`](TlsPolicyError::BadCertificate) (the first block is not an X.509 certificate, as
    /// [`ServerIdentity::from_pem`] would refuse it; the pin compares the DER bytes).
    pub fn from_pem(cert_pem: &[u8]) -> Result<Self, TlsPolicyError> {
        let der = parse_certificates(cert_pem)?
            .into_iter()
            .next()
            .ok_or(TlsPolicyError::NoCertificate)?;
        rustls::server::ParsedCertificate::try_from(&der).map_err(|e| {
            TlsPolicyError::BadCertificate {
                cause: e.to_string(),
            }
        })?;
        Ok(Self { der })
    }
}

impl fmt::Debug for ExpectedLeaf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExpectedLeaf")
            .field("der_len", &self.der.as_ref().len())
            .finish()
    }
}
