//! The two checksums of a PNG: CRC-32 (ISO 3309, over each chunk's type and data) and Adler-32 (RFC 1950,
//! over the inflated image data). Pure functions.

/// The CRC-32 of the concatenation of `parts` (a chunk's type and its data), bit by bit (reflected polynomial
/// `0xEDB88320`): a few megabytes at most, so no table is worth its own tests.
pub(crate) fn crc32(parts: &[&[u8]]) -> u32 {
    let mut c = 0xFFFF_FFFF_u32;
    for part in parts {
        for &byte in *part {
            c ^= u32::from(byte);
            for _ in 0..8 {
                c = if c & 1 == 1 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
        }
    }
    c ^ 0xFFFF_FFFF
}

/// The Adler-32 of `data`.
pub(crate) fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65521;
    let mut a = 1_u32;
    let mut b = 0_u32;
    for &byte in data {
        a = a.wrapping_add(u32::from(byte)) % MOD;
        b = b.wrapping_add(a) % MOD;
    }
    (b << 16) | a
}
