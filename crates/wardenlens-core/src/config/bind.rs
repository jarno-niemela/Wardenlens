//! LAN-only bind classification (ADR 0004 section 9, SEC-10).
//!
//! One classifier maps an address to a [`BindClass`]. Only classes on the pass-list are ever
//! accepted; everything else, including every special range not named below, is
//! [`BindClass::Refused`]. A new range therefore fails closed.
//!
//! Embedded-IPv4 forms other than IPv4-mapped (`::ffff:a.b.c.d`) are refused and never
//! classified by their embedded address: IPv4-compatible (`::a.b.c.d`, deprecated), the NAT64
//! prefixes `64:ff9b::/96` (RFC 6052) and `64:ff9b:1::/48` (RFC 8215), 6to4 `2002::/16`
//! (RFC 3056) and IPv4-translated `::ffff:0:0:0/96` (RFC 2765). A translator would forward the
//! traffic to an address the operator did not name.
//!
//! Two classes come from ADR 0015 section 3. [`BindClass::TailnetV6`] (`fd7a:115c:a1e0::/48`) is
//! carved out of [`BindClass::UniqueLocal`], tested first. [`BindClass::Public`] is a global unicast
//! address carved out of [`BindClass::Refused`], built the same way for both families: inside the
//! global unicast space and outside every entry of the IANA special-purpose registry, whether or not
//! that entry is reachable from the internet. It is a pass-list: anything not provably global stays
//! `Refused`. `check_bind` still refuses `Public` (the bind rule is the job of ADR 0015's bind-table
//! task) and still lets `TailnetV6` pass wherever `UniqueLocal` passed.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// The class of a listen address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum BindClass {
    /// `127.0.0.0/8` or `::1`.
    Loopback,
    /// RFC 1918: `10/8`, `172.16/12`, `192.168/16`.
    Private,
    /// IPv6 unique local `fc00::/7`, except [`BindClass::TailnetV6`].
    UniqueLocal,
    /// Tailscale's IPv6 range `fd7a:115c:a1e0::/48`, carved out of `fc00::/7` (ADR 0015 section 3).
    TailnetV6,
    /// `169.254/16` or `fe80::/10`.
    LinkLocal,
    /// Shared address space `100.64.0.0/10`; needs `api.allow_cgnat_bind`.
    Cgnat,
    /// `0.0.0.0`, `::` or `::ffff:0.0.0.0`; needs `api.allow_unspecified_bind`.
    Unspecified,
    /// A global unicast address outside the IANA special-purpose registry (ADR 0015 section 3).
    /// The bind rule does not accept it yet.
    Public,
    /// Anything else.
    Refused,
}

/// Why a listen address was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum BindError {
    /// The address is not in an allowed class.
    NotLan,
    /// An unspecified address without `api.allow_unspecified_bind`.
    UnspecifiedNotAllowed,
    /// A CGNAT address without `api.allow_cgnat_bind`.
    CgnatNotAllowed,
    /// Port 0 asks the system for a random port.
    PortZero,
}

/// Classifies `ip`. An IPv6 scope id is not part of an `IpAddr` and is ignored.
#[must_use]
pub fn classify(ip: IpAddr) -> BindClass {
    match ip {
        IpAddr::V4(v4) => classify_v4(v4),
        IpAddr::V6(v6) => classify_v6(v6),
    }
}

fn classify_v4(ip: Ipv4Addr) -> BindClass {
    let [a, b, _, _] = ip.octets();
    if ip.is_unspecified() {
        BindClass::Unspecified
    } else if a == 127 {
        BindClass::Loopback
    } else if a == 10 || (a == 172 && b & 0xf0 == 16) || (a == 192 && b == 168) {
        BindClass::Private
    } else if a == 169 && b == 254 {
        BindClass::LinkLocal
    } else if a == 100 && b & 0xc0 == 64 {
        BindClass::Cgnat
    } else if is_global_v4(ip) {
        BindClass::Public
    } else {
        BindClass::Refused
    }
}

/// An IANA special-purpose entry: base address and prefix length.
type Net4 = ([u8; 4], u32);
type Net6 = ([u16; 8], u32);

/// The IPv4 special-purpose registry plus multicast and reserved space, as the author knew it on
/// 2026-12-18 (not fetched). Every entry is kept out of `Public`, including the three that are
/// reachable from the internet (`192.31.196/24`, `192.52.193/24`, `192.175.48/24`). The registry
/// sub-entries of `192.0.0.0/24` lie inside it.
const V4_NOT_GLOBAL: &[Net4] = &[
    ([0, 0, 0, 0], 8),
    ([10, 0, 0, 0], 8),
    ([100, 64, 0, 0], 10),
    ([127, 0, 0, 0], 8),
    ([169, 254, 0, 0], 16),
    ([172, 16, 0, 0], 12),
    ([192, 0, 0, 0], 24),
    ([192, 0, 2, 0], 24),
    ([192, 31, 196, 0], 24),
    ([192, 52, 193, 0], 24),
    ([192, 88, 99, 0], 24),
    ([192, 168, 0, 0], 16),
    ([192, 175, 48, 0], 24),
    ([198, 18, 0, 0], 15),
    ([198, 51, 100, 0], 24),
    ([203, 0, 113, 0], 24),
    ([224, 0, 0, 0], 4),
    ([240, 0, 0, 0], 4),
];

