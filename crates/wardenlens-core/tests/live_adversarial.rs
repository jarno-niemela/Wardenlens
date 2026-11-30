//! Adversarial tests for the core live ports, limits and client classifier (#402, ADR 0008
//! sections 1 and 4-8). Every expected value is typed from the ADR text, not read from the code.
#![expect(
    clippy::expect_used,
    clippy::field_reassign_with_default,
    clippy::panic,
    clippy::too_many_lines,
    clippy::arithmetic_side_effects,
    reason = "adversarial tests: panics are the failure signal, values are test-bounded"
)]

use std::future::Future;
use std::net::IpAddr;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use proptest::prelude::*;
use wardenlens_core::camera::CameraId;
use wardenlens_core::live::{
    ClassifierConfig, ClientClass, ClientClassifier, ForwardHeaders, IpNet, LimitsError,
    LiveEndReason, LiveError, LiveFragment, LiveInit, LiveItem, LiveLimits, LiveLimitsInput,
    LiveSource, LiveSubscription, MAX_CAP_SUM, MAX_FORWARDED_ENTRIES, Mode, NetParseError, Stream,
    SubSessionControl, SubSessionError, check_cap_sum,
};

fn ip(s: &str) -> IpAddr {
    s.parse().expect("test address")
}

fn net(s: &str) -> IpNet {
    s.parse().expect("test network")
}

fn no_headers() -> ForwardHeaders<'static> {
    ForwardHeaders::default()
}

