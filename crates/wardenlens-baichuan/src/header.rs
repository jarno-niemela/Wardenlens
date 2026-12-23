//! The frame header (note section 3): parse and write, with every length checked from the header
//! alone, before any body byte is buffered or allocated.

use thiserror::Error;

/// The four magic bytes at offset 0 (note 3.1). The reversed magic of note 3.6 is a bad magic here.
pub const MAGIC: [u8; 4] = [0xf0, 0xde, 0xbc, 0x0a];
/// Header length of the 20-byte classes (no `payload_offset`, note 3.2).
pub const SHORT_HEADER_LEN: usize = 20;
/// Header length of the 24-byte classes (note 3.2).
pub const LONG_HEADER_LEN: usize = 24;

/// Largest body accepted before the login reply has been accepted.
///
/// The largest message of the pre-login exchange is the login reply: 1,582 bytes and 2,949 bytes
/// were seen, the nonce reply is 145 to 175 bytes (note 10.2). 16 KiB is more than five times
/// the largest. ADR 0012 5.1 said 64 KiB; it is amended to this value by #316.
pub const MAX_BODY_PRE_LOGIN: u32 = 16 * 1024;
/// Largest body accepted after login.
///
/// The largest message of the subset is a message 33 push, about 240 bytes per channel
/// (note 10.2); the 100 channels of a recorder make about 24 KB (note 3.3). 256 KiB
/// is ten times that, and unknown pushed messages (note 10.1) are skipped inside it. ADR 0012
/// 5.1 said 1 MiB; it is amended to this value by #316. A longer body ends the session.
pub const MAX_BODY_POST_LOGIN: u32 = 256 * 1024;

/// Which body cap applies. The session layer switches to [`Stage::PostLogin`] after a login reply
/// with an accepted status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Before the login reply was accepted: [`MAX_BODY_PRE_LOGIN`].
    PreLogin,
    /// After it: [`MAX_BODY_POST_LOGIN`].
    PostLogin,
}

impl Stage {
    /// The largest `body_len` accepted at this stage.
    #[must_use]
    pub fn max_body(self) -> u32 {
        match self {
            Self::PreLogin => MAX_BODY_PRE_LOGIN,
            Self::PostLogin => MAX_BODY_POST_LOGIN,
        }
    }
}

/// The two classes with a 20-byte header (note 3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortClass {
    /// Wire bytes `14 65`: the client's nonce request.
    Legacy,
    /// Wire bytes `14 66`: the camera's nonce reply.
    NonceReply,
}

/// The two classes with a 24-byte header (note 3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LongClass {
    /// Wire bytes `14 64`: the client's modern requests and some replies.
    Modern,
    /// Wire bytes `00 00`: most camera replies and pushes.
    Camera,
}

impl ShortClass {
    fn wire(self) -> [u8; 2] {
        match self {
            Self::Legacy => [0x14, 0x65],
            Self::NonceReply => [0x14, 0x66],
        }
    }
}

impl LongClass {
    fn wire(self) -> [u8; 2] {
        match self {
            Self::Modern => [0x14, 0x64],
            Self::Camera => [0x00, 0x00],
        }
    }
}

/// Bytes 13 to 15 of the header, kept raw (note 3.3, question Q1).
///
/// neolink reads byte 13 as a stream type and bytes 14 and 15 as a u16 message number;
/// `reolink_aio` reads all three as one 24-bit counter. The camera echoes the bytes, so the codec
/// never interprets them: the session layer (#317) picks one layout with [`Tag::from_parts`] or
/// [`Tag::from_u24`] and matches a reply to its request by `(msg_id, channel, tag)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Tag(pub [u8; 3]);

impl Tag {
    /// The neolink layout: `stream` in byte 13 and a little-endian `num` in bytes 14 and 15.
    #[must_use]
    pub fn from_parts(stream: u8, num: u16) -> Self {
        let n = num.to_le_bytes();
        Self([stream, n[0], n[1]])
    }

    /// The `reolink_aio` layout: a little-endian 24-bit counter. The top byte of `n` is dropped,
    /// so a caller counts modulo 2^24.
    #[must_use]
    pub fn from_u24(n: u32) -> Self {
        let b = n.to_le_bytes();
        Self([b[0], b[1], b[2]])
    }

    /// The tag read as a 24-bit little-endian counter.
    #[must_use]
    pub fn as_u24(self) -> u32 {
        u32::from_le_bytes([self.0[0], self.0[1], self.0[2], 0])
    }

    /// The tag read as `(stream, num)`.
    #[must_use]
    pub fn as_parts(self) -> (u8, u16) {
        (self.0[0], u16::from_le_bytes([self.0[1], self.0[2]]))
    }
}