/// The IPv6 global unicast space `2000::/3`.
const V6_GLOBAL: Net6 = ([0x2000, 0, 0, 0, 0, 0, 0, 0], 3);

/// What stays out of [`V6_GLOBAL`]: `2001::/23` (IETF protocol assignments: Teredo, benchmarking,
/// AMT `2001:3::/32`, ORCHID, and the rest), documentation `2001:db8::/32` and `3fff::/20`, 6to4
/// `2002::/16` and the direct delegation `2620:4f:8000::/48`. Same date and source as
/// [`V4_NOT_GLOBAL`].
const V6_NOT_GLOBAL: &[Net6] = &[
    ([0x2001, 0, 0, 0, 0, 0, 0, 0], 23),
    ([0x2001, 0x0db8, 0, 0, 0, 0, 0, 0], 32),
    ([0x2002, 0, 0, 0, 0, 0, 0, 0], 16),
    ([0x2620, 0x004f, 0x8000, 0, 0, 0, 0, 0], 48),
    ([0x3fff, 0, 0, 0, 0, 0, 0, 0], 20),
];

fn in_net4(ip: Ipv4Addr, (base, len): Net4) -> bool {
    (u32::from(ip) ^ u32::from(Ipv4Addr::from(base))).leading_zeros() >= len
}

fn in_net6(ip: Ipv6Addr, (base, len): Net6) -> bool {
    (u128::from(ip) ^ u128::from(Ipv6Addr::from(base))).leading_zeros() >= len
}

fn is_global_v4(ip: Ipv4Addr) -> bool {
    !V4_NOT_GLOBAL.iter().any(|net| in_net4(ip, *net))
}

fn is_global_v6(ip: Ipv6Addr) -> bool {
    in_net6(ip, V6_GLOBAL) && !V6_NOT_GLOBAL.iter().any(|net| in_net6(ip, *net))
}

/// `fd7a:115c:a1e0::/48`.
const TAILNET_V6: Net6 = ([0xfd7a, 0x115c, 0xa1e0, 0, 0, 0, 0, 0], 48);

fn classify_v6(ip: Ipv6Addr) -> BindClass {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return classify_v4(v4);
    }
    let [first, ..] = ip.segments();
    if ip.is_unspecified() {
        BindClass::Unspecified
    } else if ip.is_loopback() {
        BindClass::Loopback
    } else if in_net6(ip, TAILNET_V6) {
        BindClass::TailnetV6
    } else if first & 0xfe00 == 0xfc00 {
        BindClass::UniqueLocal
    } else if first & 0xffc0 == 0xfe80 {
        BindClass::LinkLocal
    } else if is_global_v6(ip) {
        BindClass::Public
    } else {
        BindClass::Refused
    }
}

/// Applies the LAN-only rule to a listen address.
///
/// # Errors
/// [`BindError`] naming the first rule that fails.
pub fn check_bind(
    addr: SocketAddr,
    allow_unspecified: bool,
    allow_cgnat: bool,
) -> Result<BindClass, BindError> {
    if addr.port() == 0 {
        return Err(BindError::PortZero);
    }
    let class = classify(addr.ip());
    match class {
        // `Public` is refused as `Refused` was until the bind rule of ADR 0015 changes it.
        BindClass::Refused | BindClass::Public => Err(BindError::NotLan),
        BindClass::Unspecified if !allow_unspecified => Err(BindError::UnspecifiedNotAllowed),
        BindClass::Cgnat if !allow_cgnat => Err(BindError::CgnatNotAllowed),
        // `TailnetV6` passes as `UniqueLocal` did: the extra `allow_cgnat_bind` need is the bind
        // rule's change, not the classifier's.
        BindClass::Loopback
        | BindClass::Private
        | BindClass::UniqueLocal
        | BindClass::TailnetV6
        | BindClass::LinkLocal
        | BindClass::Cgnat
        | BindClass::Unspecified => Ok(class),
    }
}

#[cfg(test)]
mod tests {
    use super::BindClass::{
        Cgnat, LinkLocal, Loopback, Private, Public, Refused, TailnetV6, UniqueLocal, Unspecified,
    };
    use super::*;

