//! A small, validated CIDR type for the classifier lists.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

/// Why a CIDR text was refused. One variant per cause (ERR-6); none echoes the input (ERR-5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum NetParseError {
    /// There is no `/prefix` part.
    #[error("network has no /prefix length")]
    NoPrefix,
    /// The part before `/` is not an IP address.
    #[error("network address is not an ip address")]
    BadAddress,
    /// The prefix length is not a plain decimal number of one to three digits.
    #[error("network prefix length is not a number")]
    BadPrefix,
    /// The prefix length exceeds the address width (32 or 128).
    #[error("network prefix length is longer than the address")]
    PrefixTooLong,
}

/// An IP network: an address masked to `prefix` bits. Host bits in the text are cleared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IpNet {
    addr: IpAddr,
    prefix: u8,
}

impl IpNet {
    /// The prefix length in bits.
    #[must_use]
    pub const fn prefix(&self) -> u8 {
        self.prefix
    }

    /// Whether `addr` is in this network. An IPv4 network never contains an IPv6 address and the
    /// reverse; map a v4-mapped address to its IPv4 form first.
    #[must_use]
    pub fn contains(&self, addr: IpAddr) -> bool {
        match (self.addr, addr) {
            (IpAddr::V4(net), IpAddr::V4(a)) => mask32(u32::from(a), self.prefix) == u32::from(net),
            (IpAddr::V6(net), IpAddr::V6(a)) => {
                mask128(u128::from(a), self.prefix) == u128::from(net)
            }
            _ => false,
        }
    }
}

/// Keeps the top `prefix` bits of `v` (`prefix` is at most 32).
fn mask32(v: u32, prefix: u8) -> u32 {
    u32::MAX
        .checked_shl(32_u32.saturating_sub(u32::from(prefix)))
        .map_or(0, |m| v & m)
}

/// Keeps the top `prefix` bits of `v` (`prefix` is at most 128).
fn mask128(v: u128, prefix: u8) -> u128 {
    u128::MAX
        .checked_shl(128_u32.saturating_sub(u32::from(prefix)))
        .map_or(0, |m| v & m)
}

impl FromStr for IpNet {
    type Err = NetParseError;

    /// Parses `addr/prefix`. A prefix is one to three decimal digits. An IPv4-mapped network
    /// (`::ffff:a.b.c.d/n` with `n` of at least 96) is stored as the IPv4 network `a.b.c.d/(n - 96)`,
    /// because the classifier looks every address up by its IPv4 form; a mapped entry with a
    /// shorter prefix covers more than the mapped range and stays an IPv6 network.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse_noting(text).map(|(net, _)| net)
    }
}

/// What parsing an entry hid in the stored form (see [`IpNet::parse_noting`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct NetNotes {
    /// The address as written has bits set below the prefix, which the stored network cleared.
    /// For an IPv4-mapped entry stored in its IPv4 form the bits are those of the IPv4 part.
    pub host_bits_set: bool,
    /// The stored IPv6 network contains `::ffff:0:0`, the IPv4-mapped range. The classifier maps
    /// a mapped peer to its IPv4 form before the lookup, so such an entry never matches an IPv4
    /// peer.
    pub covers_mapped_range: bool,
}

impl IpNet {
    /// Parses like [`FromStr`] and also reports what the stored form hides, so a caller can warn
    /// about an entry that does not say what the operator probably meant.
    ///
    /// # Errors
    /// [`NetParseError`], one variant per cause.
    pub fn parse_noting(text: &str) -> Result<(Self, NetNotes), NetParseError> {
        let (addr, prefix) = text.split_once('/').ok_or(NetParseError::NoPrefix)?;
        let addr: IpAddr = addr.parse().map_err(|_| NetParseError::BadAddress)?;
        if prefix.len() > 3 || !prefix.bytes().all(|b| b.is_ascii_digit()) {
            return Err(NetParseError::BadPrefix);
        }
        // At most three digits: always fits a u16.
        let prefix: u16 = prefix.parse().map_err(|_| NetParseError::BadPrefix)?;
        let width: u16 = if addr.is_ipv4() { 32 } else { 128 };
        if prefix > width {
            return Err(NetParseError::PrefixTooLong);
        }
        // `prefix <= 128` here, so the conversion cannot fail.
        let prefix = u8::try_from(prefix).map_err(|_| NetParseError::PrefixTooLong)?;
        let (net, host_bits_set) = match addr {
            IpAddr::V4(a) => (Self::v4(a, prefix), has_host_bits_v4(a, prefix)),
            IpAddr::V6(a) => match a.to_ipv4_mapped() {
                Some(v4) if prefix >= 96 => {
                    let p = prefix.saturating_sub(96);
                    (Self::v4(v4, p), has_host_bits_v4(v4, p))
                }
                _ => (
                    Self {
                        addr: IpAddr::V6(Ipv6Addr::from(mask128(u128::from(a), prefix))),
                        prefix,
                    },
                    mask128(u128::from(a), prefix) != u128::from(a),
                ),
            },
        };
        let covers_mapped_range = net.contains(IpAddr::V6(Ipv4Addr::UNSPECIFIED.to_ipv6_mapped()));
        Ok((
            net,
            NetNotes {
                host_bits_set,
                covers_mapped_range,
            },
        ))
    }
}

fn has_host_bits_v4(a: Ipv4Addr, prefix: u8) -> bool {
    mask32(u32::from(a), prefix) != u32::from(a)
}

impl IpNet {
    fn v4(a: Ipv4Addr, prefix: u8) -> Self {
        Self {
            addr: IpAddr::V4(Ipv4Addr::from(mask32(u32::from(a), prefix))),
            prefix,
        }
    }
}

impl fmt::Display for IpNet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix)
    }
}