/// The class-dependent fields of a header (bytes 16 to 23).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Variant {
    /// A 20-byte header: bytes 16 and 17 are `level` and `marker` (note 3.1, 5.1). The marker is
    /// `dc` in a request and `dd` in a reply; it is kept raw, not checked.
    Short {
        /// The class.
        class: ShortClass,
        /// The encryption level byte `LL`.
        level: u8,
        /// The second byte (`dc` or `dd`).
        marker: u8,
    },
    /// A 24-byte header.
    Long {
        /// The class.
        class: LongClass,
        /// The status code: 0 in requests, 200 in an accepted reply (note 3.4).
        status: u16,
        /// Length of the extension at the start of the body (note 3.5); never above `body_len`.
        payload_offset: u32,
    },
}

/// A frame header, every field raw (note 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// The message id (bytes 4 to 7).
    pub msg_id: u32,
    /// The number of bytes after the header (bytes 8 to 11).
    pub body_len: u32,
    /// Byte 12: the channel, and the XOR offset (note 3.3, 5.2). The session layer picks it
    /// (question Q3); the camera echoes it.
    pub channel: u8,
    /// Bytes 13 to 15.
    pub tag: Tag,
    /// The class and the fields it fixes.
    pub variant: Variant,
}

impl Header {
    /// The header length in bytes: 20 or 24.
    #[must_use]
    pub fn header_len(&self) -> usize {
        match self.variant {
            Variant::Short { .. } => SHORT_HEADER_LEN,
            Variant::Long { .. } => LONG_HEADER_LEN,
        }
    }

    pub(crate) fn reply_id(&self) -> ReplyId {
        (self.msg_id, self.channel, self.tag)
    }

    /// The header bytes exactly as stored, no field recomputed. [`parse_header`] of the result
    /// gives the header back when it passes the checks.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(LONG_HEADER_LEN);
        out.extend_from_slice(&MAGIC);
        out.extend_from_slice(&self.msg_id.to_le_bytes());
        out.extend_from_slice(&self.body_len.to_le_bytes());
        out.push(self.channel);
        out.extend_from_slice(&self.tag.0);
        match self.variant {
            Variant::Short {
                class,
                level,
                marker,
            } => {
                out.push(level);
                out.push(marker);
                out.extend_from_slice(&class.wire());
            }
            Variant::Long {
                class,
                status,
                payload_offset,
            } => {
                out.extend_from_slice(&status.to_le_bytes());
                out.extend_from_slice(&class.wire());
                out.extend_from_slice(&payload_offset.to_le_bytes());
            }
        }
        out
    }
}

/// Why a header was refused. None of the variants carries buffer content.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum HeaderError {
    /// The first bytes are not the magic `f0 de bc 0a` (the reversed magic included, note 3.6).
    #[error("frame magic is not the baichuan magic")]
    BadMagic,
    /// Bytes 18 and 19 are none of the four classes of note 3.2.
    #[error("frame class bytes {0:02x?} are not a known class")]
    UnknownClass([u8; 2]),
    /// `body_len` is above the cap of the current [`Stage`]; the session ends (note 10.2).
    #[error("frame body length {len} is above the cap {max}")]
    BodyTooLarge {
        /// The announced length.
        len: u32,
        /// The cap at this stage.
        max: u32,
    },
    /// `payload_offset` is above `body_len` (note 3.5).
    #[error("frame payload offset {offset} is above the body length {body_len}")]
    PayloadOffsetBeyondBody {
        /// The announced offset.
        offset: u32,
        /// The announced body length.
        body_len: u32,
    },
    /// The input ended inside a frame; only [`crate::parse_frame_final`] returns this.
    #[error("stream ended after {have} of {need} frame bytes")]
    Truncated {
        /// Bytes available.
        have: usize,
        /// Bytes the frame needs.
        need: usize,
    },
}

/// The result of reading a header from a prefix of the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderParse {
    /// The buffer holds fewer than `total` header bytes; read more.
    NeedMore {
        /// Header bytes needed in total: 20 until the class is known, then 24 for a long class.
        total: usize,
    },
    /// A valid header.
    Complete(Header),
}

enum AnyClass {
    Short(ShortClass),
    Long(LongClass),
}

impl AnyClass {
    fn from_wire(bytes: [u8; 2]) -> Option<Self> {
        match bytes {
            [0x14, 0x65] => Some(Self::Short(ShortClass::Legacy)),
            [0x14, 0x66] => Some(Self::Short(ShortClass::NonceReply)),
            [0x14, 0x64] => Some(Self::Long(LongClass::Modern)),
            [0x00, 0x00] => Some(Self::Long(LongClass::Camera)),
            _ => None,
        }
    }
}