    fn v4(s: &str) -> Ipv4Addr {
        s.parse().unwrap()
    }

    fn v6(s: &str) -> Ipv6Addr {
        s.parse().unwrap()
    }

    /// Every IPv4 range edge: first, last, and the address just outside each end. Every block of
    /// the special-purpose list next to global space has all four rows.
    const V4_TABLE: &[(&str, BindClass)] = &[
        // loopback 127/8
        ("126.255.255.255", Public),
        ("127.0.0.0", Loopback),
        ("127.0.0.1", Loopback),
        ("127.255.255.255", Loopback),
        ("128.0.0.0", Public),
        // 10/8
        ("9.255.255.255", Public),
        ("10.0.0.0", Private),
        ("10.255.255.255", Private),
        ("11.0.0.0", Public),
        // 172.16/12
        ("172.15.255.255", Public),
        ("172.16.0.0", Private),
        ("172.31.255.255", Private),
        ("172.32.0.0", Public),
        // 192.168/16
        ("192.167.255.255", Public),
        ("192.168.0.0", Private),
        ("192.168.255.255", Private),
        ("192.169.0.0", Public),
        // link-local 169.254/16
        ("169.253.255.255", Public),
        ("169.254.0.0", LinkLocal),
        ("169.254.255.255", LinkLocal),
        ("169.255.0.0", Public),
        // CGNAT 100.64/10
        ("100.63.255.255", Public),
        ("100.64.0.0", Cgnat),
        ("100.127.255.255", Cgnat),
        ("100.128.0.0", Public),
        // 0/8: only the exact unspecified address
        ("0.0.0.0", Unspecified),
        ("0.0.0.1", Refused),
        ("0.255.255.255", Refused),
        ("1.0.0.0", Public),
        // 192.0.0/24 protocol assignments
        ("191.255.255.255", Public),
        ("192.0.0.0", Refused),
        ("192.0.0.1", Refused),
        ("192.0.0.255", Refused),
        ("192.0.1.0", Public),
        // 192.0.2/24 documentation
        ("192.0.1.255", Public),
        ("192.0.2.0", Refused),
        ("192.0.2.1", Refused),
        ("192.0.2.255", Refused),
        ("192.0.3.0", Public),
        // 192.31.196/24 AS112-v4 (reachable from the internet, still Refused)
        ("192.31.195.255", Public),
        ("192.31.196.0", Refused),
        ("192.31.196.255", Refused),
        ("192.31.197.0", Public),
        // 192.52.193/24 AMT
        ("192.52.192.255", Public),
        ("192.52.193.0", Refused),
        ("192.52.193.255", Refused),
        ("192.52.194.0", Public),
        // 192.88.99/24 6to4 relay anycast (deprecated)
        ("192.88.98.255", Public),
        ("192.88.99.0", Refused),
        ("192.88.99.255", Refused),
        ("192.88.100.0", Public),
        // 192.175.48/24 AS112 direct delegation
        ("192.175.47.255", Public),
        ("192.175.48.0", Refused),
        ("192.175.48.255", Refused),
        ("192.175.49.0", Public),
        // 198.18/15 benchmarking
        ("198.17.255.255", Public),
        ("198.18.0.0", Refused),
        ("198.18.0.1", Refused),
        ("198.19.255.255", Refused),
        ("198.20.0.0", Public),
        // 198.51.100/24 documentation
        ("198.51.99.255", Public),
        ("198.51.100.0", Refused),
        ("198.51.100.1", Refused),
        ("198.51.100.255", Refused),
        ("198.51.101.0", Public),
        // 203.0.113/24 documentation
        ("203.0.112.255", Public),
        ("203.0.113.0", Refused),
        ("203.0.113.1", Refused),
        ("203.0.113.255", Refused),
        ("203.0.114.0", Public),
        // multicast 224/4 and reserved 240/4, broadcast
        ("223.255.255.255", Public),
        ("224.0.0.0", Refused),
        ("224.0.0.1", Refused),
        ("239.255.255.255", Refused),
        ("240.0.0.0", Refused),
        ("255.255.255.254", Refused),
        ("255.255.255.255", Refused),
        // ordinary global addresses
        ("8.8.8.8", Public),
        ("1.1.1.1", Public),
    ];

    #[test]
    fn v4_range_edges() {
        for (text, want) in V4_TABLE {
            assert_eq!(classify(IpAddr::V4(v4(text))), *want, "{text}");
        }
    }

    #[test]
    fn every_v4_case_is_classified_the_same_when_ipv4_mapped() {
        for (text, want) in V4_TABLE {
            let mapped = v4(text).to_ipv6_mapped();
            assert_eq!(classify(IpAddr::V6(mapped)), *want, "::ffff:{text}");
        }
    }

