//! Body ciphers (note section 5): none, the fixed-key XOR and AES-128-CFB128, and the choice
//! between them per message.

use std::fmt;

use aws_lc_rs::cipher::{
    AES_128, DecryptingKey, DecryptionContext, EncryptingKey, EncryptionContext, UnboundCipherKey,
};
use aws_lc_rs::iv::FixedLength;
use thiserror::Error;
use zeroize::{Zeroize, Zeroizing};

use crate::MsgId;

/// The 8-byte XOR key, a protocol constant (note 5.2).
const XOR_KEY: [u8; 8] = [0x1f, 0x2d, 0x3c, 0x4b, 0x5a, 0x69, 0x78, 0xff];
/// The 16-byte AES IV, a protocol constant: the ASCII of `0123456789abcdef` (note 5.3).
const AES_IV: [u8; 16] = *b"0123456789abcdef";

/// The AES-128 key of a session, derived by [`crate::aes_key`] (note 5.3).
///
/// The key is password-equivalent for the session, so `Debug` never shows it (SEC-6) and the
/// bytes are wiped on drop.
pub struct AesKey([u8; 16]);

impl AesKey {
    pub(crate) fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }
}

impl fmt::Debug for AesKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AesKey(<redacted>)")
    }
}

impl Drop for AesKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// What the camera's nonce reply negotiated for the session (note 5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protection {
    /// Level `00`: no body encryption.
    None,
    /// Level `01`: the fixed-key XOR for every body.
    Xor,
    /// Level `02` or `12`: XOR for login messages, AES-128-CFB128 after login.
    Aes,
}

/// What to do with the reply level `03` (note 5.1, question Q2). neolink rejects it although one
/// of its own samples decodes with XOR; `reolink_aio` treats it as AES. The session layer chooses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level03Policy {
    /// Refuse it ([`CipherError::UnsupportedLevel`]); the note's recommendation until a capture
    /// shows what the camera does.
    Reject,
    /// Treat it as AES, as `reolink_aio` does.
    Aes,
    /// Treat it as XOR, as neolink's sample decodes.
    Xor,
}

impl Protection {
    /// Maps the level byte `LL` of a nonce reply to a protection (note 5.1).
    ///
    /// The camera picks the level, not Wardenlens: it may answer with a level below the one
    /// requested, including `00` (no encryption), and an attacker on the LAN can forge such a
    /// reply. This function accepts every level it knows and sets no minimum. The session layer
    /// (#317) must record the level it asked for and the level it got, and count a lower one as
    /// a downgrade.
    ///
    /// # Errors
    ///
    /// [`CipherError::UnsupportedLevel`] for any level but `00`, `01`, `02`, `12` and, per
    /// `level_03`, `03`.
    pub fn from_level(level: u8, level_03: Level03Policy) -> Result<Self, CipherError> {
        match (level, level_03) {
            (0x00, _) => Ok(Self::None),
            (0x01, _) | (0x03, Level03Policy::Xor) => Ok(Self::Xor),
            (0x02 | 0x12, _) | (0x03, Level03Policy::Aes) => Ok(Self::Aes),
            _ => Err(CipherError::UnsupportedLevel(level)),
        }
    }
}

/// The cipher applied to one body segment.
#[derive(Debug, Clone, Copy)]
pub enum BodyCipher<'k> {
    /// No encryption.
    None,
    /// The XOR with the given offset, the header's channel byte (note 5.2).
    Xor {
        /// The offset, byte 12 of the header.
        offset: u8,
    },
    /// AES-128-CFB128 with the fixed IV (note 5.3).
    Aes(&'k AesKey),
}

/// A cipher failure. No variant carries key, plaintext or ciphertext.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum CipherError {
    /// The negotiated level is not one the session accepts (note 5.1).
    #[error("encryption level {0:#04x} is not supported")]
    UnsupportedLevel(u8),
    /// AES was negotiated but no key was derived yet, and a non-login message needs it.
    #[error("message {0} needs the session aes key, which was not derived")]
    AesKeyMissing(u32),
    /// The AES library refused the operation.
    #[error("aes operation failed")]
    Aes,
}

