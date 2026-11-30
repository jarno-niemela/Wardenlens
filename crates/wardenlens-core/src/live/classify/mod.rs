//! The client classifier of ADR 0008 section 8: is a live client [`ClientClass::Local`] or
//! [`ClientClass::Remote`]?
//!
//! Pure: it takes the TCP peer address and the *presence* of the forwarding headers (and the
//! `X-Forwarded-For` text) and returns a class. It does no I/O and reads no configuration source;
//! the lists are data supplied by the caller (ARCH-1, ARCH-7).
//!
//! # Rules, in order
//! 1. **Forwarding.** A peer that is not in `trusted_proxies` and sends any of `Forwarded`,
//!    `X-Forwarded-For`, `X-Real-IP` is `Remote`. A trusted peer's address comes only from
//!    `X-Forwarded-For`; `Forwarded` (alone or next to `X-Forwarded-For`) and `X-Real-IP` without
//!    `X-Forwarded-For` make it `Remote`; `X-Real-IP` next to `X-Forwarded-For` is ignored. A trusted
//!    peer with no forwarding header at all is classed by its own address.
//! 2. **`X-Forwarded-For`.** Lines are joined in order and split on commas; every entry must parse
//!    as a bare IP address (no port, no brackets, no empty entry) and there are at most
//!    [`MAX_FORWARDED_ENTRIES`] of them, else `Remote`. Scanning from the right, trusted proxies
//!    are skipped and the first other entry is the client; an all-trusted chain uses the leftmost.
//! 3. **Address.** An IPv4-mapped IPv6 address is classed by its IPv4 form. The **tailnet list is
//!    checked first** (the Tailscale IPv6 prefix lies inside `fc00::/7`, which the local list
//!    contains), then the local list; anything else is `Remote`.
//!
//! # The lists
//! `local_networks` defaults to loopback, RFC 1918, `fc00::/7` and link-local; `100.64.0.0/10` is
//! deliberately absent (CGNAT is `Remote`), and so is every global IPv6 prefix unless the operator
//! adds it. `tailnet_networks` defaults to the two Tailscale prefixes (the IPv4 CGNAT range and the
//! documented IPv6 /48), so a tailnet peer is `Remote` by default as ADR 0008 section 8 says; ADR
//! 0015 (#371) decides the final list and the config can override it. Replacing the list with an
//! empty one makes a tailnet IPv6 peer `Local` through the `fc00::/7` entry.
//!
//! A trusted peer that sends no forwarding header is classed by its own address: it is not
//! forwarding anything, and a mistake here can only make a client `Local`, which still
//! authenticates (section 8, "why fail-safe").
//!
//! A list entry written as an IPv4-mapped network is stored in its IPv4 form (see [`IpNet`]).

#[cfg(test)]
mod tests;

mod net;

use std::net::IpAddr;

pub use net::{IpNet, NetNotes, NetParseError};

/// How many `X-Forwarded-For` entries are examined before the request is classed `Remote`
/// (SEC-2: no work proportional to an untrusted header).
pub const MAX_FORWARDED_ENTRIES: usize = 32;

/// Who may use which live transport (ADR 0008 section 8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ClientClass {
    /// May use HTTP and WebSocket live.
    Local,
    /// May use the WebSocket only; also the fail-safe class for anything unknown.
    Remote,
}

impl ClientClass {
    /// The `client_class` value of `GET /api/v1/live/capabilities`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Remote => "remote",
        }
    }
}

/// The lists a [`ClientClassifier`] is built from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassifierConfig {
    /// `live.local_networks`.
    pub local_networks: Vec<IpNet>,
    /// The tailnet prefixes of ADR 0015, always `Remote` and checked before `local_networks`.
    pub tailnet_networks: Vec<IpNet>,
    /// `api.trusted_proxies`.
    pub trusted_proxies: Vec<IpNet>,
}

/// The default tailnet prefixes: the Tailscale IPv4 CGNAT range and Tailscale's documented IPv6
/// unique-local /48. They are vendor network constants, not site data (ARCH-7). ADR 0015 (#371) may
/// change the list; the config can override it.
const TAILNET_DEFAULT: [&str; 2] = ["100.64.0.0/10", TAILNET_V6_TEXT];

/// The Tailscale IPv6 prefix: the one definition, shared by the classifier's default list and the
/// login throttle (ADR 0009 section 5.3, SEC-10).
pub(crate) const TAILNET_V6_TEXT: &str = "fd7a:115c:a1e0::/48";