    /// Independent reference, written as inclusive intervals and never calling the classifier or
    /// its prefix table. The `Refused` intervals are the special-purpose list spelled out by hand.
    const V4_REFERENCE_REFUSED: &[(&str, &str)] = &[
        ("0.0.0.0", "0.255.255.255"),
        ("192.0.0.0", "192.0.0.255"),
        ("192.0.2.0", "192.0.2.255"),
        ("192.31.196.0", "192.31.196.255"),
        ("192.52.193.0", "192.52.193.255"),
        ("192.88.99.0", "192.88.99.255"),
        ("192.175.48.0", "192.175.48.255"),
        ("198.18.0.0", "198.19.255.255"),
        ("198.51.100.0", "198.51.100.255"),
        ("203.0.113.0", "203.0.113.255"),
        ("224.0.0.0", "255.255.255.255"),
    ];
    const V4_REFERENCE_CLASSED: &[(&str, &str, BindClass)] = &[
        ("127.0.0.0", "127.255.255.255", Loopback),
        ("10.0.0.0", "10.255.255.255", Private),
        ("172.16.0.0", "172.31.255.255", Private),
        ("192.168.0.0", "192.168.255.255", Private),
        ("169.254.0.0", "169.254.255.255", LinkLocal),
        ("100.64.0.0", "100.127.255.255", Cgnat),
    ];

    fn reference(ip: Ipv4Addr) -> BindClass {
        let n = u32::from(ip);
        let within = |lo: &str, hi: &str| u32::from(v4(lo)) <= n && n <= u32::from(v4(hi));
        if n == 0 {
            return Unspecified;
        }
        for (lo, hi, class) in V4_REFERENCE_CLASSED {
            if within(lo, hi) {
                return *class;
            }
        }
        if V4_REFERENCE_REFUSED.iter().any(|(lo, hi)| within(lo, hi)) {
            Refused
        } else {
            Public
        }
    }

    #[test]
    fn v4_matches_reference_over_every_slash_16_edge() {
        for hi in 0..=u16::MAX {
            for low in [0_u16, 1, 255, 256, 0x8000, u16::MAX] {
                let ip = Ipv4Addr::from(u32::from(hi) << 16 | u32::from(low));
                assert_eq!(classify_v4(ip), reference(ip), "{ip}");
            }
        }
    }

    /// Every interval end of the reference, and the address just outside it, is checked: this
    /// reaches the /24 and /15 edges the /16 sweep above cannot.
    #[test]
    fn v4_matches_reference_at_every_interval_edge() {
        let ends = V4_REFERENCE_REFUSED
            .iter()
            .map(|(lo, hi)| (*lo, *hi))
            .chain(V4_REFERENCE_CLASSED.iter().map(|(lo, hi, _)| (*lo, *hi)));
        let mut checked = 0_u32;
        for (lo, hi) in ends {
            let (lo, hi) = (u32::from(v4(lo)), u32::from(v4(hi)));
            for n in [lo.saturating_sub(1), lo, hi, hi.saturating_add(1)] {
                let ip = Ipv4Addr::from(n);
                assert_eq!(classify_v4(ip), reference(ip), "{ip}");
                checked = checked.saturating_add(1);
            }
        }
        assert_eq!(checked, 68, "17 intervals, 4 addresses each");
    }

    /// The global-space predicate alone, so the LAN entries of the special-purpose list are tested
    /// even though the LAN classes win before it is asked (10/8, 100.64/10, 127/8, 169.254/16,
    /// 172.16/12, 192.168/16).
    #[test]
    fn v4_global_predicate_excludes_every_special_purpose_block_at_its_edges() {
        let intervals = V4_REFERENCE_REFUSED
            .iter()
            .map(|(lo, hi)| (*lo, *hi))
            .chain(V4_REFERENCE_CLASSED.iter().map(|(lo, hi, _)| (*lo, *hi)));
        for (lo, hi) in intervals {
            let (lo, hi) = (u32::from(v4(lo)), u32::from(v4(hi)));
            assert!(!is_global_v4(Ipv4Addr::from(lo)), "{lo:#x}");
            assert!(!is_global_v4(Ipv4Addr::from(hi)), "{hi:#x}");
            assert!(!is_global_v4(Ipv4Addr::from(lo.saturating_add(1).min(hi))));
            // The addresses outside each end are global unless another interval is adjacent.
            for outside in [lo.saturating_sub(1), hi.saturating_add(1)] {
                let ip = Ipv4Addr::from(outside);
                assert_eq!(is_global_v4(ip), reference(ip) == Public, "{ip}");
            }
        }
    }

