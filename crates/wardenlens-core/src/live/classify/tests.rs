//! Tests for the section 8 classifier (ADR 0008). Addresses are loopback, RFC 5737 / RFC 3849
//! documentation ranges and the range *shapes* of the ADR; no site address appears (ARCH-7).

use std::net::IpAddr;

use super::*;

fn ip(s: &str) -> IpAddr {
    s.parse().expect("test address")
}

fn net(s: &str) -> IpNet {
    s.parse().expect("test net")
}

/// A classifier with the ADR's default local list, the two tailnet prefixes of ADR 0015's shape
/// (the IPv4 CGNAT range and a unique-local /48 inside `fc00::/7`) and no trusted proxy.
fn with_tailnet() -> ClientClassifier {
    ClientClassifier::new(ClassifierConfig {
        tailnet_networks: vec![net("100.64.0.0/10"), net("fd7a:115c:a1e0::/48")],
        ..ClassifierConfig::default()
    })
}

fn plain(c: &ClientClassifier, a: &str) -> ClientClass {
    c.classify(ip(a), &ForwardHeaders::default())
}

#[test]
fn peer_address_table() {
    use ClientClass::{Local, Remote};
    let c = with_tailnet();
    let rows: &[(&str, ClientClass)] = &[
        // loopback
        ("127.0.0.1", Local),
        ("127.255.255.255", Local),
        ("::1", Local),
        ("::ffff:127.0.0.1", Local),
        // RFC 1918 edges
        ("10.0.0.0", Local),
        ("10.255.255.255", Local),
        ("9.255.255.255", Remote),
        ("11.0.0.0", Remote),
        ("172.15.255.255", Remote),
        ("172.16.0.0", Local),
        ("172.31.255.255", Local),
        ("172.32.0.0", Remote),
        ("192.167.255.255", Remote),
        ("192.168.0.0", Local),
        ("192.168.255.255", Local),
        ("192.169.0.0", Remote),
        // link-local
        ("169.254.0.1", Local),
        ("169.253.255.255", Remote),
        ("169.255.0.0", Remote),
        ("fe80::1", Local),
        ("febf::1", Local),
        ("fec0::1", Remote),
        // unique-local
        ("fc00::1", Local),
        ("fdff::1", Local),
        ("fbff::1", Remote),
        ("fe00::1", Remote),
        // tailnet: checked first, so the IPv6 one is Remote although inside fc00::/7
        ("100.64.0.1", Remote),
        ("100.127.255.255", Remote),
        ("fd7a:115c:a1e0::1", Remote),
        ("fd7a:115c:a1e0:ffff::1", Remote),
        ("fd7a:115c:a1e1::1", Local),
        // CGNAT is never local, with or without a tailnet list
        ("100.63.255.255", Remote),
        ("100.128.0.0", Remote),
        // public
        ("192.0.2.1", Remote),
        ("198.51.100.7", Remote),
        ("8.8.8.8", Remote),
        ("0.0.0.0", Remote),
        ("::", Remote),
        ("2001:db8::1", Remote),
        ("2606:4700::1", Remote),
        // v4-mapped: classed by the IPv4 form
        ("::ffff:192.168.1.1", Local),
        ("::ffff:10.1.2.3", Local),
        ("::ffff:172.16.0.1", Local),
        ("::ffff:169.254.1.1", Local),
        ("::ffff:100.64.0.1", Remote),
        ("::ffff:192.0.2.1", Remote),
        ("::ffff:8.8.8.8", Remote),
        ("::ffff:172.32.0.1", Remote),
    ];
    for (addr, want) in rows {
        assert_eq!(plain(&c, addr), *want, "{addr}");
    }
}

#[test]
fn tailnet_list_is_checked_before_the_local_list() {
    // Without the tailnet list the ULA entry makes the same address Local: the order is what
    // keeps it Remote.
    let bare = ClientClassifier::new(ClassifierConfig {
        tailnet_networks: vec![],
        ..ClassifierConfig::default()
    });
    assert_eq!(plain(&bare, "fd7a:115c:a1e0::1"), ClientClass::Local);
    assert_eq!(
        plain(&with_tailnet(), "fd7a:115c:a1e0::1"),
        ClientClass::Remote
    );
    // A mapped tailnet IPv4 address is checked by its IPv4 form against a v4 tailnet entry that
    // overlaps the local list.
    let overlap = ClientClassifier::new(ClassifierConfig {
        tailnet_networks: vec![net("10.9.0.0/16")],
        ..ClassifierConfig::default()
    });
    assert_eq!(plain(&overlap, "10.9.1.1"), ClientClass::Remote);
    assert_eq!(plain(&overlap, "::ffff:10.9.1.1"), ClientClass::Remote);
    assert_eq!(plain(&overlap, "10.10.1.1"), ClientClass::Local);
}

