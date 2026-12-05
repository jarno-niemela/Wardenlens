//! Standard base64 (RFC 4648, with padding), decoding only: `Page.captureScreenshot` answers a PNG in it.
//! Written here because the crate takes no new dependency (ADR 0011 section 10). Strict: a character outside
//! the alphabet, a misplaced or missing `=`, whitespace and a length that is not a multiple of four are
//! refused, so a damaged answer is an error and never a different picture.

/// Why a text is not base64.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum B64Error {
    /// The length is not a multiple of four (the offset is the length).
    Length(usize),
    /// A byte outside the alphabet, at this offset.
    Byte(usize),
    /// `=` anywhere but the last one or two places, or a padded group whose unused bits are not zero.
    Padding(usize),
}

impl std::fmt::Display for B64Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Length(n) => write!(f, "length {n} is not a multiple of 4"),
            Self::Byte(at) => write!(f, "byte at offset {at} is not in the base64 alphabet"),
            Self::Padding(at) => write!(f, "bad padding at offset {at}"),
        }
    }
}

fn value(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b.wrapping_sub(b'A')),
        b'a'..=b'z' => Some(b.wrapping_sub(b'a').wrapping_add(26)),
        b'0'..=b'9' => Some(b.wrapping_sub(b'0').wrapping_add(52)),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Decodes `text`.
///
/// # Errors
///
/// [`B64Error`] for the first fault.
pub(crate) fn decode(text: &str) -> Result<Vec<u8>, B64Error> {
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return Err(B64Error::Length(bytes.len()));
    }
    let mut out = Vec::with_capacity((bytes.len() / 4).saturating_mul(3));
    let (groups, _no_remainder) = bytes.as_chunks::<4>();
    let last = groups.len().saturating_sub(1);
    for (g, group) in groups.iter().enumerate() {
        let base = g.saturating_mul(4);
        let pad = if g == last {
            group.iter().rev().take_while(|b| **b == b'=').count()
        } else {
            0
        };
        if pad > 2 {
            return Err(B64Error::Padding(base));
        }
        let data = 4_usize.saturating_sub(pad);
        let mut acc: u32 = 0;
        for (i, b) in group.iter().enumerate() {
            let v = if i >= data {
                0
            } else {
                let at = base.saturating_add(i);
                u32::from(value(*b).ok_or(if *b == b'=' {
                    B64Error::Padding(at)
                } else {
                    B64Error::Byte(at)
                })?)
            };
            acc = acc.wrapping_shl(6) | v;
        }
        let [_, x, y, z] = acc.to_be_bytes();
        let triple = [x, y, z];
        let keep = 3_usize.saturating_sub(pad);
        // The bits the padding leaves unused must be zero, so that one input has one text.
        if triple.iter().skip(keep).any(|b| *b != 0) {
            return Err(B64Error::Padding(base));
        }
        out.extend(triple.iter().take(keep));
    }
    Ok(out)
}

#[cfg(test)]
#[path = "b64_tests.rs"]
mod tests;
