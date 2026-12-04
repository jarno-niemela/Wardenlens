//! The key-exchange group names this crate reports, as an own enum (no rustls type in the public API).

use rustls::NamedGroup;

/// A TLS key-exchange group, as negotiated on a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum KxGroup {
    /// The post-quantum hybrid X25519 + ML-KEM-768 (wire name 0x11EC).
    X25519Mlkem768,
    /// Classical X25519.
    X25519,
    /// Classical NIST P-256.
    Secp256r1,
    /// Classical NIST P-384.
    Secp384r1,
    /// A group outside the policy list, by its IANA code point. The policy never negotiates one, so seeing it means the
    /// provider's list and [`KxGroup::POLICY`] have drifted apart.
    Other(u16),
}

impl KxGroup {
    /// The policy list of ADR 0016 section 2, in its order: the hybrid first, then the classical fallbacks.
    pub const POLICY: [KxGroup; 4] = [
        Self::X25519Mlkem768,
        Self::X25519,
        Self::Secp256r1,
        Self::Secp384r1,
    ];

    /// Whether the group is post-quantum (the hybrid).
    #[must_use]
    pub fn is_post_quantum(self) -> bool {
        matches!(self, Self::X25519Mlkem768)
    }

    pub(crate) fn from_named(group: NamedGroup) -> Self {
        match group {
            NamedGroup::X25519MLKEM768 => Self::X25519Mlkem768,
            NamedGroup::X25519 => Self::X25519,
            NamedGroup::secp256r1 => Self::Secp256r1,
            NamedGroup::secp384r1 => Self::Secp384r1,
            other => Self::Other(u16::from(other)),
        }
    }
}