    /// Every /24 under the first octets that hold a special-purpose block below /16.
    #[test]
    fn v4_matches_reference_over_every_slash_24_of_the_special_use_neighbourhoods() {
        for first in [100_u8, 169, 192, 198, 203] {
            for second in 0..=u8::MAX {
                for third in 0..=u8::MAX {
                    for last in [0_u8, 255] {
                        let ip = Ipv4Addr::new(first, second, third, last);
                        assert_eq!(classify_v4(ip), reference(ip), "{ip}");
                    }
                }
            }
        }
    }

    const V6_TABLE: &[(&str, BindClass)] = &[
        ("::", Unspecified),
        ("::1", Loopback),
        ("::2", Refused),
        ("0:0:0:0:0:0:1:0", Refused),
        // unique local fc00::/7
        ("fbff:ffff:ffff:ffff:ffff:ffff:ffff:ffff", Refused),
        ("fc00::", UniqueLocal),
        ("fd12:3456::1", UniqueLocal),
        ("fdff:ffff:ffff:ffff:ffff:ffff:ffff:ffff", UniqueLocal),
        ("fe00::", Refused),
        // Tailscale fd7a:115c:a1e0::/48, carved out of unique local
        ("fd7a:115c:a1df:ffff:ffff:ffff:ffff:ffff", UniqueLocal),
        ("fd7a:115c:a1e0::", TailnetV6),
        ("fd7a:115c:a1e0::1", TailnetV6),
        ("fd7a:115c:a1e0:ffff:ffff:ffff:ffff:ffff", TailnetV6),
        ("fd7a:115c:a1e1::", UniqueLocal),
        ("fd7a:115b:a1e0::1", UniqueLocal),
        ("fd7a:115d:a1e0::1", UniqueLocal),
        ("fd79:115c:a1e0::1", UniqueLocal),
        ("fd7b:115c:a1e0::1", UniqueLocal),
        // link-local fe80::/10
        ("fe7f:ffff:ffff:ffff:ffff:ffff:ffff:ffff", Refused),
        ("fe80::", LinkLocal),
        ("fe80::1", LinkLocal),
        ("febf:ffff:ffff:ffff:ffff:ffff:ffff:ffff", LinkLocal),
        ("fec0::", Refused),
        // multicast, discard
        ("ff00::", Refused),
        ("ff02::1", Refused),
        ("ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff", Refused),
        ("100::1", Refused),
        ("4000::", Refused),
        ("5f00::1", Refused),
        // global unicast 2000::/3 and its special-purpose carve-outs
        ("1fff:ffff:ffff:ffff:ffff:ffff:ffff:ffff", Refused),
        ("2000::", Public),
        ("2000:ffff:ffff:ffff:ffff:ffff:ffff:ffff", Public),
        // 2001::/23 protocol assignments: Teredo, PCP, benchmarking, AMT, AS112, ORCHID
        ("2001::", Refused),
        ("2001::1", Refused),
        ("2001:1::1", Refused),
        ("2001:2::1", Refused),
        ("2001:3::1", Refused),
        ("2001:4:112::1", Refused),
        ("2001:10::1", Refused),
        ("2001:1ff:ffff:ffff:ffff:ffff:ffff:ffff", Refused),
        ("2001:200::", Public),
        // 2001:db8::/32 documentation
        ("2001:db7:ffff:ffff:ffff:ffff:ffff:ffff", Public),
        ("2001:db8::", Refused),
        ("2001:db8::1", Refused),
        ("2001:db8:ffff:ffff:ffff:ffff:ffff:ffff", Refused),
        ("2001:db9::", Public),
        // 2002::/16 6to4
        ("2001:ffff:ffff:ffff:ffff:ffff:ffff:ffff", Public),
        ("2002::", Refused),
        ("2002:ffff:ffff:ffff:ffff:ffff:ffff:ffff", Refused),
        ("2003::", Public),
        // 2620:4f:8000::/48 direct delegation
        ("2620:4f:7fff:ffff:ffff:ffff:ffff:ffff", Public),
        ("2620:4f:8000::", Refused),
        ("2620:4f:8000:ffff:ffff:ffff:ffff:ffff", Refused),
        ("2620:4f:8001::", Public),
        // 3fff::/20 documentation
        ("3ffe:ffff:ffff:ffff:ffff:ffff:ffff:ffff", Public),
        ("3fff::", Refused),
        ("3fff:fff:ffff:ffff:ffff:ffff:ffff:ffff", Refused),
        ("3fff:1000::", Public),
        ("3fff:ffff:ffff:ffff:ffff:ffff:ffff:ffff", Public),
        // ordinary global addresses
        ("2606:4700:4700::1111", Public),
        ("2001:4860:4860::8888", Public),
        // embedded IPv4 forms other than IPv4-mapped: refused whatever they embed
        ("::10.0.0.1", Refused),
        ("::127.0.0.1", Refused),
        ("::192.168.1.1", Refused),
        ("::0.0.0.2", Refused),
        ("::8.8.8.8", Refused),
        ("64:ff9b::10.0.0.1", Refused),
        ("64:ff9b::7f00:1", Refused),
        ("64:ff9b::808:808", Refused),
        ("64:ff9b:1::a00:1", Refused),
        ("64:ff9b:1::808:808", Refused),
        ("2002:c0a8:101::", Refused),
        ("2002:a00:1::1", Refused),
        ("2002:7f00:1::1", Refused),
        ("2002:808:808::1", Refused),
        ("2001:0:4136:e378:8000:63bf:3fff:fdd2", Refused),
        ("::ffff:0:10.0.0.1", Refused),
        ("::ffff:0:a00:1", Refused),
        ("::ffff:0:808:808", Refused),
        // mapped forms written in IPv6 notation
        ("::ffff:10.0.0.1", Private),
        ("::ffff:a00:1", Private),
        ("::ffff:0.0.0.0", Unspecified),
        ("::ffff:8.8.8.8", Public),
        ("::ffff:808:808", Public),
        ("::ffff:1.0.0.0", Public),
        ("::ffff:192.0.2.1", Refused),
        ("::ffff:100.64.0.1", Cgnat),
        ("::ffff:255.255.255.255", Refused),
    ];

