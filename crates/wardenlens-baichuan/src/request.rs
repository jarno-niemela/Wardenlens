//! Building the requests Wardenlens sends (note section 7). This is the one place that decides
//! the header class, the status, the payload offset and the cipher of an outgoing frame.

use thiserror::Error;
use zeroize::Zeroizing;

use crate::body::{BodyError, DECL};
use crate::cipher::{CipherError, Session};
use crate::header::{Header, LONG_HEADER_LEN, LongClass, ShortClass, Tag, Variant};
use crate::login::{LoginDigest, login_body};
use crate::ports::{ServiceEntry, SetPortsForm, set_ports_body};

/// The largest message the camera accepts, header included (note 10.2: `reolink_aio` caps its
/// own messages at 38,000 bytes because the camera closes the connection above 40,000).
pub const MAX_OUTGOING_MESSAGE: usize = 38_000;

/// The marker byte of a request's 20-byte header (note 3.1).
const REQUEST_MARKER: u8 = 0xdc;

/// A request of the subset. Nothing else is ever built (ADR 0012 5.1 as amended by #316).
#[derive(Debug)]
pub enum Request {
    /// The nonce request (note 6.1 step 1): message 1, 20-byte header, `level` asked for (the
    /// note recommends `0x12`), no body.
    NonceRequest {
        /// The maximum encryption level byte `LL` to ask for.
        level: u8,
    },
    /// The modern login (note 6.1 step 3), always XOR (or plain at level 0).
    Login {
        /// The user-name digest.
        user: LoginDigest,
        /// The password digest.
        password: LoginDigest,
    },
    /// Message 31, header-only (note 7.2).
    Subscribe,
    /// Message 37, header-only (note 7.4).
    GetPorts,
    /// Message 36 (note 7.5).
    SetPorts {
        /// The element to write.
        entry: ServiceEntry,
        /// Which form to write.
        form: SetPortsForm,
    },
    /// Message 93, header-only (note 7.6).
    KeepAlive,
    /// Message 2 in `reolink_aio`'s credential-free form (note 7.7). The form that carries the
    /// user name and password is never built.
    Logout,
}

/// Why a request could not be built.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum EncodeError {
    /// The body could not be built.
    #[error("request body refused: {0}")]
    Body(#[from] BodyError),
    /// The cipher failed or has no key.
    #[error("request cipher refused: {0}")]
    Cipher(#[from] CipherError),
    /// The frame would exceed [`MAX_OUTGOING_MESSAGE`].
    #[error("request of {len} bytes is above the {MAX_OUTGOING_MESSAGE} byte message limit")]
    TooLarge {
        /// The frame length.
        len: usize,
    },
}

fn logout_body() -> Vec<u8> {
    let mut s = String::from(DECL);
    s.push_str(
        "<body>\n<LoginUser version=\"1.1\">\n<userVer>1</userVer>\n</LoginUser>\n</body>\n",
    );
    s.into_bytes()
}

/// Builds the bytes of a request: header, then the body sealed with the cipher the session
/// picks for this message id (login always XOR, note 5.3).
///
/// `channel` and `tag` are the session layer's choices (notes 3.3, Q1 and Q3); `channel` is also
/// the XOR offset. The header's `body_len` and `payload_offset` are computed here: every request
/// has no extension, so `payload_offset` is 0 (note 3.5).
///
/// # Errors
///
/// [`EncodeError`].
pub fn encode_request(
    request: &Request,
    channel: u8,
    tag: Tag,
    session: &Session,
) -> Result<Vec<u8>, EncodeError> {
    let (msg_id, body): (u32, Zeroizing<Vec<u8>>) = match request {
        Request::NonceRequest { level } => {
            let header = Header {
                msg_id: 1,
                body_len: 0,
                channel,
                tag,
                variant: Variant::Short {
                    class: ShortClass::Legacy,
                    level: *level,
                    marker: REQUEST_MARKER,
                },
            };
            return Ok(header.to_bytes());
        }
        Request::Login { user, password } => (1, login_body(user, password)),
        Request::Subscribe => (31, Zeroizing::new(Vec::new())),
        Request::GetPorts => (37, Zeroizing::new(Vec::new())),
        Request::SetPorts { entry, form } => (36, Zeroizing::new(set_ports_body(entry, *form)?)),
        Request::KeepAlive => (93, Zeroizing::new(Vec::new())),
        Request::Logout => (2, Zeroizing::new(logout_body())),
    };
    // The sealed login body still carries the digests (XOR with a public key), so it is wiped
    // too. The returned frame is the caller's: it is wire bytes, not wiped.
    let sealed = if body.is_empty() {
        Zeroizing::new(Vec::new())
    } else {
        Zeroizing::new(session.cipher_for(msg_id, channel)?.seal(&body)?)
    };
    long_frame(msg_id, channel, tag, &sealed)
}

/// Assembles a modern-class frame (24-byte header, status 0, no extension) around a sealed
/// body and applies the outgoing size limit.
fn long_frame(msg_id: u32, channel: u8, tag: Tag, sealed: &[u8]) -> Result<Vec<u8>, EncodeError> {
    let total = LONG_HEADER_LEN.saturating_add(sealed.len());
    if total > MAX_OUTGOING_MESSAGE {
        return Err(EncodeError::TooLarge { len: total });
    }
    let header = Header {
        msg_id,
        body_len: u32::try_from(sealed.len()).map_err(|_| EncodeError::TooLarge { len: total })?,
        channel,
        tag,
        variant: Variant::Long {
            class: LongClass::Modern,
            status: 0,
            payload_offset: 0,
        },
    };
    let mut out = header.to_bytes();
    out.extend_from_slice(sealed);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outgoing_limit_is_exact_at_minus_one_exact_and_plus_one() {
        let at = |body_len: usize| {
            long_frame(93, 0, Tag::default(), &vec![0_u8; body_len]).map(|v| v.len())
        };
        let max_body = MAX_OUTGOING_MESSAGE - LONG_HEADER_LEN;
        assert_eq!(at(max_body - 1), Ok(MAX_OUTGOING_MESSAGE - 1));
        assert_eq!(at(max_body), Ok(MAX_OUTGOING_MESSAGE));
        assert_eq!(
            at(max_body + 1),
            Err(EncodeError::TooLarge {
                len: MAX_OUTGOING_MESSAGE + 1
            })
        );
    }
}