/// XOR (note 5.2): byte `i` of the segment is combined by XOR with the key byte at index `(offset + i) mod 8` and with
/// `offset`. The operation is its own inverse.
fn xor_in_place(data: &mut [u8], offset: u8) {
    let start = usize::from(offset & 0x07);
    for (b, k) in data.iter_mut().zip(XOR_KEY.iter().cycle().skip(start)) {
        *b ^= k ^ offset;
    }
}

fn aes_key(key: &AesKey) -> Result<UnboundCipherKey, CipherError> {
    UnboundCipherKey::new(&AES_128, &key.0).map_err(|_| CipherError::Aes)
}

impl BodyCipher<'_> {
    /// Encrypts one segment (an extension or a payload) from a fresh cipher state (note 5.3,
    /// "fresh IV per segment"). The output has the input's length.
    ///
    /// # Errors
    ///
    /// [`CipherError::Aes`] if the AES library fails.
    pub fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, CipherError> {
        // The copy is wiped if sealing fails part-way; on success the sealed bytes move out.
        let mut out = Zeroizing::new(plain.to_vec());
        match self {
            Self::None => {}
            Self::Xor { offset } => xor_in_place(&mut out, *offset),
            Self::Aes(key) => {
                if !out.is_empty() {
                    let k = EncryptingKey::cfb128(aes_key(key)?).map_err(|_| CipherError::Aes)?;
                    k.less_safe_encrypt(
                        &mut out,
                        EncryptionContext::Iv128(FixedLength::from(AES_IV)),
                    )
                    .map_err(|_| CipherError::Aes)?;
                }
            }
        }
        Ok(std::mem::take(&mut *out))
    }

    /// Decrypts one segment from a fresh cipher state. The output has the input's length. The
    /// result is not checked: a wrong key or level gives bytes the XML parser then refuses.
    ///
    /// # Errors
    ///
    /// [`CipherError::Aes`] if the AES library fails.
    pub fn unseal(&self, sealed: &[u8]) -> Result<Vec<u8>, CipherError> {
        let mut out = sealed.to_vec();
        match self {
            Self::None => {}
            Self::Xor { offset } => xor_in_place(&mut out, *offset),
            Self::Aes(key) => {
                if !out.is_empty() {
                    let k = DecryptingKey::cfb128(aes_key(key)?).map_err(|_| CipherError::Aes)?;
                    k.decrypt(
                        &mut out,
                        DecryptionContext::Iv128(FixedLength::from(AES_IV)),
                    )
                    .map_err(|_| CipherError::Aes)?;
                }
            }
        }
        Ok(out)
    }
}

/// The crypto state of one connection: the negotiated protection and, after login, the AES key.
#[derive(Debug)]
pub struct Session {
    protection: Protection,
    key: Option<AesKey>,
}

impl Session {
    /// A session with the negotiated `protection` and no AES key yet.
    #[must_use]
    pub fn new(protection: Protection) -> Self {
        Self {
            protection,
            key: None,
        }
    }

    /// Stores the key derived by [`crate::aes_key`]; call it before the login request is built.
    #[must_use]
    pub fn with_key(mut self, key: AesKey) -> Self {
        self.key = Some(key);
        self
    }

    /// The negotiated protection.
    #[must_use]
    pub fn protection(&self) -> Protection {
        self.protection
    }

    /// The cipher for a message with this id and channel byte (note 5.3): login messages
    /// (id 1) are never AES, even when AES was negotiated; every other message uses the
    /// negotiated protection.
    ///
    /// # Errors
    ///
    /// [`CipherError::AesKeyMissing`] for a non-login message when AES was negotiated and no key
    /// was stored.
    pub fn cipher_for(&self, msg_id: u32, channel: u8) -> Result<BodyCipher<'_>, CipherError> {
        match self.protection {
            Protection::None => Ok(BodyCipher::None),
            Protection::Xor => Ok(BodyCipher::Xor { offset: channel }),
            Protection::Aes if MsgId::from_u32(msg_id) == MsgId::Login => {
                Ok(BodyCipher::Xor { offset: channel })
            }
            Protection::Aes => self
                .key
                .as_ref()
                .map(BodyCipher::Aes)
                .ok_or(CipherError::AesKeyMissing(msg_id)),
        }
    }
}
