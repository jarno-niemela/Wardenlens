//! Inflate (RFC 1951): stored, fixed-Huffman and dynamic-Huffman blocks, with the output bounded by a limit the
//! caller sets before any byte is produced (a decompression bomb is refused, never allocated). Written here
//! because the crate takes no deflate dependency (ADR 0011 section 10). The decoder is the canonical
//! count-and-symbol-table method: slow bit by bit, but a screenshot is a few megabytes and the code is small
//! enough to be checked by reading.

use std::fmt;

/// Why a deflate stream is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum InflateError {
    /// The input ended inside a block.
    Truncated,
    /// A block of type 3 (reserved).
    ReservedBlockType,
    /// A stored block whose `LEN` is not the complement of its `NLEN`.
    StoredLengthMismatch {
        /// `LEN`.
        len: u16,
        /// `NLEN`.
        nlen: u16,
    },
    /// A dynamic block header with more than 286 literal/length or 30 distance codes.
    TooManyCodes {
        /// Literal/length code count.
        literals: u16,
        /// Distance code count.
        distances: u16,
    },
    /// A set of code lengths that gives more codes than the lengths allow.
    OverSubscribed,
    /// A set of code lengths that leaves codes unused (other than the single one-bit code).
    Incomplete,
    /// A bit sequence that is no code of the table.
    InvalidCode,
    /// A literal/length symbol 286 or 287, or a distance symbol 30 or 31.
    InvalidSymbol(u16),
    /// A dynamic block with no code for the end of the block.
    NoEndOfBlock,
    /// Code length symbol 16 with no length before it.
    RepeatWithoutPrevious,
    /// A repeat that runs past the declared number of code lengths.
    RepeatOverflow,
    /// A match that reaches back before the start of the output.
    DistanceTooFar {
        /// The distance.
        distance: usize,
        /// The bytes produced so far.
        produced: usize,
    },
    /// The output would exceed the limit the caller set.
    OutputTooLarge {
        /// The limit in bytes.
        limit: usize,
    },
}

impl fmt::Display for InflateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("the deflate stream ends inside a block"),
            Self::ReservedBlockType => f.write_str("reserved deflate block type 3"),
            Self::StoredLengthMismatch { len, nlen } => {
                write!(
                    f,
                    "stored block LEN {len:#06x} is not the complement of NLEN {nlen:#06x}"
                )
            }
            Self::TooManyCodes {
                literals,
                distances,
            } => {
                write!(
                    f,
                    "dynamic block declares {literals} literal/length and {distances} distance codes"
                )
            }
            Self::OverSubscribed => f.write_str("over-subscribed Huffman code lengths"),
            Self::Incomplete => f.write_str("incomplete Huffman code lengths"),
            Self::InvalidCode => f.write_str("a bit sequence that is no Huffman code"),
            Self::InvalidSymbol(s) => write!(f, "invalid symbol {s}"),
            Self::NoEndOfBlock => f.write_str("a dynamic block without an end-of-block code"),
            Self::RepeatWithoutPrevious => {
                f.write_str("code length repeat with no previous length")
            }
            Self::RepeatOverflow => f.write_str("code length repeat past the declared count"),
            Self::DistanceTooFar { distance, produced } => {
                write!(
                    f,
                    "match distance {distance} reaches before the start of the {produced} bytes produced"
                )
            }
            Self::OutputTooLarge { limit } => {
                write!(f, "inflated data exceeds the limit of {limit} bytes")
            }
        }
    }
}

impl std::error::Error for InflateError {}

/// The deflate bit reader: least significant bit first.
struct Bits<'a> {
    data: &'a [u8],
    /// Index of the byte holding the next bit.
    pos: usize,
    /// How many bits of that byte are used (0..8).
    used: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            used: 0,
        }
    }

    fn bit(&mut self) -> Result<u32, InflateError> {
        let byte = *self.data.get(self.pos).ok_or(InflateError::Truncated)?;
        let bit = u32::from(byte >> self.used) & 1;
        self.used = self.used.saturating_add(1);
        if self.used == 8 {
            self.used = 0;
            self.pos = self.pos.saturating_add(1);
        }
        Ok(bit)
    }

    /// `n` bits (at most 16), the first one read the least significant.
    fn bits(&mut self, n: u32) -> Result<u32, InflateError> {
        let mut value = 0_u32;
        for i in 0..n {
            value |= self.bit()? << i;
        }
        Ok(value)
    }

    /// Skips to the next byte boundary.
    fn align(&mut self) {
        if self.used != 0 {
            self.used = 0;
            self.pos = self.pos.saturating_add(1);
        }
    }

    /// `n` whole bytes; the reader must be aligned.
    fn take(&mut self, n: usize) -> Result<&'a [u8], InflateError> {
        let end = self.pos.checked_add(n).ok_or(InflateError::Truncated)?;
        let bytes = self
            .data
            .get(self.pos..end)
            .ok_or(InflateError::Truncated)?;
        self.pos = end;
        Ok(bytes)
    }
}