#[test]
fn an_operator_can_add_a_global_ipv6_prefix_as_local() {
    let c = ClientClassifier::new(ClassifierConfig {
        local_networks: {
            let mut l = ClassifierConfig::default().local_networks;
            l.push(net("2001:db8:abcd::/48"));
            l
        },
        ..ClassifierConfig::default()
    });
    assert_eq!(plain(&c, "2001:db8:abcd::5"), ClientClass::Local);
    assert_eq!(plain(&c, "2001:db8:abce::5"), ClientClass::Remote);
}

#[test]
fn an_empty_local_list_makes_everyone_remote() {
    let c = ClientClassifier::new(ClassifierConfig {
        local_networks: vec![],
        ..ClassifierConfig::default()
    });
    assert_eq!(plain(&c, "127.0.0.1"), ClientClass::Remote);
}

fn proxied() -> ClientClassifier {
    ClientClassifier::new(ClassifierConfig {
        tailnet_networks: vec![net("100.64.0.0/10"), net("fd7a:115c:a1e0::/48")],
        trusted_proxies: vec![net("127.0.0.1/32"), net("192.0.2.0/24")],
        ..ClassifierConfig::default()
    })
}

fn xff<'a>(lines: &'a [&'a str]) -> ForwardHeaders<'a> {
    ForwardHeaders {
        x_forwarded_for: Some(lines),
        ..ForwardHeaders::default()
    }
}

#[test]
fn forwarding_headers_from_an_untrusted_peer_make_it_remote() {
    use ClientClass::Remote;
    let c = proxied();
    // Peers that would otherwise be Local, each header on its own.
    for peer in ["127.0.0.2", "::1", "192.168.1.9"] {
        let with = [
            ForwardHeaders {
                forwarded: true,
                ..ForwardHeaders::default()
            },
            ForwardHeaders {
                x_real_ip: true,
                ..ForwardHeaders::default()
            },
            xff(&["192.168.1.2"]),
        ];
        for h in &with {
            assert_eq!(c.classify(ip(peer), h), Remote, "{peer} {h:?}");
        }
        assert_eq!(
            c.classify(ip(peer), &ForwardHeaders::default()),
            ClientClass::Local
        );
    }
}

#[test]
fn a_trusted_peer_takes_the_address_from_x_forwarded_for_only() {
    use ClientClass::{Local, Remote};
    let c = proxied();
    let lan = "192.168.1.20";
    let cases: &[(&[&str], ClientClass)] = &[
        // a tailscale-serve style request: loopback peer, tailnet client
        (&["100.64.1.2"], Remote),
        (&["fd7a:115c:a1e0::7"], Remote),
        (&[lan], Local),
        // all trusted: the leftmost entry, classed by its own address (192.0.2.0/24 is trusted but not local)
        (&["192.0.2.99"], Remote),
        // scanned from the right, trusted skipped
        (&["8.8.8.8, 192.168.1.20"], Local),
        (&["192.168.1.20, 8.8.8.8"], Remote),
        (&["192.168.1.20, 192.0.2.5"], Local),
        (&["8.8.8.8, 192.168.1.20, 192.0.2.5, 127.0.0.1"], Local),
        // lines are joined in order
        (&["8.8.8.8", "192.168.1.20"], Local),
        (&["192.168.1.20", "8.8.8.8"], Remote),
        // all-trusted chain uses the leftmost entry
        (&["127.0.0.1, 192.0.2.5"], Local),
        // malformed entry anywhere is Remote
        (&["192.168.1.20, not-an-ip"], Remote),
        (&["not-an-ip, 192.168.1.20"], Remote),
        (&["192.168.1.20,"], Remote),
        (&[""], Remote),
        (&["192.168.1.20, , 8.8.8.8"], Remote),
        (&["192.168.1.20:8080"], Remote),
        (&["[::1]"], Remote),
        (&["192.168.1.20", ""], Remote),
        // v4-mapped client
        (&["\u{a0}192.168.1.20"], Remote), // NBSP is not HTTP whitespace
        (&[" \t192.168.1.20\t "], Local),
        (&["::ffff:192.168.1.20"], Local),
        (&["::ffff:100.64.1.2"], Remote),
        // a trusted entry written as a mapped address is still trusted
        (&["8.8.8.8, ::ffff:127.0.0.1"], Remote),
    ];
    for (lines, want) in cases {
        assert_eq!(c.classify(ip("127.0.0.1"), &xff(lines)), *want, "{lines:?}");
    }
}

#[test]
fn forwarded_and_x_real_ip_from_a_trusted_peer() {
    use ClientClass::{Local, Remote};
    let c = proxied();
    let peer = ip("127.0.0.1");
    // Forwarded alone, X-Real-IP alone: Remote (the address cannot be learned).
    assert_eq!(
        c.classify(
            peer,
            &ForwardHeaders {
                forwarded: true,
                ..Default::default()
            }
        ),
        Remote
    );
    assert_eq!(
        c.classify(
            peer,
            &ForwardHeaders {
                x_real_ip: true,
                ..Default::default()
            }
        ),
        Remote
    );
    // Forwarded next to X-Forwarded-For: Remote even with a local client.
    assert_eq!(
        c.classify(
            peer,
            &ForwardHeaders {
                forwarded: true,
                x_forwarded_for: Some(&["192.168.1.20"]),
                ..Default::default()
            }
        ),
        Remote
    );
    // X-Real-IP next to X-Forwarded-For is ignored for the address.
    assert_eq!(
        c.classify(
            peer,
            &ForwardHeaders {
                x_real_ip: true,
                x_forwarded_for: Some(&["192.168.1.20"]),
                ..Default::default()
            }
        ),
        Local
    );
    // No header at all from a trusted peer: the peer's own address.
    assert_eq!(c.classify(peer, &ForwardHeaders::default()), Local);
}

#[test]
fn x_forwarded_for_is_bounded() {
    let c = proxied();
    let ok_chain = vec!["192.168.1.20"; MAX_FORWARDED_ENTRIES].join(",");
    assert_eq!(
        c.classify(ip("127.0.0.1"), &xff(&[&ok_chain])),
        ClientClass::Local
    );
    let too_many = vec!["192.168.1.20"; MAX_FORWARDED_ENTRIES + 1].join(",");
    assert_eq!(
        c.classify(ip("127.0.0.1"), &xff(&[&too_many])),
        ClientClass::Remote
    );
    // Many lines of one entry count the same.
    let lines = vec!["192.168.1.20"; MAX_FORWARDED_ENTRIES + 1];
    assert_eq!(
        c.classify(ip("127.0.0.1"), &xff(&lines)),
        ClientClass::Remote
    );
    let lines_ok = vec!["192.168.1.20"; MAX_FORWARDED_ENTRIES];
    assert_eq!(
        c.classify(ip("127.0.0.1"), &xff(&lines_ok)),
        ClientClass::Local
    );
    // A huge single entry is malformed, not an allocation (SEC-2).
    let huge = "9".repeat(10_000);
    assert_eq!(
        c.classify(ip("127.0.0.1"), &xff(&[&huge])),
        ClientClass::Remote
    );
}

#[test]
fn ipnet_parses_masks_and_refuses() {
    assert!(net("10.0.0.0/8").contains(ip("10.255.255.255")));
    assert!(!net("10.0.0.0/8").contains(ip("11.0.0.0")));
    assert!(net("0.0.0.0/0").contains(ip("203.0.113.9")));
    assert!(!net("0.0.0.0/0").contains(ip("::1")), "families never mix");
    assert!(net("::/0").contains(ip("2001:db8::1")));
    assert!(net("192.0.2.5/32").contains(ip("192.0.2.5")));
    assert!(!net("192.0.2.5/32").contains(ip("192.0.2.6")));
    // Host bits are masked off, not refused.
    assert!(net("192.0.2.77/24").contains(ip("192.0.2.1")));
    assert!(net("2001:db8::ff/32").contains(ip("2001:db8:1::1")));
    // Boundary prefix lengths.
    assert_eq!("10.0.0.0/32".parse::<IpNet>().map(|n| n.prefix()), Ok(32));
    assert_eq!("::/128".parse::<IpNet>().map(|n| n.prefix()), Ok(128));
    assert_eq!(
        "10.0.0.0/33".parse::<IpNet>(),
        Err(NetParseError::PrefixTooLong)
    );
    assert_eq!("::/129".parse::<IpNet>(), Err(NetParseError::PrefixTooLong));
    assert_eq!("10.0.0.0".parse::<IpNet>(), Err(NetParseError::NoPrefix));
    assert_eq!("10.0.0.0/".parse::<IpNet>(), Err(NetParseError::BadPrefix));
    assert_eq!(
        "10.0.0.0/-1".parse::<IpNet>(),
        Err(NetParseError::BadPrefix)
    );
    assert_eq!(
        "10.0.0.0/+8".parse::<IpNet>(),
        Err(NetParseError::BadPrefix)
    );
    assert_eq!(
        "10.0.0.0/8/8".parse::<IpNet>(),
        Err(NetParseError::BadPrefix)
    );
    // Round 2 (named in the brief): three digits above the width are PrefixTooLong, not BadPrefix.
    assert_eq!(
        "10.0.0.0/256".parse::<IpNet>(),
        Err(NetParseError::PrefixTooLong)
    );
    assert_eq!("::/999".parse::<IpNet>(), Err(NetParseError::PrefixTooLong));
    assert_eq!(
        "10.0.0.0/1000".parse::<IpNet>(),
        Err(NetParseError::BadPrefix)
    );
    assert_eq!(
        "nonsense/8".parse::<IpNet>(),
        Err(NetParseError::BadAddress)
    );
    assert_eq!("/8".parse::<IpNet>(), Err(NetParseError::BadAddress));
    assert_eq!("".parse::<IpNet>(), Err(NetParseError::NoPrefix));
}

#[test]
fn every_net_parse_error_has_a_distinct_message() {
    let all = [
        NetParseError::NoPrefix,
        NetParseError::BadAddress,
        NetParseError::BadPrefix,
        NetParseError::PrefixTooLong,
    ];
    let mut msgs: Vec<String> = all.iter().map(ToString::to_string).collect();
    msgs.sort();
    msgs.dedup();
    assert_eq!(msgs.len(), all.len());
}

#[test]
fn default_local_list_is_exactly_the_adr_list() {
    let got: Vec<String> = ClassifierConfig::default()
        .local_networks
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        got,
        [
            "127.0.0.0/8",
            "::1/128",
            "10.0.0.0/8",
            "172.16.0.0/12",
            "192.168.0.0/16",
            "fc00::/7",
            "169.254.0.0/16",
            "fe80::/10"
        ]
    );
    let tail: Vec<String> = ClassifierConfig::default()
        .tailnet_networks
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(tail, ["100.64.0.0/10", "fd7a:115c:a1e0::/48"]);
    assert_eq!(
        ClassifierConfig::default().trusted_proxies,
        Vec::<IpNet>::new()
    );
}

