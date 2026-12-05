//! A PNG decoder and encoder for the screenshot harness (ADR 0011 section 6, #520). In-crate by the owner's
//! ruling: no `png`, `flate2` or `miniz` crate. Pure functions, bytes to pixels and pixels to bytes, no I/O.
//!
//! - [`decode()`] reads what Chrome's `Page.captureScreenshot` and the committed baselines are: 8-bit RGB or RGBA,
//!   not interlaced, all five filter types, zlib with stored, fixed and dynamic Huffman blocks, any number of
//!   `IDAT` chunks. Anything else is a typed [`PngError`], never a panic.
//! - The input is untrusted (a damaged or hostile file must not take the harness down): the dimensions are
//!   capped **before** anything is allocated, the inflated size is bounded by the size the header implies, a
//!   chunk is bounded, and the CRC of every chunk and the Adler-32 of the data are verified ([`Limits`]).
//! - [`encode()`] writes an RGBA PNG (fixed-Huffman deflate with runs) and [`encode_stored`] one with stored
//!   blocks; the decoder reads both back byte-exactly. They write the diff images and the blessed baselines.

mod checksum;
mod decode;
mod encode;
mod inflate;
#[cfg(test)]
mod png_vectors;

pub use decode::{Limits, decode, decode_with};
pub use encode::{encode, encode_stored};
pub use inflate::InflateError;

use std::fmt;

/// Why a PNG could not be decoded, or a picture not built.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PngError {
    /// The first eight bytes are not the PNG signature.
    BadSignature,
    /// The input ends inside a chunk (header, data or CRC), or before `IEND`.
    Truncated {
        /// The offset where more bytes were needed.
        offset: usize,
    },
    /// A chunk type that is not four ASCII letters.
    BadChunkType {
        /// The four bytes.
        chunk: [u8; 4],
    },
    /// A chunk longer than the limit (checked before its data is touched).
    ChunkTooLong {
        /// The chunk type.
        chunk: [u8; 4],
        /// The declared length.
        len: u32,
        /// The limit.
        max: u32,
    },
    /// The CRC of a chunk is not the one stored.
    BadCrc {
        /// The chunk type.
        chunk: [u8; 4],
        /// The CRC stored in the file.
        stored: u32,
        /// The CRC of the bytes.
        computed: u32,
    },
    /// The first chunk is not `IHDR`.
    FirstChunkNotIhdr {
        /// The type it has.
        chunk: [u8; 4],
    },
    /// An `IHDR` that is not 13 bytes long.
    BadIhdrLength(u32),
    /// A second `IHDR`.
    DuplicateIhdr,
    /// Width or height zero.
    ZeroDimension,
    /// A width or height over the limit.
    DimensionTooLarge {
        /// The width.
        width: u32,
        /// The height.
        height: u32,
        /// The limit for each.
        max: u32,
    },
    /// More pixels than the limit.
    TooManyPixels {
        /// The width.
        width: u32,
        /// The height.
        height: u32,
        /// The limit.
        max: u64,
    },
    /// A bit depth other than 8.
    UnsupportedBitDepth(u8),
    /// A colour type other than 2 (RGB) and 6 (RGBA).
    UnsupportedColourType(u8),
    /// A compression method other than 0.
    UnsupportedCompression(u8),
    /// A filter method other than 0.
    UnsupportedFilterMethod(u8),
    /// An interlace method other than 0 (Adam7 is not supported).
    UnsupportedInterlace(u8),
    /// A critical chunk this decoder does not know (anything but `IHDR`, `PLTE`, `IDAT`, `IEND`).
    UnknownCriticalChunk {
        /// The chunk type.
        chunk: [u8; 4],
    },
    /// `IDAT` chunks that are not consecutive.
    IdatNotContiguous,
    /// No `IDAT` chunk before `IEND`.
    NoIdat,
    /// An `IEND` with data.
    BadIendLength(u32),
    /// Bytes after `IEND`.
    TrailingData {
        /// The offset of the first extra byte.
        offset: usize,
        /// How many there are.
        len: usize,
    },
    /// A zlib header that is not deflate with a window of at most 32 KiB, or whose check bits are wrong.
    BadZlibHeader {
        /// `CMF`.
        cmf: u8,
        /// `FLG`.
        flg: u8,
    },
    /// A zlib stream that asks for a preset dictionary.
    ZlibDictionary,
    /// The deflate data is bad.
    Inflate(InflateError),
    /// The zlib stream has no room for its Adler-32.
    MissingAdler,
    /// The Adler-32 of the inflated data is not the one stored.
    AdlerMismatch {
        /// The one stored.
        stored: u32,
        /// The one computed.
        computed: u32,
    },
    /// Bytes after the zlib stream's Adler-32 inside the image data.
    ZlibTrailing {
        /// How many.
        len: usize,
    },
    /// The inflated data is not the size the header implies.
    WrongDataSize {
        /// What the header implies.
        expected: usize,
        /// What was inflated.
        actual: usize,
    },
    /// A scanline whose filter byte is not 0 to 4.
    BadFilter {
        /// The row.
        row: usize,
        /// The byte.
        byte: u8,
    },
    /// A picture whose pixel buffer is not `width * height * 4` bytes.
    BadImage {
        /// The width.
        width: u32,
        /// The height.
        height: u32,
        /// The length of the buffer.
        len: usize,
    },
}