const MAX_BITS: usize = 15;

/// A canonical Huffman code: how many codes there are of each length, and the symbols in code order.
struct Huffman {
    counts: [u16; MAX_BITS + 1],
    symbols: Vec<u16>,
}

impl Huffman {
    /// Builds the code from `lengths` (one per symbol, 0 for "unused"). An over-subscribed set is refused. An
    /// incomplete set is refused, except the empty one and a single code of length 1 when `allow_sparse`
    /// (what zlib accepts for the distance code).
    fn new(lengths: &[u8], allow_sparse: bool) -> Result<Self, InflateError> {
        let mut counts = [0_u16; MAX_BITS + 1];
        for &len in lengths {
            let slot = counts
                .get_mut(usize::from(len))
                .ok_or(InflateError::InvalidCode)?;
            *slot = slot.saturating_add(1);
        }
        let used = lengths
            .len()
            .saturating_sub(usize::from(counts.first().copied().unwrap_or(0)));
        if let Some(zero) = counts.first_mut() {
            *zero = 0;
        }
        let mut left = 1_i32;
        for &count in counts.iter().skip(1) {
            left = left.saturating_mul(2).saturating_sub(i32::from(count));
            if left < 0 {
                return Err(InflateError::OverSubscribed);
            }
        }
        let single = used == 1 && counts.get(1).copied() == Some(1);
        if left > 0 && !(allow_sparse && (used == 0 || single)) {
            return Err(InflateError::Incomplete);
        }
        // Offsets of the first symbol of each length in the sorted table.
        let mut offsets = [0_usize; MAX_BITS + 2];
        for len in 1..=MAX_BITS {
            let prev = offsets.get(len).copied().unwrap_or(0);
            let count = usize::from(counts.get(len).copied().unwrap_or(0));
            if let Some(next) = offsets.get_mut(len.saturating_add(1)) {
                *next = prev.saturating_add(count);
            }
        }
        let mut symbols = vec![0_u16; used];
        for (symbol, &len) in lengths.iter().enumerate() {
            if len == 0 {
                continue;
            }
            let at = offsets
                .get_mut(usize::from(len))
                .ok_or(InflateError::InvalidCode)?;
            let slot = symbols.get_mut(*at).ok_or(InflateError::InvalidCode)?;
            *slot = u16::try_from(symbol).map_err(|_| InflateError::InvalidCode)?;
            *at = at.saturating_add(1);
        }
        Ok(Self { counts, symbols })
    }

    fn decode(&self, bits: &mut Bits<'_>) -> Result<u16, InflateError> {
        let mut code = 0_u32;
        let mut first = 0_u32;
        let mut index = 0_u32;
        for len in 1..=MAX_BITS {
            code |= bits.bit()?;
            let count = u32::from(self.counts.get(len).copied().unwrap_or(0));
            if let Some(offset) = code.checked_sub(first)
                && offset < count
            {
                let at = usize::try_from(index.saturating_add(offset))
                    .map_err(|_| InflateError::InvalidCode)?;
                return self
                    .symbols
                    .get(at)
                    .copied()
                    .ok_or(InflateError::InvalidCode);
            }
            index = index.saturating_add(count);
            first = first.saturating_add(count).saturating_mul(2);
            code = code.saturating_mul(2);
        }
        Err(InflateError::InvalidCode)
    }
}

const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
/// The order of the code length code lengths in a dynamic block header.
const CLEN_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// Inflates `data`. Returns the output and how many bytes of `data` the stream used (the last partial byte
/// included).
///
/// # Errors
///
/// [`InflateError`]; [`InflateError::OutputTooLarge`] as soon as the output would pass `max_out`.
pub(super) fn inflate(data: &[u8], max_out: usize) -> Result<(Vec<u8>, usize), InflateError> {
    let mut bits = Bits::new(data);
    let mut out = Vec::new();
    loop {
        let last = bits.bit()? == 1;
        match bits.bits(2)? {
            0 => stored(&mut bits, &mut out, max_out)?,
            1 => {
                let (lit, dist) = fixed_codes()?;
                codes(&mut bits, &mut out, max_out, &lit, &dist)?;
            }
            2 => {
                let (lit, dist) = dynamic_codes(&mut bits)?;
                codes(&mut bits, &mut out, max_out, &lit, &dist)?;
            }
            _ => return Err(InflateError::ReservedBlockType),
        }
        if last {
            break;
        }
    }
    bits.align();
    Ok((out, bits.pos))
}

fn stored(bits: &mut Bits<'_>, out: &mut Vec<u8>, max_out: usize) -> Result<(), InflateError> {
    bits.align();
    let header = bits.take(4)?;
    let (len, nlen) = match header {
        [l0, l1, n0, n1] => (
            u16::from_le_bytes([*l0, *l1]),
            u16::from_le_bytes([*n0, *n1]),
        ),
        _ => return Err(InflateError::Truncated),
    };
    if len != !nlen {
        return Err(InflateError::StoredLengthMismatch { len, nlen });
    }
    let len = usize::from(len);
    if out.len().saturating_add(len) > max_out {
        return Err(InflateError::OutputTooLarge { limit: max_out });
    }
    out.extend_from_slice(bits.take(len)?);
    Ok(())
}