/// [`TAILNET_V6_TEXT`] parsed once.
pub(crate) fn tailnet_v6() -> Option<IpNet> {
    static NET: std::sync::OnceLock<Option<IpNet>> = std::sync::OnceLock::new();
    *NET.get_or_init(|| TAILNET_V6_TEXT.parse().ok())
}

impl Default for ClassifierConfig {
    fn default() -> Self {
        let local = [
            "127.0.0.0/8",
            "::1/128",
            "10.0.0.0/8",
            "172.16.0.0/12",
            "192.168.0.0/16",
            "fc00::/7",
            "169.254.0.0/16",
            "fe80::/10",
        ];
        Self {
            // The literals above are fixed and valid; `filter_map` keeps the code panic-free.
            local_networks: local.iter().filter_map(|s| s.parse().ok()).collect(),
            tailnet_networks: TAILNET_DEFAULT
                .iter()
                .filter_map(|s| s.parse().ok())
                .collect(),
            trusted_proxies: Vec::new(),
        }
    }
}

/// The forwarding headers of one request, as seen by the classifier.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ForwardHeaders<'a> {
    /// A `Forwarded` header is present.
    pub forwarded: bool,
    /// An `X-Real-IP` header is present.
    pub x_real_ip: bool,
    /// The lines of `X-Forwarded-For`, in order; `None` when the header is absent (a present but
    /// empty line is `Some(&[""])`, which is malformed). A line that is not valid UTF-8 must be
    /// passed as `""`, so that it counts as a malformed entry and the request is `Remote`.
    pub x_forwarded_for: Option<&'a [&'a str]>,
}

/// The pure classifier of section 8.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientClassifier {
    config: ClassifierConfig,
}

impl ClientClassifier {
    /// A classifier over `config`.
    #[must_use]
    pub const fn new(config: ClassifierConfig) -> Self {
        Self { config }
    }

    /// Classes a request from `peer` (the TCP peer address) with `headers`.
    #[must_use]
    pub fn classify(&self, peer: IpAddr, headers: &ForwardHeaders<'_>) -> ClientClass {
        let any_header =
            headers.forwarded || headers.x_real_ip || headers.x_forwarded_for.is_some();
        if !self.is_trusted(peer) {
            return if any_header {
                ClientClass::Remote
            } else {
                self.class_of(peer)
            };
        }
        if headers.forwarded {
            return ClientClass::Remote;
        }
        match headers.x_forwarded_for {
            None if headers.x_real_ip => ClientClass::Remote,
            None => self.class_of(peer),
            Some(lines) => self
                .forwarded_client(lines)
                .map_or(ClientClass::Remote, |client| self.class_of(client)),
        }
    }

    fn is_trusted(&self, addr: IpAddr) -> bool {
        contains_any(&self.config.trusted_proxies, unmap(addr))
    }

    fn class_of(&self, addr: IpAddr) -> ClientClass {
        let addr = unmap(addr);
        if contains_any(&self.config.tailnet_networks, addr) {
            ClientClass::Remote
        } else if contains_any(&self.config.local_networks, addr) {
            ClientClass::Local
        } else {
            ClientClass::Remote
        }
    }

    /// The client address named by `X-Forwarded-For`, or `None` when the header is malformed or
    /// over the bound.
    fn forwarded_client(&self, lines: &[&str]) -> Option<IpAddr> {
        let mut entries: Vec<IpAddr> = Vec::new();
        for entry in lines.iter().flat_map(|line| line.split(',')) {
            if entries.len() >= MAX_FORWARDED_ENTRIES {
                return None;
            }
            entries.push(entry.trim_matches(is_ows).parse().ok()?);
        }
        entries
            .iter()
            .rev()
            .find(|a| !self.is_trusted(**a))
            .or_else(|| entries.first())
            .copied()
    }
}

/// HTTP optional whitespace (RFC 9110): space and tab only. Anything else around an entry,
/// Unicode spaces and line breaks included, makes the entry malformed.
const fn is_ows(c: char) -> bool {
    c == ' ' || c == '\t'
}

fn unmap(addr: IpAddr) -> IpAddr {
    match addr {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(addr, IpAddr::V4),
        IpAddr::V4(_) => addr,
    }
}

fn contains_any(nets: &[IpNet], addr: IpAddr) -> bool {
    nets.iter().any(|n| n.contains(addr))
}
