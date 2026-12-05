//! The PNG reader: chunks, the zlib wrapper, the five scanline filters.

use super::checksum::{adler32, crc32};
use super::inflate::inflate;
use super::{Image, PngError};

const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n'];

/// What a decode will accept before it allocates or inflates anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The most pixels across or down (16384: the largest side Chrome captures).
    pub max_dimension: u32,
    /// The most pixels in all (32 Mpx, 128 MiB of RGBA).
    pub max_pixels: u64,
    /// The longest chunk (256 MiB, more than the stored encoding of the largest picture).
    pub max_chunk: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_dimension: 16384,
            max_pixels: 32 * 1024 * 1024,
            max_chunk: 1 << 28,
        }
    }
}

impl Limits {
    /// Checks a size against the limits.
    pub(super) fn check_dimensions(&self, width: u32, height: u32) -> Result<(), PngError> {
        if width == 0 || height == 0 {
            return Err(PngError::ZeroDimension);
        }
        if width > self.max_dimension || height > self.max_dimension {
            return Err(PngError::DimensionTooLarge {
                width,
                height,
                max: self.max_dimension,
            });
        }
        let pixels = u64::from(width).saturating_mul(u64::from(height));
        if pixels > self.max_pixels {
            return Err(PngError::TooManyPixels {
                width,
                height,
                max: self.max_pixels,
            });
        }
        Ok(())
    }
}

/// The parsed `IHDR`.
struct Header {
    width: u32,
    height: u32,
    /// Bytes per pixel: 3 (RGB) or 4 (RGBA).
    bpp: usize,
}

impl Header {
    fn parse(data: &[u8], limits: &Limits) -> Result<Self, PngError> {
        let [
            w0,
            w1,
            w2,
            w3,
            h0,
            h1,
            h2,
            h3,
            depth,
            colour,
            compression,
            filter,
            interlace,
        ] = *data
        else {
            return Err(PngError::BadIhdrLength(
                u32::try_from(data.len()).unwrap_or(u32::MAX),
            ));
        };
        let width = u32::from_be_bytes([w0, w1, w2, w3]);
        let height = u32::from_be_bytes([h0, h1, h2, h3]);
        limits.check_dimensions(width, height)?;
        if depth != 8 {
            return Err(PngError::UnsupportedBitDepth(depth));
        }
        let bpp = match colour {
            2 => 3,
            6 => 4,
            other => return Err(PngError::UnsupportedColourType(other)),
        };
        if compression != 0 {
            return Err(PngError::UnsupportedCompression(compression));
        }
        if filter != 0 {
            return Err(PngError::UnsupportedFilterMethod(filter));
        }
        if interlace != 0 {
            return Err(PngError::UnsupportedInterlace(interlace));
        }
        Ok(Self { width, height, bpp })
    }

    /// The bytes of one scanline without its filter byte, and of the whole inflated data.
    fn sizes(&self) -> Option<(usize, usize)> {
        let stride = usize::try_from(self.width).ok()?.checked_mul(self.bpp)?;
        let total = stride
            .checked_add(1)?
            .checked_mul(usize::try_from(self.height).ok()?)?;
        Some((stride, total))
    }
}

/// One chunk: its type, its data, and the offset after it.
struct Chunk<'a> {
    kind: [u8; 4],
    data: &'a [u8],
    next: usize,
}