fn fixed_codes() -> Result<(Huffman, Huffman), InflateError> {
    let mut lengths = [8_u8; 288];
    for (symbol, len) in lengths.iter_mut().enumerate() {
        *len = match symbol {
            144..=255 => 9,
            256..=279 => 7,
            _ => 8,
        };
    }
    Ok((
        Huffman::new(&lengths, false)?,
        Huffman::new(&[5_u8; 32], false)?,
    ))
}

fn dynamic_codes(bits: &mut Bits<'_>) -> Result<(Huffman, Huffman), InflateError> {
    let literals = u16::try_from(bits.bits(5)?.saturating_add(257)).unwrap_or(u16::MAX);
    let distances = u16::try_from(bits.bits(5)?.saturating_add(1)).unwrap_or(u16::MAX);
    let clen = usize::try_from(bits.bits(4)?.saturating_add(4)).unwrap_or(19);
    if literals > 286 || distances > 30 {
        return Err(InflateError::TooManyCodes {
            literals,
            distances,
        });
    }
    let mut clens = [0_u8; 19];
    for &slot in CLEN_ORDER.iter().take(clen) {
        let len = u8::try_from(bits.bits(3)?).unwrap_or(0);
        if let Some(target) = clens.get_mut(slot) {
            *target = len;
        }
    }
    let clen_code = Huffman::new(&clens, false)?;
    let total = usize::from(literals).saturating_add(usize::from(distances));
    let mut lengths: Vec<u8> = Vec::with_capacity(total);
    while lengths.len() < total {
        let symbol = clen_code.decode(bits)?;
        let (value, repeat) = match symbol {
            0..=15 => (u8::try_from(symbol).unwrap_or(0), 1_u32),
            16 => {
                let prev = *lengths.last().ok_or(InflateError::RepeatWithoutPrevious)?;
                (prev, bits.bits(2)?.saturating_add(3))
            }
            17 => (0, bits.bits(3)?.saturating_add(3)),
            _ => (0, bits.bits(7)?.saturating_add(11)),
        };
        let repeat = usize::try_from(repeat).unwrap_or(usize::MAX);
        if lengths.len().saturating_add(repeat) > total {
            return Err(InflateError::RepeatOverflow);
        }
        lengths.extend(std::iter::repeat_n(value, repeat));
    }
    let (lit_lengths, dist_lengths) = lengths.split_at(usize::from(literals));
    if lit_lengths.get(256).copied().unwrap_or(0) == 0 {
        return Err(InflateError::NoEndOfBlock);
    }
    Ok((
        Huffman::new(lit_lengths, true)?,
        Huffman::new(dist_lengths, true)?,
    ))
}

fn codes(
    bits: &mut Bits<'_>,
    out: &mut Vec<u8>,
    max_out: usize,
    lit: &Huffman,
    dist: &Huffman,
) -> Result<(), InflateError> {
    loop {
        let symbol = lit.decode(bits)?;
        if let Ok(byte) = u8::try_from(symbol) {
            if out.len() >= max_out {
                return Err(InflateError::OutputTooLarge { limit: max_out });
            }
            out.push(byte);
            continue;
        }
        if symbol == 256 {
            return Ok(());
        }
        let li = usize::from(symbol.saturating_sub(257));
        let base = *LENGTH_BASE
            .get(li)
            .ok_or(InflateError::InvalidSymbol(symbol))?;
        let extra = LENGTH_EXTRA.get(li).copied().unwrap_or(0);
        let length = usize::from(base)
            .saturating_add(usize::try_from(bits.bits(u32::from(extra))?).unwrap_or(0));
        let dsym = dist.decode(bits)?;
        let di = usize::from(dsym);
        let dbase = *DIST_BASE.get(di).ok_or(InflateError::InvalidSymbol(dsym))?;
        let dextra = DIST_EXTRA.get(di).copied().unwrap_or(0);
        let distance = usize::from(dbase)
            .saturating_add(usize::try_from(bits.bits(u32::from(dextra))?).unwrap_or(0));
        if distance > out.len() {
            return Err(InflateError::DistanceTooFar {
                distance,
                produced: out.len(),
            });
        }
        if out.len().saturating_add(length) > max_out {
            return Err(InflateError::OutputTooLarge { limit: max_out });
        }
        let start = out.len().saturating_sub(distance);
        for i in 0..length {
            let byte =
                out.get(start.saturating_add(i))
                    .copied()
                    .ok_or(InflateError::DistanceTooFar {
                        distance,
                        produced: out.len(),
                    })?;
            out.push(byte);
        }
    }
}

#[cfg(test)]
#[path = "inflate_tests.rs"]
mod tests;
