//! Whole frames: the split into extension and payload (note 3.5), the message ids (note 10.1)
//! and opening a body with the session cipher.

use std::fmt;

use crate::cipher::{CipherError, Session};
use crate::header::{Header, HeaderError, HeaderParse, Stage, Variant, parse_header};

/// A message id. Ids outside the subset are [`MsgId::Unknown`]: their frames are still framed,
/// but the body is skipped without decrypting or parsing it (note 10.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MsgId {
    /// 1: login, in three forms (note 6).
    Login,
    /// 2: logout (note 7.7).
    Logout,
    /// 31: subscribe to alarm events (note 7.2).
    Subscribe,
    /// 33: alarm event push (note 7.3).
    Push,
    /// 36: set service ports (note 7.5).
    SetPorts,
    /// 37: get service ports (note 7.4).
    GetPorts,
    /// 93: keep-alive (note 7.6).
    KeepAlive,
    /// Any other id.
    Unknown(u32),
}

impl MsgId {
    /// Maps the wire id.
    #[must_use]
    pub fn from_u32(id: u32) -> Self {
        match id {
            1 => Self::Login,
            2 => Self::Logout,
            31 => Self::Subscribe,
            33 => Self::Push,
            36 => Self::SetPorts,
            37 => Self::GetPorts,
            93 => Self::KeepAlive,
            other => Self::Unknown(other),
        }
    }

    /// The wire id.
    #[must_use]
    pub fn as_u32(self) -> u32 {
        match self {
            Self::Login => 1,
            Self::Logout => 2,
            Self::Subscribe => 31,
            Self::Push => 33,
            Self::SetPorts => 36,
            Self::GetPorts => 37,
            Self::KeepAlive => 93,
            Self::Unknown(other) => other,
        }
    }
}

/// A complete frame borrowed from the input: the header and the two body segments, still
/// encrypted.
#[derive(Clone, Copy)]
pub struct Frame<'a> {
    /// The validated header.
    pub header: Header,
    /// Body bytes `[0, payload_offset)`; empty for a 20-byte header (note 3.5).
    pub extension: &'a [u8],
    /// Body bytes `[payload_offset, body_len)`; the whole body for a 20-byte header.
    pub payload: &'a [u8],
}

/// `Debug` shows the header and the segment lengths, never a byte of the body: under XOR or no
/// cipher a login body holds the digests and a nonce reply holds the nonce (SEC-6).
impl fmt::Debug for Frame<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Frame")
            .field("header", &self.header)
            .field("extension_len", &self.extension.len())
            .field("payload_len", &self.payload.len())
            .finish()
    }
}

/// The result of reading a frame from a prefix of the stream.
#[derive(Debug, Clone, Copy)]
pub enum FrameParse<'a> {
    /// The buffer holds fewer than `total` bytes of the frame; read more. `total` never exceeds
    /// the header length plus the cap of the stage, so a caller never buffers beyond the cap.
    NeedMore {
        /// Bytes needed in total, counted from the start of the buffer.
        total: usize,
    },
    /// A whole frame.
    Frame {
        /// The frame.
        frame: Frame<'a>,
        /// Bytes it occupies at the start of the buffer.
        consumed: usize,
    },
}