fn read_chunk<'a>(bytes: &'a [u8], pos: usize, limits: &Limits) -> Result<Chunk<'a>, PngError> {
    let truncated = |offset: usize| PngError::Truncated { offset };
    let head_end = pos.checked_add(8).ok_or_else(|| truncated(pos))?;
    let head = bytes
        .get(pos..head_end)
        .ok_or_else(|| truncated(bytes.len()))?;
    let [l0, l1, l2, l3, k0, k1, k2, k3] = *head else {
        return Err(truncated(pos));
    };
    let len = u32::from_be_bytes([l0, l1, l2, l3]);
    let kind = [k0, k1, k2, k3];
    if !kind.iter().all(u8::is_ascii_alphabetic) {
        return Err(PngError::BadChunkType { chunk: kind });
    }
    if len > limits.max_chunk {
        return Err(PngError::ChunkTooLong {
            chunk: kind,
            len,
            max: limits.max_chunk,
        });
    }
    let data_end = usize::try_from(len)
        .ok()
        .and_then(|l| head_end.checked_add(l))
        .ok_or_else(|| truncated(head_end))?;
    let data = bytes
        .get(head_end..data_end)
        .ok_or_else(|| truncated(bytes.len()))?;
    let next = data_end.checked_add(4).ok_or_else(|| truncated(data_end))?;
    let crc = bytes
        .get(data_end..next)
        .ok_or_else(|| truncated(bytes.len()))?;
    let stored = match *crc {
        [c0, c1, c2, c3] => u32::from_be_bytes([c0, c1, c2, c3]),
        _ => return Err(truncated(data_end)),
    };
    let computed = crc32(&[&kind, data]);
    if stored != computed {
        return Err(PngError::BadCrc {
            chunk: kind,
            stored,
            computed,
        });
    }
    Ok(Chunk { kind, data, next })
}

/// Decodes `bytes` with the default [`Limits`].
///
/// # Errors
///
/// [`PngError`] for the first fault.
pub fn decode(bytes: &[u8]) -> Result<Image, PngError> {
    decode_with(bytes, &Limits::default())
}

/// Decodes `bytes` with `limits`.
///
/// # Errors
///
/// [`PngError`] for the first fault.
pub fn decode_with(bytes: &[u8], limits: &Limits) -> Result<Image, PngError> {
    if !bytes.starts_with(&SIGNATURE) {
        return Err(PngError::BadSignature);
    }
    let mut pos = SIGNATURE.len();
    let mut header: Option<Header> = None;
    let mut idat: Vec<u8> = Vec::new();
    // 0: no IDAT yet, 1: inside the run of IDATs, 2: the run has ended.
    let mut idat_state = 0_u8;
    loop {
        let chunk = read_chunk(bytes, pos, limits)?;
        match (&header, &chunk.kind) {
            (None, b"IHDR") => header = Some(Header::parse(chunk.data, limits)?),
            (None, other) => return Err(PngError::FirstChunkNotIhdr { chunk: *other }),
            (Some(_), b"IHDR") => return Err(PngError::DuplicateIhdr),
            (Some(_), b"IDAT") => {
                if idat_state == 2 {
                    return Err(PngError::IdatNotContiguous);
                }
                idat_state = 1;
                idat.extend_from_slice(chunk.data);
            }
            (Some(h), b"IEND") => {
                if !chunk.data.is_empty() {
                    return Err(PngError::BadIendLength(
                        u32::try_from(chunk.data.len()).unwrap_or(u32::MAX),
                    ));
                }
                if idat_state == 0 {
                    return Err(PngError::NoIdat);
                }
                if chunk.next < bytes.len() {
                    return Err(PngError::TrailingData {
                        offset: chunk.next,
                        len: bytes.len().saturating_sub(chunk.next),
                    });
                }
                return image(h, &idat);
            }
            (Some(_), kind) => {
                if idat_state == 1 {
                    idat_state = 2;
                }
                // Bit 5 of the first letter clear: critical. Only PLTE (a hint in RGB and RGBA) is allowed.
                if kind.first().is_some_and(|b| b & 0x20 == 0) && kind != b"PLTE" {
                    return Err(PngError::UnknownCriticalChunk { chunk: *kind });
                }
            }
        }
        pos = chunk.next;
    }
}

/// Unwraps zlib: the header, deflate bounded by `max_out`, the Adler-32 and nothing after it.
fn zlib(data: &[u8], max_out: usize) -> Result<Vec<u8>, PngError> {
    let (cmf, flg, rest) = match data {
        [cmf, flg, rest @ ..] => (*cmf, *flg, rest),
        _ => return Err(PngError::Inflate(super::InflateError::Truncated)),
    };
    let check = u16::from_be_bytes([cmf, flg]);
    if cmf & 0x0F != 8 || cmf >> 4 > 7 || !check.is_multiple_of(31) {
        return Err(PngError::BadZlibHeader { cmf, flg });
    }
    if flg & 0x20 != 0 {
        return Err(PngError::ZlibDictionary);
    }
    let (out, used) = inflate(rest, max_out).map_err(PngError::Inflate)?;
    let end = used.checked_add(4).ok_or(PngError::MissingAdler)?;
    let tail = rest.get(used..end).ok_or(PngError::MissingAdler)?;
    let stored = match *tail {
        [a0, a1, a2, a3] => u32::from_be_bytes([a0, a1, a2, a3]),
        _ => return Err(PngError::MissingAdler),
    };
    let computed = adler32(&out);
    if stored != computed {
        return Err(PngError::AdlerMismatch { stored, computed });
    }
    let extra = rest.len().saturating_sub(end);
    if extra > 0 {
        return Err(PngError::ZlibTrailing { len: extra });
    }
    Ok(out)
}