/// What a reply echoes of its request: message id, channel byte and number (note 3.3).
pub(crate) type ReplyId = (u32, u8, Tag);

/// The first 20 bytes of a frame, read without judging the rest of it: a login refusal must be
/// seen even when its lengths are wrong or its body never comes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Front {
    pub(crate) id: ReplyId,
    /// The status when the class is one of the 24-byte ones (note 3.2).
    pub(crate) status: Option<u16>,
}

/// The [`Front`] of the frame at the start of `buf`; `None` until its 20 bytes are there, and
/// for a wrong magic.
pub(crate) fn peek_front(buf: &[u8]) -> Option<Front> {
    let class = *buf.get(18..)?.first_chunk::<2>()?;
    if !buf.starts_with(&MAGIC) {
        return None;
    }
    let tag = Tag(*buf.get(13..)?.first_chunk::<3>()?);
    Some(Front {
        id: (le32(buf, 4)?, *buf.get(12)?, tag),
        status: match AnyClass::from_wire(class) {
            Some(AnyClass::Long(_)) => le16(buf, 16),
            Some(AnyClass::Short(_)) | None => None,
        },
    })
}

fn le32(buf: &[u8], off: usize) -> Option<u32> {
    buf.get(off..)?
        .first_chunk::<4>()
        .map(|b| u32::from_le_bytes(*b))
}

fn le16(buf: &[u8], off: usize) -> Option<u16> {
    buf.get(off..)?
        .first_chunk::<2>()
        .map(|b| u16::from_le_bytes(*b))
}

/// Reads a header from the start of `buf`, checking magic, class, `body_len` against the cap of
/// `stage`, and `payload_offset` against `body_len`.
///
/// Nothing is allocated and no body byte is read. A bad magic is reported as soon as one
/// received byte disagrees with it, so a hostile peer cannot make the reader wait for 20 bytes.
///
/// # Errors
///
/// [`HeaderError::BadMagic`], [`HeaderError::UnknownClass`], [`HeaderError::BodyTooLarge`] and
/// [`HeaderError::PayloadOffsetBeyondBody`]. A short buffer is [`HeaderParse::NeedMore`], not an
/// error.
pub fn parse_header(buf: &[u8], stage: Stage) -> Result<HeaderParse, HeaderError> {
    if buf.iter().zip(MAGIC).any(|(got, want)| *got != want) {
        return Err(HeaderError::BadMagic);
    }
    let Some(class_bytes) = buf.get(18..20).and_then(|b| b.first_chunk::<2>()) else {
        return Ok(HeaderParse::NeedMore {
            total: SHORT_HEADER_LEN,
        });
    };
    let class_bytes = *class_bytes;
    let Some(class) = AnyClass::from_wire(class_bytes) else {
        return Err(HeaderError::UnknownClass(class_bytes));
    };
    let need = match class {
        AnyClass::Short(_) => SHORT_HEADER_LEN,
        AnyClass::Long(_) => LONG_HEADER_LEN,
    };
    let (Some(msg_id), Some(body_len)) = (le32(buf, 4), le32(buf, 8)) else {
        return Ok(HeaderParse::NeedMore { total: need });
    };
    let (Some(&channel), Some(tag)) = (
        buf.get(12),
        buf.get(13..16).and_then(|b| b.first_chunk::<3>()),
    ) else {
        return Ok(HeaderParse::NeedMore { total: need });
    };
    let max = stage.max_body();
    if body_len > max {
        return Err(HeaderError::BodyTooLarge { len: body_len, max });
    }
    let variant = match class {
        AnyClass::Short(class) => {
            let (Some(&level), Some(&marker)) = (buf.get(16), buf.get(17)) else {
                return Ok(HeaderParse::NeedMore { total: need });
            };
            Variant::Short {
                class,
                level,
                marker,
            }
        }
        AnyClass::Long(class) => {
            let (Some(status), Some(payload_offset)) = (le16(buf, 16), le32(buf, 20)) else {
                return Ok(HeaderParse::NeedMore { total: need });
            };
            if payload_offset > body_len {
                return Err(HeaderError::PayloadOffsetBeyondBody {
                    offset: payload_offset,
                    body_len,
                });
            }
            Variant::Long {
                class,
                status,
                payload_offset,
            }
        }
    };
    Ok(HeaderParse::Complete(Header {
        msg_id,
        body_len,
        channel,
        tag: Tag(*tag),
        variant,
    }))
}