fn xff<'a>(lines: &'a [&'a str]) -> ForwardHeaders<'a> {
    ForwardHeaders {
        x_forwarded_for: Some(lines),
        ..ForwardHeaders::default()
    }
}

fn loopback_proxy() -> ClientClassifier {
    ClientClassifier::new(ClassifierConfig {
        trusted_proxies: vec![net("127.0.0.0/8"), net("::1/128")],
        ..ClassifierConfig::default()
    })
}

// ---------------------------------------------------------------------------------------------
// Section 8: defaults
// ---------------------------------------------------------------------------------------------

/// ADR 0008 section 8: tailnet peers "are classed as decided by ADR 0015; **the default is
/// `Remote`**". The Tailscale IPv6 ULA prefix (Tailscale's documentation) lies inside
/// `fc00::/7`, so a default classifier with an empty tailnet list classes such a peer `Local`.
#[test]
fn default_classifier_classes_a_tailnet_ipv6_peer_remote() {
    let c = ClientClassifier::new(ClassifierConfig::default());
    assert_eq!(
        c.classify(ip("fd7a:115c:a1e0::1"), &no_headers()),
        ClientClass::Remote,
        "ADR 0008 section 8: the default class of a tailnet peer is Remote"
    );
}

#[test]
fn default_classifier_classes_a_tailnet_ipv4_peer_remote() {
    let c = ClientClassifier::new(ClassifierConfig::default());
    for a in [
        "100.64.0.1",
        "100.100.100.100",
        "100.127.255.254",
        "::ffff:100.64.0.1",
    ] {
        assert_eq!(c.classify(ip(a), &no_headers()), ClientClass::Remote, "{a}");
    }
}

#[test]
fn default_trusted_proxies_is_empty_so_loopback_with_xff_is_remote() {
    let c = ClientClassifier::new(ClassifierConfig::default());
    assert_eq!(
        ClassifierConfig::default().trusted_proxies,
        Vec::<IpNet>::new()
    );
    assert_eq!(
        c.classify(ip("127.0.0.1"), &xff(&["192.168.1.2"])),
        ClientClass::Remote
    );
}

#[test]
fn edge_addresses_outside_every_default_range_are_remote() {
    let c = ClientClassifier::new(ClassifierConfig::default());
    for a in [
        "0.0.0.0",
        "::",
        "255.255.255.255",
        "::127.0.0.1", // IPv4-compatible, not IPv4-mapped
        "64:ff9b::a00:1",
        "2001:db8::1",
        "172.32.0.0",
        "172.15.255.255",
        "169.253.255.255",
        "192.169.0.0",
        "fec0::1",
        "fe00::1",
        "::2",
    ] {
        assert_eq!(c.classify(ip(a), &no_headers()), ClientClass::Remote, "{a}");
    }
    for a in [
        "127.255.255.255",
        "10.255.255.255",
        "172.31.255.255",
        "192.168.255.255",
        "169.254.255.255",
        "fdff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
        "fc00::",
        "febf:ffff::1",
        "::ffff:127.0.0.2",
    ] {
        assert_eq!(c.classify(ip(a), &no_headers()), ClientClass::Local, "{a}");
    }
}

// ---------------------------------------------------------------------------------------------
// Section 8: IPv4-mapped everywhere
// ---------------------------------------------------------------------------------------------

#[test]
fn v4_mapped_peer_is_trusted_by_its_ipv4_form() {
    let c = loopback_proxy();
    assert_eq!(
        c.classify(ip("::ffff:127.0.0.1"), &xff(&["203.0.113.9"])),
        ClientClass::Remote
    );
    assert_eq!(
        c.classify(ip("::ffff:127.0.0.1"), &xff(&["192.168.4.4"])),
        ClientClass::Local
    );
}

/// An operator who writes a trusted proxy in IPv4-mapped form (as a dual-stack socket reports it)
/// gets a list entry that can never match: every address is unmapped before the lookup, and an
/// IPv6 network never contains an IPv4 address. The entry is accepted silently and is dead.
#[test]
fn a_v4_mapped_trusted_proxy_entry_matches_its_peer() {
    let c = ClientClassifier::new(ClassifierConfig {
        trusted_proxies: vec![net("::ffff:127.0.0.1/128")],
        ..ClassifierConfig::default()
    });
    assert_eq!(
        c.classify(ip("::ffff:127.0.0.1"), &xff(&["192.168.4.4"])),
        ClientClass::Local,
        "a mapped trusted-proxy entry is dead: the classifier unmaps the peer but not the list"
    );
}

#[test]
fn a_v4_mapped_local_network_entry_matches_its_peer() {
    let c = ClientClassifier::new(ClassifierConfig {
        local_networks: vec![net("::ffff:198.51.100.0/120")],
        ..ClassifierConfig::default()
    });
    assert_eq!(
        c.classify(ip("::ffff:198.51.100.7"), &no_headers()),
        ClientClass::Local,
        "a mapped local-network entry is dead"
    );
}

// ---------------------------------------------------------------------------------------------
// Section 8: forwarded requests under hostile headers
// ---------------------------------------------------------------------------------------------

#[test]
fn hostile_xff_entries_from_a_trusted_peer_are_remote() {
    let c = loopback_proxy();
    let cases: &[&[&str]] = &[
        &[""],
        &[" "],
        &[","],
        &["192.168.1.2,"],
        &[",192.168.1.2"],
        &["192.168.1.2, , 127.0.0.1"],
        &["192.168.1.2:80"],
        &["[::1]"],
        &["[fe80::1]:443"],
        &["fe80::1%eth0"],
        &["unknown"],
        &["_hidden"],
        &["192.168.1.2;proto=https"],
        &["for=192.168.1.2"],
        &["\"192.168.1.2\""],
        &["192.168.01.2"],
        &["0x7f.0.0.1"],
        &["192.168.1.2\0"],
        &["192.168.1.2 192.168.1.3"],
        &["192.168.1.2", ""],
        &["192.168.1.2", " "],
        &["192.168.1.2\r\n127.0.0.1"],
        &["192.168.1.2/32"],
        &["é"],
        &["192.168.1.\u{0662}"],
        &[],
    ];
    for lines in cases {
        assert_eq!(
            c.classify(ip("127.0.0.1"), &xff(lines)),
            ClientClass::Remote,
            "{lines:?}"
        );
    }
}

/// HTTP optional whitespace is SP and HTAB only (RFC 9110 5.6.3). `str::trim` strips every
/// Unicode `White_Space` character, so a no-break space, an em space, a form feed or a vertical
/// tab around an entry is accepted as a well-formed address instead of making the request
/// `Remote` ("any malformed entry makes the request `Remote`").
#[test]
fn non_ows_whitespace_around_an_xff_entry_is_malformed() {
    let c = loopback_proxy();
    for entry in [
        "\u{a0}192.168.1.2",
        "192.168.1.2\u{2003}",
        "\u{3000}192.168.1.2",
        "\u{0c}192.168.1.2",
        "192.168.1.2\u{0b}",
        "\u{85}192.168.1.2",
        "192.168.1.2\n",
        "\r192.168.1.2",
    ] {
        let lines = [entry];
        assert_eq!(
            c.classify(ip("127.0.0.1"), &xff(&lines)),
            ClientClass::Remote,
            "{entry:?} is not a bare address with OWS"
        );
    }
}

#[test]
fn ows_around_an_xff_entry_is_accepted() {
    let c = loopback_proxy();
    for entry in [
        " 192.168.1.2",
        "192.168.1.2 ",
        "\t192.168.1.2\t",
        "  192.168.1.2  ",
    ] {
        let lines = [entry];
        assert_eq!(
            c.classify(ip("127.0.0.1"), &xff(&lines)),
            ClientClass::Local,
            "{entry:?}"
        );
    }
}

#[test]
fn xff_bound_counts_entries_across_lines() {
    let c = loopback_proxy();
    let at: Vec<String> = (0..MAX_FORWARDED_ENTRIES)
        .map(|_| "192.168.1.2".into())
        .collect();
    let at_refs: Vec<&str> = at.iter().map(String::as_str).collect();
    assert_eq!(
        c.classify(ip("127.0.0.1"), &xff(&at_refs)),
        ClientClass::Local
    );
    let mut over = at_refs.clone();
    over.push("192.168.1.3");
    assert_eq!(
        c.classify(ip("127.0.0.1"), &xff(&over)),
        ClientClass::Remote
    );
    // The same 33 entries in one line.
    let joined = over.join(",");
    let one = [joined.as_str()];
    assert_eq!(c.classify(ip("127.0.0.1"), &xff(&one)), ClientClass::Remote);
}

/// SEC-2: a header of a million entries is refused after the bound, not after parsing them all.
/// Measured as an equal-work comparison would be flaky, so this asserts the cheap observable:
/// a megabyte of junk after the 33rd entry is never reached (the junk would otherwise be parsed
/// as malformed and give the same answer, so only the absence of a hang is checked).
#[test]
fn a_huge_xff_header_does_not_hang() {
    let c = loopback_proxy();
    let big = "192.168.1.2,".repeat(1_000_000);
    let lines = [big.as_str()];
    assert_eq!(
        c.classify(ip("127.0.0.1"), &xff(&lines)),
        ClientClass::Remote
    );
    let many_lines: Vec<&str> = std::iter::repeat_n("10.0.0.1", 200_000).collect();
    assert_eq!(
        c.classify(ip("127.0.0.1"), &xff(&many_lines)),
        ClientClass::Remote
    );
}

#[test]
fn a_spoofed_left_entry_behind_a_trusted_proxy_does_not_win() {
    let c = loopback_proxy();
    // The client prepends a loopback address; the proxy appends the real public peer.
    assert_eq!(
        c.classify(ip("127.0.0.1"), &xff(&["127.0.0.1, 203.0.113.5"])),
        ClientClass::Remote
    );
    assert_eq!(
        c.classify(ip("127.0.0.1"), &xff(&["127.0.0.1", "203.0.113.5"])),
        ClientClass::Remote
    );
    // A mapped spelling of a trusted proxy is skipped like its IPv4 form.
    assert_eq!(
        c.classify(ip("127.0.0.1"), &xff(&["192.168.1.9, ::ffff:127.0.0.1"])),
        ClientClass::Local
    );
}

#[test]
fn every_header_combination_matches_the_adr_rules() {
    // Oracle typed from ADR 0008 section 8 rules (1)-(3).
    let c = loopback_proxy();
    for peer in ["127.0.0.1", "192.168.1.1", "203.0.113.1"] {
        let trusted = peer == "127.0.0.1";
        for fwd in [false, true] {
            for xri in [false, true] {
                for x in [None, Some(&["192.168.7.7"][..]), Some(&["203.0.113.7"][..])] {
                    let h = ForwardHeaders {
                        forwarded: fwd,
                        x_real_ip: xri,
                        x_forwarded_for: x,
                    };
                    let any = fwd || xri || x.is_some();
                    let peer_class = if peer == "203.0.113.1" {
                        ClientClass::Remote
                    } else {
                        ClientClass::Local
                    };
                    let want = if !trusted {
                        if any { ClientClass::Remote } else { peer_class }
                    } else if fwd {
                        ClientClass::Remote
                    } else {
                        match x {
                            None if xri => ClientClass::Remote,
                            None => peer_class,
                            Some(l) if l[0].starts_with("192.168.") => ClientClass::Local,
                            Some(_) => ClientClass::Remote,
                        }
                    };
                    assert_eq!(c.classify(ip(peer), &h), want, "{peer} {h:?}");
                }
            }
        }
    }
}

proptest! {
    /// Never panics on arbitrary header text, and a trusted peer's answer equals a naive oracle
    /// (join lines with ',', split, strip SP/HTAB, parse, bound 32, scan from the right).
    #[test]
    fn xff_classification_matches_a_naive_oracle(
        lines in proptest::collection::vec(
            proptest::collection::vec(
                prop_oneof![
                    Just("127.0.0.1".to_string()),
                    Just("::1".to_string()),
                    Just("::ffff:127.0.0.1".to_string()),
                    Just("192.168.3.3".to_string()),
                    Just("203.0.113.3".to_string()),
                    Just(" 10.1.1.1\t".to_string()),
                    Just(String::new()),
                    "[ -~]{0,12}",
                ],
                0..6,
            ).prop_map(|v| v.join(",")),
            0..8,
        )
    ) {
        let c = loopback_proxy();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let got = c.classify(ip("127.0.0.1"), &xff(&refs));
        let oracle = || -> Option<ClientClass> {
            let joined = refs.join(",");
            let mut entries = Vec::new();
            if refs.is_empty() {
                return None;
            }
            for e in joined.split(',') {
                let e = e.trim_matches(|ch| ch == ' ' || ch == '\t');
                let a: IpAddr = e.parse().ok()?;
                entries.push(a);
            }
            if entries.len() > MAX_FORWARDED_ENTRIES {
                return None;
            }
            let unmap = |a: IpAddr| match a {
                IpAddr::V6(v) => v.to_ipv4_mapped().map_or(a, IpAddr::V4),
                IpAddr::V4(_) => a,
            };
            let trusted = |a: IpAddr| {
                let a = unmap(a);
                a == ip("::1") || matches!(a, IpAddr::V4(v) if v.octets()[0] == 127)
            };
            let client = entries.iter().rev().find(|a| !trusted(**a)).or(entries.first())?;
            let u = unmap(*client);
            let local = match u {
                IpAddr::V4(v) => {
                    let o = v.octets();
                    o[0] == 127 || o[0] == 10 || (o[0] == 192 && o[1] == 168)
                }
                IpAddr::V6(_) => u == ip("::1"),
            };
            Some(if local { ClientClass::Local } else { ClientClass::Remote })
        };
        prop_assert_eq!(got, oracle().unwrap_or(ClientClass::Remote), "{:?}", refs);
    }

    #[test]
    fn classify_never_panics_on_arbitrary_unicode(
        lines in proptest::collection::vec(any::<String>(), 0..4),
        fwd in any::<bool>(),
        xri in any::<bool>(),
        peer in any::<[u8; 16]>(),
    ) {
        let c = loopback_proxy();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let h = ForwardHeaders { forwarded: fwd, x_real_ip: xri, x_forwarded_for: Some(&refs) };
        let _ = c.classify(IpAddr::from(peer), &h);
        let _ = c.classify(IpAddr::from([127, 0, 0, 1]), &h);
    }
}

// ---------------------------------------------------------------------------------------------
// IpNet
// ---------------------------------------------------------------------------------------------

#[test]
fn ipnet_refusals_are_typed_per_cause() {
    let cases: &[(&str, NetParseError)] = &[
        ("10.0.0.0", NetParseError::NoPrefix),
        ("", NetParseError::NoPrefix),
        ("/8", NetParseError::BadAddress),
        ("10.0.0/8", NetParseError::BadAddress),
        (" 10.0.0.0/8", NetParseError::BadAddress),
        ("fe80::1%eth0/64", NetParseError::BadAddress),
        ("[::1]/128", NetParseError::BadAddress),
        ("10.0.0.0/", NetParseError::BadPrefix),
        ("10.0.0.0/ 8", NetParseError::BadPrefix),
        ("10.0.0.0/8 ", NetParseError::BadPrefix),
        ("10.0.0.0/+8", NetParseError::BadPrefix),
        ("10.0.0.0/-0", NetParseError::BadPrefix),
        ("10.0.0.0/8/8", NetParseError::BadPrefix),
        ("10.0.0.0/0x8", NetParseError::BadPrefix),
        ("10.0.0.0/\u{0663}", NetParseError::BadPrefix),
        ("10.0.0.0/1000", NetParseError::BadPrefix),
        ("10.0.0.0/33", NetParseError::PrefixTooLong),
        ("10.0.0.0/099", NetParseError::PrefixTooLong),
        ("::/129", NetParseError::PrefixTooLong),
        ("::/200", NetParseError::PrefixTooLong),
    ];
    for (text, want) in cases {
        assert_eq!(text.parse::<IpNet>(), Err(*want), "{text:?}");
    }
}

/// `BadPrefix` is documented as "not a plain decimal number of at most three digits" and
/// `PrefixTooLong` as "exceeds the address width". `256`..`999` are plain three-digit decimals
/// longer than the address, so they are `PrefixTooLong` (ERR-6: one variant per cause); the code
/// parses them into a `u8` first and reports `BadPrefix`.
#[test]
fn a_three_digit_prefix_above_255_is_prefix_too_long() {
    for text in ["10.0.0.0/256", "::/300", "::/999"] {
        assert_eq!(
            text.parse::<IpNet>(),
            Err(NetParseError::PrefixTooLong),
            "{text:?}"
        );
    }
}

#[test]
fn ipnet_zero_and_full_prefixes() {
    let all4 = net("0.0.0.0/0");
    assert!(all4.contains(ip("255.255.255.255")));
    assert!(all4.contains(ip("0.0.0.0")));
    assert!(!all4.contains(ip("::")));
    let all6 = net("::/0");
    assert!(all6.contains(ip("ffff::ffff")));
    assert!(!all6.contains(ip("1.2.3.4")));
    let host4 = net("192.0.2.1/32");
    assert!(host4.contains(ip("192.0.2.1")));
    assert!(!host4.contains(ip("192.0.2.0")));
    assert!(!host4.contains(ip("192.0.2.2")));
    let host6 = net("2001:db8::1/128");
    assert!(host6.contains(ip("2001:db8::1")));
    assert!(!host6.contains(ip("2001:db8::")));
    // Host bits are cleared, and the cleared network still contains the written address.
    let h = net("192.0.2.77/24");
    assert_eq!(h.to_string(), "192.0.2.0/24");
    assert!(h.contains(ip("192.0.2.77")));
    assert!(h.contains(ip("192.0.2.0")));
    assert!(!h.contains(ip("192.0.3.0")));
}

proptest! {
    #[test]
    fn ipnet_display_round_trips_and_contains_its_address(
        raw in any::<[u8; 16]>(),
        v6 in any::<bool>(),
        p in 0u8..=128,
    ) {
        let (addr, p) = if v6 {
            (IpAddr::from(raw), p)
        } else {
            (IpAddr::from([raw[0], raw[1], raw[2], raw[3]]), p % 33)
        };
        let n: IpNet = format!("{addr}/{p}").parse().expect("valid");
        prop_assert_eq!(n.prefix(), p);
        prop_assert!(n.contains(addr));
        let again: IpNet = n.to_string().parse().expect("display parses");
        prop_assert_eq!(again, n);
    }

    #[test]
    fn ipnet_parse_never_panics(s in any::<String>()) {
        let _ = s.parse::<IpNet>();
    }

    #[test]
    fn ipnet_contains_matches_a_naive_bit_oracle(
        a in any::<u32>(), b in any::<u32>(), p in 0u8..=32,
    ) {
        let n: IpNet = format!("{}/{p}", std::net::Ipv4Addr::from(a)).parse().expect("valid");
        let same = (0..u32::from(p)).all(|i| (a >> (31 - i)) & 1 == (b >> (31 - i)) & 1);
        prop_assert_eq!(n.contains(IpAddr::from(std::net::Ipv4Addr::from(b))), same);
    }
}

// ---------------------------------------------------------------------------------------------
// LiveLimits
// ---------------------------------------------------------------------------------------------

const MIB: u64 = 1024 * 1024;

/// Coherent values that leave each range check isolated (low totals, wide window).
fn roomy() -> LiveLimitsInput {
    LiveLimitsInput {
        window_max_age_secs: 120,
        window_min_ms: 1000,
        source_stall_secs: 3,
        max_streams: 32,
        max_streams_per_principal: 1,
        remote_streams: 16,
        remote_streams_per_principal: 0,
        event_ws_max_connections: 1,
        clip_max_concurrent: 4,
        clip_max_concurrent_per_principal: 1,
        max_downloads: 16,
        max_downloads_per_principal: 1,
        max_media_streams_per_connection: 12,
        max_live_streams_per_connection: Some(1),
        ..LiveLimitsInput::default()
    }
}

#[test]
fn every_ranged_key_boundary_from_the_adr_text() {
    type Set = fn(&mut LiveLimitsInput, u64);
    let rows: Vec<(&str, u64, u64, Set)> = vec![
        ("live.tee_bytes", 18 * MIB, 128 * MIB, |i, v| {
            i.tee_bytes = v;
        }),
        ("live.window_bytes", 18 * MIB, 128 * MIB, |i, v| {
            i.window_bytes = v;
        }),
        ("live.window_max_entries", 256, 65536, |i, v| {
            i.window_max_entries = v.try_into().expect("u32");
        }),
        ("live.window_max_age_secs", 5, 120, |i, v| {
            i.window_max_age_secs = v.try_into().expect("u32");
        }),
        ("live.window_min_ms", 1000, 10000, |i, v| {
            i.window_min_ms = v.try_into().expect("u32");
        }),
        ("live.source_stall_secs", 3, 60, |i, v| {
            i.source_stall_secs = v.try_into().expect("u32");
        }),
        ("live.sub_linger_secs", 5, 600, |i, v| {
            i.sub_linger_secs = v.try_into().expect("u32");
        }),
        ("live.sub_start_secs", 2, 30, |i, v| {
            i.sub_start_secs = v.try_into().expect("u32");
        }),
        ("live.lag_persist_secs", 1, 10, |i, v| {
            i.lag_persist_secs = v.try_into().expect("u32");
        }),
        ("live.join_burst_secs", 2, 30, |i, v| {
            i.join_burst_secs = v.try_into().expect("u32");
        }),
        ("live.write_timeout_secs", 1, 30, |i, v| {
            i.write_timeout_secs = v.try_into().expect("u32");
        }),
        ("live.idle_media_secs", 20, 300, |i, v| {
            i.idle_media_secs = v.try_into().expect("u32");
        }),
        ("api.slot_wait_secs", 1, 60, |i, v| {
            i.slot_wait_secs = v.try_into().expect("u32");
        }),
        ("live.max_streams", 1, 64, |i, v| {
            i.max_streams = v.try_into().expect("u32");
            i.remote_streams = 0;
            i.max_downloads = 1;
        }),
        ("live.max_streams_per_principal", 1, 32, |i, v| {
            i.max_streams_per_principal = v.try_into().expect("u32");
        }),
        ("live.remote_streams", 0, 32, |i, v| {
            i.remote_streams = v.try_into().expect("u32");
        }),
        ("live.remote_streams_per_principal", 0, 16, |i, v| {
            i.remote_streams_per_principal = v.try_into().expect("u32");
        }),
        ("clip.max_concurrent", 1, 8, |i, v| {
            i.clip_max_concurrent = v.try_into().expect("u32");
        }),
        ("clip.max_concurrent_per_principal", 1, 4, |i, v| {
            i.clip_max_concurrent_per_principal = v.try_into().expect("u32");
            i.clip_max_concurrent = 8;
        }),
        ("api.max_downloads", 1, 32, |i, v| {
            i.max_downloads = v.try_into().expect("u32");
            i.max_streams = 16;
        }),
        ("api.max_downloads_per_principal", 1, 16, |i, v| {
            i.max_downloads_per_principal = v.try_into().expect("u32");
        }),
        ("live.max_media_streams_per_connection", 3, 12, |i, v| {
            i.max_media_streams_per_connection = v.try_into().expect("u32");
        }),
    ];
    for (key, min, max, set) in rows {
        for (v, accept) in [
            (min, true),
            (max, true),
            (min.wrapping_sub(1), false),
            (max + 1, false),
        ] {
            if v == u64::MAX {
                continue; // min 0 has no below-min value
            }
            let mut i = roomy();
            set(&mut i, v);
            let got = LiveLimits::new(i);
            if accept {
                assert!(got.is_ok(), "{key}={v}: {got:?}");
            } else {
                let want_max = max;
                assert_eq!(
                    got,
                    Err(LimitsError::OutOfRange {
                        key,
                        value: v,
                        min,
                        max: want_max
                    }),
                    "{key}={v}"
                );
            }
        }
    }
}

#[test]
fn huge_values_are_refused_without_overflow() {
    let mut i = LiveLimitsInput::default();
    i.tee_bytes = u64::MAX;
    assert!(matches!(
        LiveLimits::new(i),
        Err(LimitsError::OutOfRange { .. })
    ));
    let mut i = LiveLimitsInput::default();
    i.window_max_age_secs = u32::MAX;
    assert!(matches!(
        LiveLimits::new(i),
        Err(LimitsError::OutOfRange { .. })
    ));
    let mut i = LiveLimitsInput::default();
    i.max_live_streams_per_connection = Some(u32::MAX);
    assert!(matches!(
        LiveLimits::new(i),
        Err(LimitsError::OutOfRange { .. })
    ));
    assert_eq!(
        check_cap_sum(u32::MAX, u32::MAX, u32::MAX, u32::MAX),
        Err(LimitsError::CapSumTooLarge {
            sum: u32::MAX,
            max: 128
        })
    );
}

#[test]
fn event_bound_refusals_and_boundaries() {
    for (v, ok) in [
        (0, false),
        (1, true),
        (64, true),
        (65, false),
        (u32::MAX, false),
    ] {
        let mut i = roomy();
        i.event_ws_max_connections = v;
        let got = LiveLimits::new(i);
        if ok {
            assert!(got.is_ok(), "{v}: {got:?}");
        } else {
            assert_eq!(got, Err(LimitsError::EventBound { value: v }), "{v}");
        }
    }
}

#[test]
fn cap_sum_boundary_is_128_inclusive() {
    assert_eq!(MAX_CAP_SUM, 128);
    // ADR example: defaults with the largest event bound sum to 108 and are legal.
    let mut i = LiveLimitsInput::default();
    i.event_ws_max_connections = 64;
    let l = LiveLimits::new(i).expect("108 is legal");
    assert_eq!(l.cap_sum(), 108);

    let mut i = LiveLimitsInput::default();
    i.max_streams = 64;
    i.event_ws_max_connections = 32;
    i.clip_max_concurrent = 8;
    i.max_downloads = 24;
    assert_eq!(LiveLimits::new(i).map(|l| l.cap_sum()), Ok(128));
    i.max_downloads = 25;
    assert_eq!(
        LiveLimits::new(i),
        Err(LimitsError::CapSumTooLarge { sum: 129, max: 128 })
    );
    // Every legal maximum together.
    let mut i = LiveLimitsInput::default();
    i.max_streams = 64;
    i.event_ws_max_connections = 64;
    i.clip_max_concurrent = 8;
    i.max_downloads = 32;
    assert_eq!(
        LiveLimits::new(i),
        Err(LimitsError::CapSumTooLarge { sum: 168, max: 128 })
    );
}

#[test]
fn per_principal_above_total_each_refused() {
    let mut i = roomy();
    i.max_streams = 4;
    i.remote_streams = 0;
    i.max_streams_per_principal = 5;
    assert_eq!(
        LiveLimits::new(i),
        Err(LimitsError::AboveTotal {
            key: "live.max_streams_per_principal",
            value: 5,
            total_key: "live.max_streams",
            total: 4
        })
    );
    let mut i = roomy();
    i.remote_streams = 0;
    i.remote_streams_per_principal = 1;
    assert_eq!(
        LiveLimits::new(i),
        Err(LimitsError::AboveTotal {
            key: "live.remote_streams_per_principal",
            value: 1,
            total_key: "live.remote_streams",
            total: 0
        })
    );
    let mut i = roomy();
    i.max_streams = 8;
    i.remote_streams = 9;
    assert_eq!(
        LiveLimits::new(i),
        Err(LimitsError::AboveTotal {
            key: "live.remote_streams",
            value: 9,
            total_key: "live.max_streams",
            total: 8
        })
    );
    let mut i = roomy();
    i.clip_max_concurrent = 1;
    i.clip_max_concurrent_per_principal = 2;
    assert!(matches!(
        LiveLimits::new(i),
        Err(LimitsError::AboveTotal {
            key: "clip.max_concurrent_per_principal",
            ..
        })
    ));
    let mut i = roomy();
    i.max_downloads = 1;
    i.max_downloads_per_principal = 2;
    assert!(matches!(
        LiveLimits::new(i),
        Err(LimitsError::AboveTotal {
            key: "api.max_downloads_per_principal",
            ..
        })
    ));
    // Equal is legal everywhere.
    let mut i = roomy();
    i.max_streams = 16;
    i.max_streams_per_principal = 16;
    i.remote_streams = 16;
    i.remote_streams_per_principal = 16;
    i.clip_max_concurrent = 4;
    i.clip_max_concurrent_per_principal = 4;
    i.max_downloads = 16;
    i.max_downloads_per_principal = 16;
    assert!(LiveLimits::new(i).is_ok());
}

#[test]
fn sub_cap_default_and_explicit_against_every_budget() {
    for budget in 3..=12u32 {
        let mut i = LiveLimitsInput::default();
        i.max_media_streams_per_connection = budget;
        let l = LiveLimits::new(i).expect("default sub-cap fits every budget");
        assert_eq!(l.max_live_streams_per_connection(), (budget - 2).min(10));
        for sub in 0..=11u32 {
            i.max_live_streams_per_connection = Some(sub);
            let got = LiveLimits::new(i);
            if !(1..=10).contains(&sub) {
                assert!(
                    matches!(
                        got,
                        Err(LimitsError::OutOfRange {
                            key: "live.max_live_streams_per_connection",
                            ..
                        })
                    ),
                    "budget {budget} sub {sub}: {got:?}"
                );
            } else if sub > budget - 2 {
                assert_eq!(
                    got,
                    Err(LimitsError::SubCapAboveBudget {
                        sub_cap: sub,
                        budget
                    }),
                    "budget {budget} sub {sub}"
                );
            } else {
                assert_eq!(got.map(|l| l.max_live_streams_per_connection()), Ok(sub));
            }
        }
    }
}

#[test]
fn window_coherence_boundaries() {
    // age*1000 must be strictly above min_ms + 3500.
    let mut i = roomy();
    i.window_max_age_secs = 5;
    i.window_min_ms = 1500;
    assert_eq!(
        LiveLimits::new(i),
        Err(LimitsError::WindowAgeNotAboveMin {
            age_secs: 5,
            min_ms: 1500
        })
    );
    i.window_min_ms = 1499;
    assert!(LiveLimits::new(i).is_ok());
    i.window_max_age_secs = 13;
    i.window_min_ms = 10000;
    assert!(matches!(
        LiveLimits::new(i),
        Err(LimitsError::WindowAgeNotAboveMin { .. })
    ));
    i.window_max_age_secs = 14;
    assert!(LiveLimits::new(i).is_ok());
    // age must be strictly above the stall bound.
    let mut i = roomy();
    i.window_max_age_secs = 60;
    i.source_stall_secs = 60;
    assert_eq!(
        LiveLimits::new(i),
        Err(LimitsError::WindowAgeNotAboveStall {
            age_secs: 60,
            stall_secs: 60
        })
    );
    i.window_max_age_secs = 61;
    assert!(LiveLimits::new(i).is_ok());
}

#[test]
fn every_limits_error_message_names_its_key() {
    let cases = [
        (
            LimitsError::OutOfRange {
                key: "live.tee_bytes",
                value: 1,
                min: 2,
                max: 3,
            },
            "live.tee_bytes",
        ),
        (
            LimitsError::EventBound { value: 0 },
            "api.event_ws_max_connections",
        ),
        (
            LimitsError::AboveTotal {
                key: "a.b",
                value: 2,
                total_key: "c.d",
                total: 1,
            },
            "c.d",
        ),
        (
            LimitsError::SubCapAboveBudget {
                sub_cap: 10,
                budget: 11,
            },
            "live.max_media_streams_per_connection",
        ),
        (
            LimitsError::WindowAgeNotAboveMin {
                age_secs: 5,
                min_ms: 3000,
            },
            "live.window_min_ms",
        ),
        (
            LimitsError::WindowAgeNotAboveStall {
                age_secs: 5,
                stall_secs: 10,
            },
            "live.source_stall_secs",
        ),
        (LimitsError::CapSumTooLarge { sum: 129, max: 128 }, "129"),
    ];
    for (e, needle) in cases {
        assert!(e.to_string().contains(needle), "{e}");
    }
}

proptest! {
    /// Never panics; an accepted value satisfies every ADR rule (oracle written from the ADR).
    #[test]
    fn accepted_limits_satisfy_every_adr_rule(
        tee in 0u64..200 * MIB, win in 0u64..200 * MIB,
        a in 0u32..200, mn in 0u32..12000, st in 0u32..80,
        ms in 0u32..70, msp in 0u32..40, rs in 0u32..40, rsp in 0u32..20,
        ev in 0u32..70, cl in 0u32..10, clp in 0u32..6, dl in 0u32..40, dlp in 0u32..20,
        bud in 0u32..14, sub in proptest::option::of(0u32..12),
    ) {
        let i = LiveLimitsInput {
            tee_bytes: tee, window_bytes: win, window_max_age_secs: a, window_min_ms: mn,
            source_stall_secs: st, max_streams: ms, max_streams_per_principal: msp,
            remote_streams: rs, remote_streams_per_principal: rsp, event_ws_max_connections: ev,
            clip_max_concurrent: cl, clip_max_concurrent_per_principal: clp, max_downloads: dl,
            max_downloads_per_principal: dlp, max_media_streams_per_connection: bud,
            max_live_streams_per_connection: sub, ..LiveLimitsInput::default()
        };
        let legal = (18 * MIB..=128 * MIB).contains(&tee)
            && (18 * MIB..=128 * MIB).contains(&win)
            && (5..=120).contains(&a) && (1000..=10000).contains(&mn) && (3..=60).contains(&st)
            && (1..=64).contains(&ms) && (1..=32).contains(&msp) && (0..=32).contains(&rs)
            && (0..=16).contains(&rsp) && (1..=64).contains(&ev) && (1..=8).contains(&cl)
            && (1..=4).contains(&clp) && (1..=32).contains(&dl) && (1..=16).contains(&dlp)
            && (3..=12).contains(&bud)
            && {
                let s = sub.unwrap_or_else(|| bud.saturating_sub(2).min(10));
                (1..=10).contains(&s) && s + 2 <= bud
            }
            && msp <= ms && rs <= ms && rsp <= rs && clp <= cl && dlp <= dl
            && u64::from(a) * 1000 > u64::from(mn) + 3500 && a > st
            && ms + ev + cl + dl <= 128;
        prop_assert_eq!(LiveLimits::new(i).is_ok(), legal, "{:?}", i);
    }
}

// ---------------------------------------------------------------------------------------------
// Ports
// ---------------------------------------------------------------------------------------------

#[test]
fn end_reason_codes_round_trip_and_nothing_else_decodes() {
    let table = [
        (1u8, LiveEndReason::Restarted, "restarted"),
        (2, LiveEndReason::Lagged, "lagged"),
        (3, LiveEndReason::SourceLost, "source_lost"),
        (4, LiveEndReason::Auth, "auth"),
        (5, LiveEndReason::Shutdown, "shutdown"),
    ];
    for (code, r, s) in table {
        assert_eq!(r.code(), code);
        assert_eq!(LiveEndReason::from_code(code), Some(r));
        assert_eq!(r.as_str(), s);
    }
    for code in (0..=255u8).filter(|c| !(1..=5).contains(c)) {
        assert_eq!(LiveEndReason::from_code(code), None, "{code}");
    }
}

#[test]
fn stream_mode_and_class_strings_follow_the_adr() {
    assert_eq!(Stream::Main.as_str(), "main");
    assert_eq!(Stream::Sub.as_str(), "sub");
    assert_eq!(Mode::default(), Mode::All);
    assert_eq!(Mode::All.as_str(), "all");
    assert_eq!(Mode::Keyframes.as_str(), "keyframes");
    assert_eq!(ClientClass::Local.as_str(), "local");
    assert_eq!(ClientClass::Remote.as_str(), "remote");
}

#[test]
fn every_port_error_variant_has_a_distinct_non_empty_message() {
    let live = [
        LiveError::NoSuchCamera,
        LiveError::NoSuchStream,
        LiveError::CodecUnsupported,
        LiveError::BFramesUnsupported,
        LiveError::SourceUnavailable,
        LiveError::ShuttingDown,
    ];
    let sub = [
        SubSessionError::NotConfigured,
        SubSessionError::Unavailable,
        SubSessionError::ShuttingDown,
    ];
    let mut msgs: Vec<String> = live.iter().map(ToString::to_string).collect();
    let n = msgs.len();
    msgs.sort();
    msgs.dedup();
    assert_eq!(msgs.len(), n);
    let mut msgs: Vec<String> = sub.iter().map(ToString::to_string).collect();
    msgs.sort();
    msgs.dedup();
    assert_eq!(msgs.len(), 3);
}

// A fake adapter in another crate: the ports must be implementable and their futures Send.

struct FakeSub {
    init: LiveInit,
    left: u64,
}

impl LiveSubscription for FakeSub {
    fn init(&self) -> &LiveInit {
        &self.init
    }

    fn next(&mut self) -> impl Future<Output = LiveItem> + Send {
        let item = if self.left == 0 {
            LiveItem::End(LiveEndReason::Lagged)
        } else {
            self.left -= 1;
            LiveItem::Fragment(LiveFragment::new(
                self.left,
                0,
                3000,
                true,
                bytes::Bytes::from_static(b"moofmdat"),
            ))
        };
        std::future::ready(item)
    }
}

struct FakeSource;

impl LiveSource for FakeSource {
    type Subscription = FakeSub;

    fn subscribe(
        &self,
        camera: &CameraId,
        stream: Stream,
        _mode: Mode,
    ) -> impl Future<Output = Result<FakeSub, LiveError>> + Send {
        let r = if stream == Stream::Sub {
            Err(LiveError::NoSuchStream)
        } else if camera.as_str().is_empty() {
            Err(LiveError::NoSuchCamera)
        } else {
            Ok(FakeSub {
                init: LiveInit::new(
                    "video/mp4; codecs=\"avc1.640028\"".into(),
                    bytes::Bytes::from_static(b"ftypmoov"),
                    1920,
                    1080,
                ),
                left: 2,
            })
        };
        std::future::ready(r)
    }
}

struct Lease;

struct FakeControl;

impl SubSessionControl for FakeControl {
    type SubLease = Lease;

    fn acquire(
        &self,
        _camera: &CameraId,
    ) -> impl Future<Output = Result<Lease, SubSessionError>> + Send {
        std::future::ready(Err(SubSessionError::NotConfigured))
    }
}

fn block_on<F: Future>(f: F) -> F::Output {
    let mut f = pin!(f);
    let mut cx = Context::from_waker(Waker::noop());
    match f.as_mut().poll(&mut cx) {
        Poll::Ready(v) => v,
        Poll::Pending => panic!("fake futures are ready"),
    }
}

fn assert_send<T: Send>(_: &T) {}

async fn drain<S: LiveSource>(src: &S, cam: &CameraId) -> Result<Vec<LiveItem>, LiveError> {
    let mut sub = src.subscribe(cam, Stream::Main, Mode::All).await?;
    let mut out = Vec::new();
    loop {
        let item = sub.next().await;
        let end = matches!(item, LiveItem::End(_));
        out.push(item);
        if end {
            return Ok(out);
        }
    }
}

#[test]
fn ports_are_implementable_outside_core_with_send_futures() {
    let cam: CameraId = "cam-a".parse().expect("id");
    let src = FakeSource;
    let fut = src.subscribe(&cam, Stream::Main, Mode::Keyframes);
    assert_send(&fut);
    let sub = block_on(fut).expect("subscribed");
    assert_eq!(sub.init().width, 1920);
    let items = block_on(drain(&src, &cam)).expect("drained");
    assert_eq!(items.len(), 3);
    assert_eq!(items[2], LiveItem::End(LiveEndReason::Lagged));
    assert!(matches!(
        block_on(src.subscribe(&cam, Stream::Sub, Mode::All)),
        Err(LiveError::NoSuchStream)
    ));
    let ctl = FakeControl;
    let f = ctl.acquire(&cam);
    assert_send(&f);
    assert!(matches!(block_on(f), Err(SubSessionError::NotConfigured)));
}
