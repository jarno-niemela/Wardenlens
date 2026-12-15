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

/// What the `-----BEGIN` and `-----END` lines of a PEM input say about private keys and section boundaries.
#[derive(Debug, PartialEq, Eq)]
enum LabelScan {
    /// No encrypted key, no private-key label the parser would skip, no section opened inside another.
    Clean,
    /// An encrypted key: a label naming `ENCRYPTED PRIVATE KEY` (any case, any run of spaces) or the legacy
    /// `Proc-Type: 4,ENCRYPTED`.
    Encrypted,
    /// A label that contains `PRIVATE KEY` (any case, a run of spaces counting as one) and is not one of the three
    /// kinds the parser yields (`OPENSSH PRIVATE KEY`, `DSA PRIVATE KEY`, a lowercase spelling, a label with a stray
    /// space): the parser skips such a section, so a plain key beside it would load as if the file held one key.
    UnknownPrivateKey,
    /// A `-----BEGIN` line while an earlier section has no `-----END` line yet. The parser keeps the open section's
    /// base64 buffer across the new `BEGIN`, so the next section swallows it (an unknown label clears it, a known one
    /// decodes it as that kind) and a key can vanish from the count without an error.
    OpenSection,
}

/// The label of a PEM `-----BEGIN` line, cut the way the parser (rustls-pki-types 1.16 `pem.rs` `read`) cuts it: the
/// line starts with the exact text `-----BEGIN `, the trailing dashes, spaces and CR are skipped, five dashes are
/// needed, and the label is what lies between. `None` for a line that is not a section start or whose dashes are
/// wrong (the parser reports that itself).
fn begin_label(line: &[u8]) -> Option<&[u8]> {
    let rest = line.strip_prefix(b"-----BEGIN ")?;
    let (mut dashes, mut cut) = (0_usize, rest.len());
    for (i, &b) in rest.iter().enumerate().rev() {
        match b {
            b'-' => {
                dashes = dashes.saturating_add(1);
                cut = i;
            }
            b'\n' | b'\r' | b' ' => {}
            _ => break,
        }
    }
    (dashes == 5).then(|| rest.get(..cut)).flatten()
}

/// Whether `line` closes the open section `label`, by the parser's end-line rule (`SectionLabel::is_end`): the line
/// starts with `-----END `, then the exact label, then at least five dashes (anything may follow them).
fn is_end_line(line: &[u8], label: &[u8]) -> bool {
    line.strip_prefix(b"-----END ")
        .and_then(|rest| rest.strip_prefix(label))
        .is_some_and(|rest| rest.starts_with(b"-----"))
}

/// `label` upper-cased with every run of spaces and tabs collapsed to one space, so `private  key` reads as
/// `PRIVATE KEY` for the substring searches.
fn normalized_label(label: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(label.len());
    let mut in_gap = false;
    for &b in label {
        if b == b' ' || b == b'\t' {
            if !in_gap {
                out.push(b' ');
            }
            in_gap = true;
        } else {
            out.push(b.to_ascii_uppercase());
            in_gap = false;
        }
    }
    out
}

/// Scan every line of `pem` (split on `\n` or `\r`, as the parser does) for encrypted and unknown private-key labels
/// and for a `BEGIN` line that arrives while a section is still open. Known kinds are compared exactly, as the parser
/// does; the `ENCRYPTED PRIVATE KEY` and `PRIVATE KEY` searches run on the label with its case folded and its space
/// runs collapsed, so a lowercase `encrypted private key` section is refused as encrypted (the parser would skip it,
/// and a key beside it must not load) and `PRIVATE  KEY` as an unknown label. A real single-key file is exact, so
/// none of this refuses one.
fn scan_labels(pem: &[u8]) -> LabelScan {
    const KNOWN: [&[u8]; 3] = [b"PRIVATE KEY", b"EC PRIVATE KEY", b"RSA PRIVATE KEY"];
    let has = |hay: &[u8], needle: &[u8]| hay.windows(needle.len()).any(|w| w == needle);
    let (mut unknown, mut overlap) = (false, false);
    let mut open: Option<&[u8]> = None;
    for line in pem.split(|b| *b == b'\n' || *b == b'\r') {
        // The parser tests for a BEGIN line first, so a BEGIN line never closes a section.
        if let Some(label) = begin_label(line) {
            if open.is_some() {
                overlap = true;
            }
            open = Some(label);
            let norm = normalized_label(label);
            if has(&norm, b"ENCRYPTED PRIVATE KEY") {
                return LabelScan::Encrypted;
            }
            if has(&norm, b"PRIVATE KEY") && !KNOWN.contains(&label) {
                unknown = true;
            }
        } else if open.is_some_and(|label| is_end_line(line, label)) {
            open = None;
        }
    }
    if pem
        .windows(b"Proc-Type: 4,ENCRYPTED".len())
        .any(|w| w == b"Proc-Type: 4,ENCRYPTED")
    {
        return LabelScan::Encrypted;
    }
    if unknown {
        LabelScan::UnknownPrivateKey
    } else if overlap {
        LabelScan::OpenSection
    } else {
        LabelScan::Clean
    }
}

