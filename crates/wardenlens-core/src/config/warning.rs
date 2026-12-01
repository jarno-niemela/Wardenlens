//! Warnings of a config that loads: values the shell logs, because config parsing is pure.

/// Something in a valid config that probably does not say what the operator meant. It names the
/// key and the 1-based entry, never the entry text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConfigWarning {
    /// A network entry has bits set below its prefix (`192.168.1.5/16`): the network is the one
    /// with those bits cleared. An IPv4-mapped entry counts by its IPv4 part, so
    /// `::ffff:127.0.0.1/96`, which is the IPv4 network `127.0.0.1/0`, warns.
    NetworkHostBitsSet {
        /// Dotted key.
        key: &'static str,
        /// 1-based position in the list.
        entry: usize,
    },
    /// An IPv6 entry with a prefix below /96 covers the IPv4-mapped range, but the classifier maps
    /// an IPv4 peer to its IPv4 form first, so the entry never matches an IPv4 peer.
    NetworkNeverMatchesIpv4 {
        /// Dotted key.
        key: &'static str,
        /// 1-based position in the list.
        entry: usize,
    },
}

impl std::fmt::Display for ConfigWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NetworkHostBitsSet { key, entry } => write!(
                f,
                "key {key} entry {entry} has bits set below its prefix; they are ignored"
            ),
            Self::NetworkNeverMatchesIpv4 { key, entry } => write!(
                f,
                "key {key} entry {entry} covers the ipv4-mapped range but never matches an ipv4 peer; list the ipv4 network instead"
            ),
        }
    }
}
