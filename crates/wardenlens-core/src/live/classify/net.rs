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
    /// The prefix length is not a plain decimal number of at most three digits.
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

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (addr, prefix) = text.split_once('/').ok_or(NetParseError::NoPrefix)?;
        let addr: IpAddr = addr.parse().map_err(|_| NetParseError::BadAddress)?;
        if prefix.is_empty() || prefix.len() > 3 || !prefix.bytes().all(|b| b.is_ascii_digit()) {
            return Err(NetParseError::BadPrefix);
        }
        let prefix: u8 = prefix.parse().map_err(|_| NetParseError::BadPrefix)?;
        let (addr, width) = match addr {
            IpAddr::V4(a) => (IpAddr::V4(Ipv4Addr::from(mask32(u32::from(a), prefix))), 32),
            IpAddr::V6(a) => (
                IpAddr::V6(Ipv6Addr::from(mask128(u128::from(a), prefix))),
                128,
            ),
        };
        if prefix > width {
            return Err(NetParseError::PrefixTooLong);
        }
        Ok(Self { addr, prefix })
    }
}

impl fmt::Display for IpNet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix)
    }
}