/// Reads one frame from the start of `buf`.
///
/// The header is validated first ([`parse_header`]); a frame whose `body_len` is over the cap,
/// whose magic or class is wrong or whose `payload_offset` is beyond the body is refused after
/// the header only, before any body byte is awaited. Nothing is copied.
///
/// # Errors
///
/// The [`HeaderError`]s of [`parse_header`].
pub fn parse_frame(buf: &[u8], stage: Stage) -> Result<FrameParse<'_>, HeaderError> {
    let header = match parse_header(buf, stage)? {
        HeaderParse::NeedMore { total } => return Ok(FrameParse::NeedMore { total }),
        HeaderParse::Complete(h) => h,
    };
    let body_len = usize::try_from(header.body_len).unwrap_or(usize::MAX);
    let Some(total) = header.header_len().checked_add(body_len) else {
        return Ok(FrameParse::NeedMore { total: usize::MAX });
    };
    let Some(body) = buf.get(header.header_len()..total) else {
        return Ok(FrameParse::NeedMore { total });
    };
    let split = match header.variant {
        Variant::Short { .. } => 0,
        Variant::Long { payload_offset, .. } => {
            usize::try_from(payload_offset).unwrap_or(usize::MAX)
        }
    };
    // `payload_offset <= body_len` was checked in the header, so the split exists.
    let (extension, payload) = body.split_at_checked(split).unwrap_or((&[], body));
    Ok(FrameParse::Frame {
        frame: Frame {
            header,
            extension,
            payload,
        },
        consumed: total,
    })
}

/// As [`parse_frame`], for the end of the stream: a prefix that is still incomplete is
/// [`HeaderError::Truncated`] instead of a request for more input.
///
/// # Errors
///
/// The [`HeaderError`]s of [`parse_header`], and [`HeaderError::Truncated`]. An **empty** `buf`
/// is also `Truncated { have: 0, .. }`: it is the clean end of a stream with no frame in
/// progress only if the caller has buffered nothing, so the caller checks `buf.is_empty()`
/// first and treats that as a normal close, not a truncation.
pub fn parse_frame_final(buf: &[u8], stage: Stage) -> Result<(Frame<'_>, usize), HeaderError> {
    match parse_frame(buf, stage)? {
        FrameParse::Frame { frame, consumed } => Ok((frame, consumed)),
        FrameParse::NeedMore { total } => Err(HeaderError::Truncated {
            have: buf.len(),
            need: total,
        }),
    }
}

/// An opened body: both segments decrypted.
#[derive(Clone, PartialEq, Eq)]
pub struct OpenBody {
    /// The decrypted extension; empty when there is none.
    pub extension: Vec<u8>,
    /// The decrypted payload; empty for a header-only message.
    pub payload: Vec<u8>,
}

/// `Debug` shows the segment lengths only: a decrypted nonce reply holds the nonce and a login
/// body the digests (SEC-6).
impl fmt::Debug for OpenBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenBody")
            .field("extension_len", &self.extension.len())
            .field("payload_len", &self.payload.len())
            .finish()
    }
}

/// What [`Frame::open`] returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opened {
    /// The id is outside the subset: the body was not decrypted. The session counts the drop.
    Skipped(u32),
    /// The decrypted body of a message in the subset.
    Body(OpenBody),
}

impl Frame<'_> {
    /// The message id of the header.
    #[must_use]
    pub fn msg_id(&self) -> MsgId {
        MsgId::from_u32(self.header.msg_id)
    }

    /// Decrypts the two segments, each from a fresh cipher state (note 5.2, 5.3), with the cipher
    /// that [`Session::cipher_for`] picks for this id and channel. A message id outside the
    /// subset is [`Opened::Skipped`] and its body is never touched (note 10.1).
    ///
    /// The result is not parsed: pass `payload` to one of the typed parsers, which refuse bytes
    /// that are not a well-formed bounded document.
    ///
    /// # Errors
    ///
    /// [`CipherError::AesKeyMissing`] and [`CipherError::Aes`].
    pub fn open(&self, session: &Session) -> Result<Opened, CipherError> {
        if let MsgId::Unknown(id) = self.msg_id() {
            return Ok(Opened::Skipped(id));
        }
        if self.extension.is_empty() && self.payload.is_empty() {
            return Ok(Opened::Body(OpenBody {
                extension: Vec::new(),
                payload: Vec::new(),
            }));
        }
        let cipher = session.cipher_for(self.header.msg_id, self.header.channel)?;
        Ok(Opened::Body(OpenBody {
            extension: cipher.unseal(self.extension)?,
            payload: cipher.unseal(self.payload)?,
        }))
    }
}
