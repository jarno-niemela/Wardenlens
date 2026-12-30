//! The check sum of the stored forms (ADR 0017 section 4, "Storage").

/// FNV-1a over both parts, one after the other. Damage is found with this; it is no
/// protection against forged bytes, whose values are therefore checked too.
pub(super) fn check_sum(before: &[u8], after: &[u8]) -> u32 {
    before.iter().chain(after).fold(0x811c_9dc5, |sum, &byte| {
        (sum ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    })
}
