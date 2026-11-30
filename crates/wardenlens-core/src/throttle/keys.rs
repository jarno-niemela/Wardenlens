//! The keys of the login throttle (ADR 0009 section 5.3).

use std::fmt;
use std::net::{IpAddr, Ipv6Addr};

/// The most bytes of a submitted name that make up its key.
pub const MAX_NAME_KEY_BYTES: usize = 64;

/// The key of a submitted name: ASCII-lowercased and cut to [`MAX_NAME_KEY_BYTES`] bytes (at a
/// character boundary), whether or not the name parses and whether or not the user exists, so a
/// refusal is not an existence oracle. `Debug` shows only its length: a password typed into the
/// name field must not reach a log.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NameKey(String);

impl NameKey {
    /// The key of `raw` as the login route received it.
    #[must_use]
    pub fn from_submitted(raw: &str) -> Self {
        let mut end = 0usize;
        for (i, c) in raw.char_indices() {
            let next = i.saturating_add(c.len_utf8());
            if next > MAX_NAME_KEY_BYTES {
                break;
            }
            end = next;
        }
        Self(raw.get(..end).unwrap_or_default().to_ascii_lowercase())
    }

    /// The key text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for NameKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NameKey({} bytes)", self.0.len())
    }
}

/// The key of the peer scope: the unit a hard 20-failure bucket is kept for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PeerKey {
    /// Every loopback address: one key, and a soft one.
    Loopback,
    /// An IPv4 address (the full address).
    V4([u8; 4]),
    /// An IPv6 `/64`: the first 8 bytes.
    V6Net([u8; 8]),
    /// One IPv6 address inside the Tailscale prefix, keyed on its own.
    V6Full([u8; 16]),
}

/// The first 48 bits of Tailscale's IPv6 range, `fd7a:115c:a1e0::/48`. ADR 0015 owns and must
/// verify that the coordination server assigns tailnet addresses and a node cannot rotate
/// through them; until it does, the exception only ever makes the key finer for those peers.
const TAILNET_V6_PREFIX: [u8; 6] = [0xfd, 0x7a, 0x11, 0x5c, 0xa1, 0xe0];

/// A peer address as the throttle sees it: canonical (an IPv4-mapped IPv6 address is its IPv4
/// form, the scope id is ignored) with the key derived from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Peer {
    addr: IpAddr,
    key: PeerKey,
}

impl Peer {
    /// The peer at `addr`.
    #[must_use]
    pub fn new(addr: IpAddr) -> Self {
        let addr = addr.to_canonical();
        let key = if addr.is_loopback() {
            PeerKey::Loopback
        } else {
            match addr {
                IpAddr::V4(v4) => PeerKey::V4(v4.octets()),
                IpAddr::V6(v6) => v6_key(v6),
            }
        };
        Self { addr, key }
    }

    /// The canonical address: the pair scope is keyed on all of it.
    #[must_use]
    pub fn addr(&self) -> IpAddr {
        self.addr
    }

    /// The peer-scope key.
    #[must_use]
    pub fn key(&self) -> PeerKey {
        self.key
    }
}

fn v6_key(v6: Ipv6Addr) -> PeerKey {
    let o = v6.octets();
    let [b0, b1, b2, b3, b4, b5, b6, b7, ..] = o;
    if [b0, b1, b2, b3, b4, b5] == TAILNET_V6_PREFIX {
        PeerKey::V6Full(o)
    } else {
        PeerKey::V6Net([b0, b1, b2, b3, b4, b5, b6, b7])
    }
}