    #[test]
    fn v6_table() {
        for (text, want) in V6_TABLE {
            assert_eq!(classify(IpAddr::V6(v6(text))), *want, "{text}");
        }
    }

    /// The IPv6 reference: inclusive `u128` intervals, spelled out by hand, never the classifier.
    const V6_REFERENCE_REFUSED: &[(&str, &str)] = &[
        ("2001::", "2001:1ff:ffff:ffff:ffff:ffff:ffff:ffff"),
        ("2001:db8::", "2001:db8:ffff:ffff:ffff:ffff:ffff:ffff"),
        ("2002::", "2002:ffff:ffff:ffff:ffff:ffff:ffff:ffff"),
        ("2620:4f:8000::", "2620:4f:8000:ffff:ffff:ffff:ffff:ffff"),
        ("3fff::", "3fff:fff:ffff:ffff:ffff:ffff:ffff:ffff"),
    ];
    const V6_REFERENCE_CLASSED: &[(&str, &str, BindClass)] = &[
        ("::1", "::1", Loopback),
        (
            "fd7a:115c:a1e0::",
            "fd7a:115c:a1e0:ffff:ffff:ffff:ffff:ffff",
            TailnetV6,
        ),
        (
            "fc00::",
            "fdff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            UniqueLocal,
        ),
        (
            "fe80::",
            "febf:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            LinkLocal,
        ),
    ];

    /// `ip` is never IPv4-mapped in these sweeps, so the reference needs no mapped rule.
    fn reference6(ip: Ipv6Addr) -> BindClass {
        let n = u128::from(ip);
        let within = |lo: &str, hi: &str| u128::from(v6(lo)) <= n && n <= u128::from(v6(hi));
        if n == 0 {
            return Unspecified;
        }
        // The narrower classed ranges win over the wider ones: the Tailscale range is listed
        // before unique local.
        for (lo, hi, class) in V6_REFERENCE_CLASSED {
            if within(lo, hi) {
                return *class;
            }
        }
        let global = within("2000::", "3fff:ffff:ffff:ffff:ffff:ffff:ffff:ffff");
        if global && !V6_REFERENCE_REFUSED.iter().any(|(lo, hi)| within(lo, hi)) {
            Public
        } else {
            Refused
        }
    }

    #[test]
    fn v6_matches_reference_at_every_interval_edge() {
        let ends = V6_REFERENCE_REFUSED
            .iter()
            .map(|(lo, hi)| (*lo, *hi))
            .chain(V6_REFERENCE_CLASSED.iter().map(|(lo, hi, _)| (*lo, *hi)))
            .chain([("2000::", "3fff:ffff:ffff:ffff:ffff:ffff:ffff:ffff")]);
        let mut checked = 0_u32;
        for (lo, hi) in ends {
            let (lo, hi) = (u128::from(v6(lo)), u128::from(v6(hi)));
            for n in [lo.saturating_sub(1), lo, hi, hi.saturating_add(1)] {
                let ip = Ipv6Addr::from(n);
                assert_eq!(classify_v6(ip), reference6(ip), "{ip}");
                checked = checked.saturating_add(1);
            }
        }
        assert_eq!(checked, 40, "10 intervals, 4 addresses each");
    }