impl fmt::Display for PngError {
    #[expect(
        clippy::too_many_lines,
        reason = "one arm per variant, each naming its cause (ERR-6)"
    )]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fn name(chunk: [u8; 4]) -> String {
            chunk.iter().map(|b| b.escape_ascii().to_string()).collect()
        }
        match self {
            Self::BadSignature => f.write_str("not a PNG: bad signature"),
            Self::Truncated { offset } => {
                write!(f, "truncated PNG: more bytes needed at offset {offset}")
            }
            Self::BadChunkType { chunk } => {
                write!(f, "chunk type {} is not four letters", name(*chunk))
            }
            Self::ChunkTooLong { chunk, len, max } => {
                write!(
                    f,
                    "{} chunk declares {len} bytes, over the limit of {max}",
                    name(*chunk)
                )
            }
            Self::BadCrc {
                chunk,
                stored,
                computed,
            } => {
                write!(
                    f,
                    "{} chunk CRC {stored:#010x} does not match the computed {computed:#010x}",
                    name(*chunk)
                )
            }
            Self::FirstChunkNotIhdr { chunk } => {
                write!(f, "first chunk is {}, not IHDR", name(*chunk))
            }
            Self::BadIhdrLength(n) => write!(f, "IHDR is {n} bytes, not 13"),
            Self::DuplicateIhdr => f.write_str("a second IHDR"),
            Self::ZeroDimension => f.write_str("width or height is zero"),
            Self::DimensionTooLarge { width, height, max } => {
                write!(
                    f,
                    "{width} x {height} is over the limit of {max} for each side"
                )
            }
            Self::TooManyPixels { width, height, max } => {
                write!(f, "{width} x {height} is over the limit of {max} pixels")
            }
            Self::UnsupportedBitDepth(d) => write!(f, "bit depth {d} is not supported (only 8)"),
            Self::UnsupportedColourType(c) => {
                write!(f, "colour type {c} is not supported (only 2 and 6)")
            }
            Self::UnsupportedCompression(c) => write!(f, "compression method {c} is not supported"),
            Self::UnsupportedFilterMethod(m) => write!(f, "filter method {m} is not supported"),
            Self::UnsupportedInterlace(m) => {
                write!(f, "interlace method {m} is not supported (only 0)")
            }
            Self::UnknownCriticalChunk { chunk } => {
                write!(f, "unknown critical chunk {}", name(*chunk))
            }
            Self::IdatNotContiguous => f.write_str("IDAT chunks are not consecutive"),
            Self::NoIdat => f.write_str("no IDAT chunk"),
            Self::BadIendLength(n) => write!(f, "IEND has {n} bytes of data"),
            Self::TrailingData { offset, len } => {
                write!(f, "{len} bytes after IEND, from offset {offset}")
            }
            Self::BadZlibHeader { cmf, flg } => write!(f, "bad zlib header {cmf:#04x} {flg:#04x}"),
            Self::ZlibDictionary => f.write_str("zlib stream wants a preset dictionary"),
            Self::Inflate(e) => write!(f, "bad deflate data: {e}"),
            Self::MissingAdler => f.write_str("zlib stream has no Adler-32"),
            Self::AdlerMismatch { stored, computed } => {
                write!(
                    f,
                    "Adler-32 {stored:#010x} does not match the computed {computed:#010x}"
                )
            }
            Self::ZlibTrailing { len } => write!(f, "{len} bytes after the zlib stream"),
            Self::WrongDataSize { expected, actual } => {
                write!(f, "inflated {actual} bytes, the header implies {expected}")
            }
            Self::BadFilter { row, byte } => write!(f, "row {row} has filter byte {byte}"),
            Self::BadImage { width, height, len } => {
                write!(f, "{len} bytes are not a {width} x {height} RGBA picture")
            }
        }
    }
}

impl std::error::Error for PngError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Inflate(e) => Some(e),
            _ => None,
        }
    }
}

/// A decoded picture: RGBA, 8 bits per channel, row by row from the top left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl Image {
    /// A picture from its pixels (four bytes each, row by row).
    ///
    /// # Errors
    ///
    /// [`PngError::ZeroDimension`], [`PngError::DimensionTooLarge`] and [`PngError::TooManyPixels`] against the
    /// default [`Limits`] (so that [`encode()`] output can always be decoded again), and [`PngError::BadImage`]
    /// when `rgba` is not `width * height * 4` bytes.
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self, PngError> {
        Limits::default().check_dimensions(width, height)?;
        let expected = u64::from(width)
            .checked_mul(u64::from(height))
            .and_then(|p| p.checked_mul(4))
            .and_then(|n| usize::try_from(n).ok());
        if expected != Some(rgba.len()) {
            return Err(PngError::BadImage {
                width,
                height,
                len: rgba.len(),
            });
        }
        Ok(Self {
            width,
            height,
            rgba,
        })
    }

    /// The width in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// The height in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// The pixels, four bytes each (R, G, B, A), row by row.
    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    /// The pixel at (`x`, `y`), `None` outside the picture.
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let index = usize::try_from(
            u64::from(y)
                .checked_mul(u64::from(self.width))?
                .checked_add(u64::from(x))?,
        )
        .ok()?
        .checked_mul(4)?;
        let px = self.rgba.get(index..index.checked_add(4)?)?;
        <[u8; 4]>::try_from(px).ok()
    }
}

#[cfg(test)]
#[path = "png_tests.rs"]
mod tests;