#[test]
fn the_default_classifier_classes_tailnet_peers_remote() {
    let c = ClientClassifier::new(ClassifierConfig::default());
    for a in ["fd7a:115c:a1e0::1", "100.64.0.1", "::ffff:100.64.0.1"] {
        assert_eq!(plain(&c, a), ClientClass::Remote, "{a}");
    }
    // Only the /48 is tailnet, its neighbour in the ULA range stays local.
    assert_eq!(plain(&c, "fd7a:115c:a1e1::1"), ClientClass::Local);
}

#[test]
fn a_mapped_network_is_stored_in_its_ipv4_form() {
    let n = |s: &str| net(s).to_string();
    assert_eq!(n("::ffff:10.0.0.0/104"), "10.0.0.0/8");
    assert_eq!(n("::ffff:127.0.0.1/128"), "127.0.0.1/32");
    assert_eq!(n("::ffff:0.0.0.0/96"), "0.0.0.0/0");
    // Below /96 the entry covers more than the mapped range: it stays IPv6.
    assert_eq!(n("::ffff:0.0.0.0/95"), "::fffe:0:0/95");
    assert!(net("::ffff:0.0.0.0/95").contains(ip("::fffe:1:1")));
    assert!(net("::ffff:0.0.0.0/96").contains(ip("203.0.113.1")));
    assert!(!net("::ffff:0.0.0.0/96").contains(ip("::1")));
}