    /// Every first segment, with a fixed set of second segments around the carve-outs and both
    /// ends of the tail. None of these is IPv4-mapped or `::`.
    #[test]
    fn v6_matches_reference_over_every_first_segment() {
        let seconds = [
            0_u16, 1, 3, 4, 0x10, 0xf, 0x1ff, 0x200, 0xdb7, 0xdb8, 0xdb9, 0xfff, 0x1000, 0x115b,
            0x115c, 0x115d, 0x8000, 0xffff,
        ];
        for first in 0..=u16::MAX {
            for second in seconds {
                for (third, tail) in [
                    (0_u16, 0_u16),
                    (0xa1e0, 0),
                    (0x4f, 0xffff),
                    (0xffff, 0xffff),
                ] {
                    let ip = Ipv6Addr::new(first, second, third, 0, 0, 0, 0, tail);
                    if ip.to_ipv4_mapped().is_some() || ip.is_unspecified() {
                        continue;
                    }
                    assert_eq!(classify_v6(ip), reference6(ip), "{ip}");
                }
            }
        }
    }

    /// A special-purpose address is never `Public`, including the registry blocks reachable from
    /// the internet and the shared and documentation ranges of both families.
    #[test]
    fn special_purpose_addresses_are_never_public() {
        for text in [
            "100.64.0.1",
            "192.0.2.1",
            "192.31.196.1",
            "192.52.193.1",
            "192.175.48.1",
            "2001:3::1",
            "2002::1",
            "2620:4f:8000::1",
            "2001:db8::1",
        ] {
            let ip: IpAddr = text.parse().unwrap();
            assert_ne!(classify(ip), Public, "{text}");
        }
    }

    fn check(text: &str, unspec: bool, cgnat: bool) -> Result<BindClass, BindError> {
        check_bind(text.parse().unwrap(), unspec, cgnat)
    }

    /// The classifier as it was before `TailnetV6` and `Public` existed, frozen as the
    /// regression reference for `check_bind`.
    fn legacy_class(ip: IpAddr) -> BindClass {
        match ip {
            IpAddr::V4(ip) => {
                let [a, b, _, _] = ip.octets();
                if ip.is_unspecified() {
                    Unspecified
                } else if a == 127 {
                    Loopback
                } else if a == 10 || (a == 172 && b & 0xf0 == 16) || (a == 192 && b == 168) {
                    Private
                } else if a == 169 && b == 254 {
                    LinkLocal
                } else if a == 100 && b & 0xc0 == 64 {
                    Cgnat
                } else {
                    Refused
                }
            }
            IpAddr::V6(ip) => {
                if let Some(mapped) = ip.to_ipv4_mapped() {
                    return legacy_class(IpAddr::V4(mapped));
                }
                let [first, ..] = ip.segments();
                if ip.is_unspecified() {
                    Unspecified
                } else if ip.is_loopback() {
                    Loopback
                } else if first & 0xfe00 == 0xfc00 {
                    UniqueLocal
                } else if first & 0xffc0 == 0xfe80 {
                    LinkLocal
                } else {
                    Refused
                }
            }
        }
    }

    fn legacy_check(ip: IpAddr, unspec: bool, cgnat: bool) -> Result<BindClass, BindError> {
        match legacy_class(ip) {
            Refused => Err(BindError::NotLan),
            Unspecified if !unspec => Err(BindError::UnspecifiedNotAllowed),
            Cgnat if !cgnat => Err(BindError::CgnatNotAllowed),
            class => Ok(class),
        }
    }

    /// `check_bind` must give the old verdict for every address, with the one change that an
    /// accepted `fd7a:115c:a1e0::/48` bind reports `TailnetV6` instead of `UniqueLocal`.
    fn assert_check_unchanged(ip: IpAddr) {
        for (unspec, cgnat) in [(false, false), (false, true), (true, false), (true, true)] {
            let want = match legacy_check(ip, unspec, cgnat) {
                Ok(UniqueLocal) if classify(ip) == TailnetV6 => Ok(TailnetV6),
                other => other,
            };
            let got = check_bind(SocketAddr::new(ip, 8080), unspec, cgnat);
            assert_eq!(got, want, "{ip} unspec={unspec} cgnat={cgnat}");
        }
    }

    #[test]
    fn check_bind_is_unchanged_for_every_existing_table_row() {
        for (text, _) in V4_TABLE {
            assert_check_unchanged(IpAddr::V4(v4(text)));
            assert_check_unchanged(IpAddr::V6(v4(text).to_ipv6_mapped()));
        }
        for (text, _) in V6_TABLE {
            assert_check_unchanged(IpAddr::V6(v6(text)));
        }
    }

    #[test]
    fn check_bind_is_unchanged_over_every_slash_16_edge() {
        for hi in 0..=u16::MAX {
            for low in [0_u16, 1, 0x8000, u16::MAX] {
                let ip = Ipv4Addr::from(u32::from(hi) << 16 | u32::from(low));
                assert_check_unchanged(IpAddr::V4(ip));
            }
        }
        for first in 0..=u16::MAX {
            for second in [0_u16, 0x115c, 0xffff] {
                assert_check_unchanged(IpAddr::V6(Ipv6Addr::new(
                    first, second, 0xa1e0, 0, 0, 0, 0, 1,
                )));
            }
        }
    }