fn image(header: &Header, idat: &[u8]) -> Result<Image, PngError> {
    let (stride, expected) = header.sizes().ok_or(PngError::TooManyPixels {
        width: header.width,
        height: header.height,
        max: 0,
    })?;
    let raw = zlib(idat, expected)?;
    if raw.len() != expected {
        return Err(PngError::WrongDataSize {
            expected,
            actual: raw.len(),
        });
    }
    let pixels = usize::try_from(header.width)
        .unwrap_or(usize::MAX)
        .saturating_mul(usize::try_from(header.height).unwrap_or(usize::MAX));
    let mut rgba = Vec::with_capacity(pixels.saturating_mul(4));
    let mut prev = vec![0_u8; stride];
    for (row, line) in raw.chunks_exact(stride.saturating_add(1)).enumerate() {
        let Some((&filter, filtered)) = line.split_first() else {
            return Err(PngError::WrongDataSize {
                expected,
                actual: raw.len(),
            });
        };
        let mut cur = filtered.to_vec();
        unfilter(filter, &mut cur, &prev, header.bpp)
            .ok_or(PngError::BadFilter { row, byte: filter })?;
        if header.bpp == 4 {
            rgba.extend_from_slice(&cur);
        } else {
            for px in cur.as_chunks::<3>().0 {
                rgba.extend_from_slice(px);
                rgba.push(0xFF);
            }
        }
        prev = cur;
    }
    Ok(Image {
        width: header.width,
        height: header.height,
        rgba,
    })
}

/// Reverses filter type `filter` on `cur` in place; `None` for a type that is not 0 to 4.
fn unfilter(filter: u8, cur: &mut [u8], prev: &[u8], bpp: usize) -> Option<()> {
    if filter > 4 {
        return None;
    }
    for i in 0..cur.len() {
        let left = i
            .checked_sub(bpp)
            .and_then(|j| cur.get(j))
            .copied()
            .unwrap_or(0);
        let up = prev.get(i).copied().unwrap_or(0);
        let up_left = i
            .checked_sub(bpp)
            .and_then(|j| prev.get(j))
            .copied()
            .unwrap_or(0);
        let predictor = match filter {
            0 => 0,
            1 => left,
            2 => up,
            3 => u8::try_from((u16::from(left).saturating_add(u16::from(up))) / 2).unwrap_or(0),
            _ => paeth(left, up, up_left),
        };
        let slot = cur.get_mut(i)?;
        *slot = slot.wrapping_add(predictor);
    }
    Some(())
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let (ia, ib, ic) = (i32::from(a), i32::from(b), i32::from(c));
    let p = ia.saturating_add(ib).saturating_sub(ic);
    let pa = p.saturating_sub(ia).abs();
    let pb = p.saturating_sub(ib).abs();
    let pc = p.saturating_sub(ic).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// Test access to the private pieces.
#[cfg(test)]
pub(super) fn read_chunk_for_test(bytes: &[u8], pos: usize) -> Vec<u8> {
    read_chunk(bytes, pos, &Limits::default()).map_or_else(|_| Vec::new(), |c| c.data.to_vec())
}

#[cfg(test)]
pub(super) fn unfilter_for_test(filter: u8, cur: &mut [u8], prev: &[u8], bpp: usize) {
    let _ = unfilter(filter, cur, prev, bpp);
}

#[cfg(test)]
pub(super) fn paeth_for_test(a: u8, b: u8, c: u8) -> u8 {
    paeth(a, b, c)
}