/// Whether `der` is exactly one DER value: a SEQUENCE (`0x30`) whose header (tag plus short- or long-form length) and
/// content together fill the buffer. A private key of the three kinds is one SEQUENCE; bytes after it are ignored by
/// the key loader, so a second key glued on behind the first would load unseen. Bounded and total: checked
/// arithmetic, no indexing, no panic. Indefinite length (`0x80`) and a length of more bytes than the input holds or
/// than a `usize` holds are refused.
fn is_single_der_sequence(der: &[u8]) -> bool {
    let Some((&0x30, rest)) = der.split_first() else {
        return false;
    };
    let Some((&first, rest)) = rest.split_first() else {
        return false;
    };
    let (header, content) = if first < 0x80 {
        (2_usize, usize::from(first))
    } else {
        let n = usize::from(first & 0x7f);
        // 0x80 (indefinite) is n == 0; more length bytes than a usize or than the input has are refused.
        if n == 0 || n > size_of::<usize>() {
            return false;
        }
        let Some(len_bytes) = rest.get(..n) else {
            return false;
        };
        let mut content = 0_usize;
        for &b in len_bytes {
            let Some(next) = content
                .checked_mul(256)
                .and_then(|c| c.checked_add(usize::from(b)))
            else {
                return false;
            };
            content = next;
        }
        (n.saturating_add(2), content)
    };
    header.checked_add(content) == Some(der.len())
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
        if scan_labels(pem) == LabelScan::Encrypted {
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
/// section 8.3, "exactly one key"), on any of:
/// * a file that holds an encrypted key anywhere (a label naming `ENCRYPTED PRIVATE KEY` in any case, or the legacy
///   `Proc-Type: 4,ENCRYPTED` header), beside a plain key or not;
/// * a file with any other `BEGIN` label containing `PRIVATE KEY` that is not one of the three kinds (`OPENSSH
///   PRIVATE KEY`, `DSA PRIVATE KEY`, ...), which the parser would skip;
/// * a file with any `BEGIN` line (of any label) that arrives while an earlier section has no `END` line yet: the
///   parser keeps the open section's base64 across the new `BEGIN`, so the next section would swallow it and the key
///   would vanish from the count;
/// * a file with any section the parser cannot read, even one after the first key (the first error ends the count);
/// * a key section whose decoded bytes are not exactly one DER `SEQUENCE`. The parser does not clear its base64
///   buffer at a second `BEGIN` line, so a key that lost its `END` line followed by a second key, or one section whose
///   base64 is key A then key B, decodes as one section, and the key loader would take A and ignore B.
///
/// Accepted case, not a defect: a PKCS#8 key whose optional `[0]` attributes field holds another key's DER is one
/// key with opaque attributes. No reader can load the inner key, so the count is 1 and the outer key loads.
///
/// Each decoded DER buffer is zeroized as it is dropped.
///
/// # Errors
/// [`TlsPolicyError::PemTooLarge`] when `pem` is over the 64 KiB limit; [`TlsPolicyError::EncryptedPrivateKey`] when
/// it holds an encrypted key; [`TlsPolicyError::BadPrivateKeyPem`] with fixed text (never key bytes) for an unknown
/// private-key label, a section that starts inside another, the first section that does not parse, or a key section with data after the key.
pub fn private_key_section_count(pem: &[u8]) -> Result<usize, TlsPolicyError> {
    if pem.len() > MAX_PEM_BYTES {
        return Err(TlsPolicyError::PemTooLarge { len: pem.len() });
    }
    match scan_labels(pem) {
        LabelScan::Encrypted => return Err(TlsPolicyError::EncryptedPrivateKey),
        LabelScan::UnknownPrivateKey => {
            return Err(TlsPolicyError::BadPrivateKeyPem {
                cause: UNKNOWN_PRIVATE_KEY_LABEL.to_owned(),
            });
        }
        LabelScan::OpenSection => {
            return Err(TlsPolicyError::BadPrivateKeyPem {
                cause: OPEN_SECTION.to_owned(),
            });
        }
        LabelScan::Clean => {}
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
            if !is_single_der_sequence(&der) {
                return Err(TlsPolicyError::BadPrivateKeyPem {
                    cause: DATA_AFTER_KEY.to_owned(),
                });
            }
            count = count.saturating_add(1);
        }
    }
    Ok(count)
}

/// Fixed cause for a `BEGIN` label that names a private key of a kind the parser skips.
const UNKNOWN_PRIVATE_KEY_LABEL: &str = "a pem section has an unsupported private key label";
/// Fixed cause for a `BEGIN` line that arrives before the previous section's `END` line.
const OPEN_SECTION: &str = "a pem section starts before the previous one ends";
/// Fixed cause for a key section whose bytes are not exactly one DER value.
const DATA_AFTER_KEY: &str = "a private key section has data after the key";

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

#[cfg(test)]
mod tests {
    use super::{LabelScan, begin_label, is_single_der_sequence, scan_labels};

    /// `0x30`, a length encoding, and `content` zero bytes.
    fn seq(len_enc: &[u8], content: usize) -> Vec<u8> {
        let mut v = vec![0x30];
        v.extend_from_slice(len_enc);
        v.resize(v.len().saturating_add(content), 0);
        v
    }

    #[test]
    fn the_der_length_decoder_accepts_exactly_one_value() {
        let mut one_extra = seq(&[0x05], 5);
        one_extra.push(0);
        let mut long_extra = seq(&[0x81, 0x90], 0x90);
        long_extra.push(0);
        let cases: Vec<(&str, Vec<u8>, bool)> = vec![
            ("empty", vec![], false),
            ("tag only", vec![0x30], false),
            ("short form exact", seq(&[0x05], 5), true),
            ("short form empty content", vec![0x30, 0x00], true),
            ("short form 0x7f exact", seq(&[0x7f], 0x7f), true),
            ("short form one extra byte", one_extra, false),
            ("short form truncated", seq(&[0x05], 4), false),
            (
                "not a sequence",
                {
                    let mut v = seq(&[0x05], 5);
                    v[0] = 0x31;
                    v
                },
                false,
            ),
            ("long form 1 byte exact", seq(&[0x81, 0x90], 0x90), true),
            ("long form 1 byte extra", long_extra, false),
            (
                "long form 1 byte truncated",
                seq(&[0x81, 0x90], 0x8f),
                false,
            ),
            (
                "long form 2 bytes exact",
                seq(&[0x82, 0x01, 0x00], 256),
                true,
            ),
            (
                "long form 2 bytes truncated",
                seq(&[0x82, 0x01, 0x00], 255),
                false,
            ),
            (
                "long form 2 bytes extra",
                seq(&[0x82, 0x01, 0x00], 257),
                false,
            ),
            ("indefinite length", seq(&[0x80], 5), false),
            (
                "more length bytes than input",
                vec![0x30, 0x84, 0x00, 0x00],
                false,
            ),
            ("length byte missing", vec![0x30], false),
            (
                "length overflows usize",
                {
                    let mut v = vec![0x30, 0x88];
                    v.extend_from_slice(&[0xff; 8]);
                    v
                },
                false,
            ),
            (
                "more length bytes than a usize",
                {
                    let mut v = vec![0x30, 0x89];
                    v.extend_from_slice(&[0; 9]);
                    v
                },
                false,
            ),
            (
                "huge length, tiny input",
                vec![0x30, 0x84, 0xff, 0xff, 0xff, 0xff],
                false,
            ),
        ];
        for (what, der, want) in cases {
            assert_eq!(is_single_der_sequence(&der), want, "{what}");
        }
    }

    #[test]
    fn begin_lines_are_cut_as_the_parser_cuts_them() {
        let cases: [(&[u8], Option<&[u8]>); 7] = [
            (b"-----BEGIN PRIVATE KEY-----", Some(b"PRIVATE KEY")),
            (b"-----BEGIN PRIVATE KEY--- --", Some(b"PRIVATE KEY")),
            (b"-----BEGIN PRIVATE KEY----- ", Some(b"PRIVATE KEY")),
            (b"-----BEGIN PRIVATE KEY----", None),
            (b"-----BEGIN PRIVATE KEY", None),
            (b" -----BEGIN PRIVATE KEY-----", None),
            (b"-----BEGIN CERTIFICATE-----", Some(b"CERTIFICATE")),
        ];
        for (line, want) in cases {
            assert_eq!(begin_label(line), want, "{}", String::from_utf8_lossy(line));
        }
    }

    #[test]
    fn labels_are_classified() {
        let cases: [(&str, LabelScan); 9] = [
            ("-----BEGIN PRIVATE KEY-----\n", LabelScan::Clean),
            ("-----BEGIN EC PRIVATE KEY-----\r", LabelScan::Clean),
            ("-----BEGIN CERTIFICATE-----\n", LabelScan::Clean),
            (
                "-----BEGIN ENCRYPTED PRIVATE KEY--- --\n",
                LabelScan::Encrypted,
            ),
            (
                "-----BEGIN encrypted private key-----\n",
                LabelScan::Encrypted,
            ),
            (
                "-----BEGIN OPENSSH PRIVATE KEY-----\n",
                LabelScan::UnknownPrivateKey,
            ),
            (
                "-----BEGIN DSA PRIVATE KEY-----\n",
                LabelScan::UnknownPrivateKey,
            ),
            (
                "-----BEGIN private key-----\n",
                LabelScan::UnknownPrivateKey,
            ),
            ("Proc-Type: 4,ENCRYPTED\n", LabelScan::Encrypted),
        ];
        for (text, want) in cases {
            assert_eq!(scan_labels(text.as_bytes()), want, "{text}");
        }
    }
}