    #[test]
    fn public_is_refused_by_check_bind_whatever_the_flags() {
        for text in [
            "8.8.8.8:80",
            "1.1.1.1:80",
            "[::ffff:8.8.8.8]:80",
            "[2606:4700:4700::1111]:80",
            "[2000::]:80",
            "[3fff:1000::]:80",
        ] {
            assert_eq!(classify(text.parse::<SocketAddr>().unwrap().ip()), Public);
            for (unspec, cgnat) in [(false, false), (false, true), (true, false), (true, true)] {
                assert_eq!(check(text, unspec, cgnat), Err(BindError::NotLan), "{text}");
            }
        }
    }

    #[test]
    fn tailnet_v6_binds_like_unique_local_until_the_bind_rule_changes() {
        for (text, class) in [
            ("[fd7a:115c:a1e0::1]:80", TailnetV6),
            ("[fd7a:115c:a1e1::1]:80", UniqueLocal),
            ("[fd00::1]:80", UniqueLocal),
        ] {
            assert_eq!(check(text, false, false), Ok(class), "{text}");
        }
    }

    #[test]
    fn unspecified_needs_its_own_flag_in_all_three_forms() {
        for text in ["0.0.0.0:8080", "[::]:8080", "[::ffff:0.0.0.0]:8080"] {
            assert_eq!(
                check(text, false, false),
                Err(BindError::UnspecifiedNotAllowed),
                "{text}"
            );
            assert_eq!(
                check(text, false, true),
                Err(BindError::UnspecifiedNotAllowed),
                "{text} cgnat flag must not open it"
            );
            assert_eq!(check(text, true, false), Ok(Unspecified), "{text}");
        }
    }

    #[test]
    fn cgnat_needs_its_own_flag() {
        for text in [
            "100.64.0.1:80",
            "100.127.255.255:80",
            "[::ffff:100.64.0.1]:80",
        ] {
            assert_eq!(check(text, false, false), Err(BindError::CgnatNotAllowed));
            assert_eq!(
                check(text, true, false),
                Err(BindError::CgnatNotAllowed),
                "{text} unspecified flag must not open it"
            );
            assert_eq!(check(text, false, true), Ok(Cgnat), "{text}");
        }
    }

    #[test]
    fn flags_never_open_refused_addresses() {
        for text in [
            "192.0.2.1:80",
            "8.8.8.8:80",
            "[2001:db8::1]:80",
            "[ff02::1]:80",
            "[2002::1]:80",
            "192.31.196.1:80",
        ] {
            assert_eq!(check(text, true, true), Err(BindError::NotLan), "{text}");
        }
    }

    #[test]
    fn default_flags_accept_the_lan_classes() {
        for (text, class) in [
            ("127.0.0.1:80", Loopback),
            ("[::1]:80", Loopback),
            ("10.1.2.3:80", Private),
            ("172.16.0.1:80", Private),
            ("192.168.1.1:80", Private),
            ("[fd00::1]:80", UniqueLocal),
            ("169.254.1.1:80", LinkLocal),
            ("[fe80::1]:80", LinkLocal),
            ("[::ffff:192.168.1.1]:80", Private),
        ] {
            assert_eq!(check(text, false, false), Ok(class), "{text}");
        }
    }

    #[test]
    fn port_zero_is_refused_for_every_class() {
        for text in ["127.0.0.1:0", "[fe80::1]:0", "0.0.0.0:0"] {
            assert_eq!(check(text, true, true), Err(BindError::PortZero), "{text}");
        }
    }

    #[test]
    fn numeric_scope_ids_are_ignored_for_classification() {
        assert_eq!(check("[fe80::1%2]:80", false, false), Ok(LinkLocal));
        assert_eq!(
            check("[fe80::1%4294967295]:80", false, false),
            Ok(LinkLocal)
        );
        assert_eq!(
            check("[2001:db8::1%2]:80", false, false),
            Err(BindError::NotLan)
        );
    }

    #[test]
    fn non_numeric_scope_ids_missing_ports_and_hostnames_do_not_parse() {
        for text in [
            "[fe80::1%eth0]:80",
            "[fe80::1%]:80",
            "fe80::1%2:80",
            "127.0.0.1",
            "[::1]",
            "localhost:80",
            "example.com:80",
            ":80",
            "",
            "127.0.0.1:99999",
            "127.0.0.1:-1",
            "1.2.3:80",
            "0x7f.0.0.1:80",
            "127.1:80",
            "010.0.0.1:80",
        ] {
            assert!(text.parse::<SocketAddr>().is_err(), "{text:?}");
        }
    }
}