#[test]
fn only_space_and_tab_are_whitespace_around_an_entry() {
    assert!(is_ows(' ') && is_ows('\t'));
    for c in [
        '\u{a0}', '\n', '\r', '\u{b}', '\u{c}', '\u{85}', '\u{2003}', '\u{3000}',
    ] {
        assert!(!is_ows(c), "{c:?}");
    }
}

proptest::proptest! {
    #[test]
    fn from_str_never_panics(s in proptest::prelude::any::<String>()) {
        let _ = s.parse::<IpNet>();
    }

    #[test]
    fn xff_never_panics_on_arbitrary_lines(
        lines in proptest::collection::vec(proptest::prelude::any::<String>(), 0..6),
    ) {
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let c = proxied();
        let _ = c.classify(ip("127.0.0.1"), &xff(&refs));
    }

    #[test]
    fn display_parse_round_trips(a in proptest::prelude::any::<u128>(), v4 in proptest::prelude::any::<bool>(), p in 0_u8..=128) {
        let (addr, p) = if v4 {
            (IpAddr::V4(std::net::Ipv4Addr::from(u32::try_from(a >> 96).unwrap_or(0))), p % 33)
        } else {
            (IpAddr::V6(std::net::Ipv6Addr::from(a)), p)
        };
        let n: IpNet = format!("{addr}/{p}").parse().expect("valid");
        let again: IpNet = n.to_string().parse().expect("display parses");
        proptest::prop_assert_eq!(n, again);
        // The network contains the address it was built from.
        proptest::prop_assert!(n.contains(unmap_for_test(addr)));
    }
}

/// A mapped address with a long prefix is looked up by its IPv4 form, like the classifier does.
fn unmap_for_test(addr: IpAddr) -> IpAddr {
    match addr {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(addr, IpAddr::V4),
        v4 @ IpAddr::V4(_) => v4,
    }
}
