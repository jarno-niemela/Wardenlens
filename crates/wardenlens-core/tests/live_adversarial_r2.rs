//! Round 2 adversarial tests for #402 (ADR 0008 sections 1, 7 and 8): the tailnet default, the
//! OWS-only trim, mapped CIDRs unmapped at parse, the 3-digit `PrefixTooLong`, the shared cap sum
//! and the `Send + 'static` port bounds. Expected values come from the ADR text and the rulings.
#![expect(
    clippy::expect_used,
    clippy::field_reassign_with_default,
    reason = "adversarial tests: panics are the failure signal"
)]

use std::net::IpAddr;

use wardenlens_core::live::{
    ClassifierConfig, ClientClass, ClientClassifier, ForwardHeaders, IpNet, LiveLimits,
    LiveLimitsInput, LiveSource, MAX_CAP_SUM, NetParseError, SubSessionControl, check_cap_sum,
};

fn ip(s: &str) -> IpAddr {
    s.parse().expect("test address")
}

fn net(s: &str) -> IpNet {
    s.parse().expect("test network")
}

fn plain(c: &ClientClassifier, a: &str) -> ClientClass {
    c.classify(ip(a), &ForwardHeaders::default())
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

// ----- tailnet default (ruling a) -----

#[test]
fn default_tailnet_v6_prefix_edges_are_exactly_the_48() {
    use ClientClass::{Local, Remote};
    let c = ClientClassifier::new(ClassifierConfig::default());
    for (a, want) in [
        ("fd7a:115c:a1e0::", Remote),
        ("fd7a:115c:a1e0:ffff:ffff:ffff:ffff:ffff", Remote),
        ("fd7a:115c:a1e0:ab12:4843:cd96:6258:b240", Remote),
        ("fd7a:115c:a1df:ffff:ffff:ffff:ffff:ffff", Local),
        ("fd7a:115c:a1e1::", Local),
        ("fc00::1", Local),
        ("fdff:ffff:ffff:ffff:ffff:ffff:ffff:ffff", Local),
        ("fe00::", Remote),
    ] {
        assert_eq!(plain(&c, a), want, "{a}");
    }
}

#[test]
fn a_tailnet_client_behind_a_trusted_proxy_is_remote_by_default() {
    let c = loopback_proxy();
    for entry in [
        "fd7a:115c:a1e0::5",
        "100.101.102.103",
        "::ffff:100.101.102.103",
        "FD7A:115C:A1E0::5",
    ] {
        let lines = [entry];
        assert_eq!(
            c.classify(ip("127.0.0.1"), &xff(&lines)),
            ClientClass::Remote,
            "{entry}"
        );
        assert_eq!(
            c.classify(ip("::1"), &xff(&lines)),
            ClientClass::Remote,
            "{entry} via ::1"
        );
    }
}

#[test]
fn a_trusted_tailnet_peer_without_headers_is_still_remote() {
    // Tailnet is checked before local for the peer's own address too.
    let c = ClientClassifier::new(ClassifierConfig {
        trusted_proxies: vec![net("fd7a:115c:a1e0::/48")],
        ..ClassifierConfig::default()
    });
    assert_eq!(plain(&c, "fd7a:115c:a1e0::9"), ClientClass::Remote);
}

#[test]
fn an_overridden_tailnet_list_replaces_the_default() {
    let c = ClientClassifier::new(ClassifierConfig {
        tailnet_networks: vec![net("fd00:1::/32")],
        ..ClassifierConfig::default()
    });
    assert_eq!(plain(&c, "fd00:1::1"), ClientClass::Remote);
    // The default v6 prefix is no longer tailnet, so the ULA entry makes it Local.
    assert_eq!(plain(&c, "fd7a:115c:a1e0::1"), ClientClass::Local);
}

#[test]
fn a_tailnet_entry_written_mapped_still_wins_over_local() {
    let c = ClientClassifier::new(ClassifierConfig {
        local_networks: vec![net("100.64.0.0/10")],
        tailnet_networks: vec![net("::ffff:100.64.0.0/106")],
        ..ClassifierConfig::default()
    });
    assert_eq!(plain(&c, "100.64.0.1"), ClientClass::Remote);
    assert_eq!(plain(&c, "::ffff:100.127.255.255"), ClientClass::Remote);
}

// ----- mapped CIDRs unmapped at parse -----

#[test]
fn a_mapped_network_equals_its_ipv4_form() {
    for (mapped, v4) in [
        ("::ffff:10.0.0.0/104", "10.0.0.0/8"),
        ("::ffff:10.1.2.3/104", "10.0.0.0/8"),
        ("::FFFF:192.168.1.1/120", "192.168.1.0/24"),
        ("0:0:0:0:0:ffff:c0a8:0101/127", "192.168.1.0/31"),
        ("::ffff:1.2.3.4/96", "0.0.0.0/0"),
        ("::ffff:128.0.0.1/97", "128.0.0.0/1"),
        ("::ffff:127.0.0.1/128", "127.0.0.1/32"),
    ] {
        assert_eq!(net(mapped), net(v4), "{mapped}");
        assert_eq!(net(mapped).prefix(), net(v4).prefix(), "{mapped}");
    }
}

#[test]
fn a_mapped_network_is_bounded_by_the_ipv6_width() {
    assert_eq!(
        "::ffff:1.2.3.4/129".parse::<IpNet>(),
        Err(NetParseError::PrefixTooLong)
    );
    assert_eq!(
        "::ffff:1.2.3.4/999".parse::<IpNet>(),
        Err(NetParseError::PrefixTooLong)
    );
    assert_eq!(
        "::ffff:1.2.3.4/1000".parse::<IpNet>(),
        Err(NetParseError::BadPrefix)
    );
    assert_eq!(
        "::ffff:1.2.3.4/".parse::<IpNet>(),
        Err(NetParseError::BadPrefix)
    );
}

#[test]
fn a_mapped_ipv4_wide_network_contains_ipv4_and_no_ipv6() {
    let n = net("::ffff:198.51.100.0/120");
    assert!(n.contains(ip("198.51.100.255")));
    assert!(!n.contains(ip("198.51.101.0")));
    assert!(!n.contains(ip("::198.51.100.1")));
    assert!(!n.contains(ip("64:ff9b::198.51.100.1")));
}

#[test]
fn a_mapped_trusted_proxy_range_trusts_the_unmapped_peer() {
    let c = ClientClassifier::new(ClassifierConfig {
        trusted_proxies: vec![net("::ffff:127.0.0.0/104")],
        ..ClassifierConfig::default()
    });
    let lines = ["192.168.7.7"];
    assert_eq!(
        c.classify(ip("127.0.0.53"), &xff(&lines)),
        ClientClass::Local
    );
    assert_eq!(
        c.classify(ip("::ffff:127.9.9.9"), &xff(&lines)),
        ClientClass::Local
    );
    // A mapped entry in the chain is skipped as trusted too.
    let chain = ["192.168.7.7", "::ffff:127.0.0.1"];
    assert_eq!(
        c.classify(ip("127.0.0.1"), &xff(&chain)),
        ClientClass::Local
    );
    // But an IPv4-compatible (non-mapped) form is not the same address.
    let compat = ["8.8.8.8", "::127.0.0.1"];
    assert_eq!(
        c.classify(ip("127.0.0.1"), &xff(&compat)),
        ClientClass::Remote
    );
}

#[test]
fn leading_zero_three_digit_prefixes_are_decimal() {
    assert_eq!(net("10.0.0.0/008"), net("10.0.0.0/8"));
    assert_eq!(net("::/064"), net("::/64"));
    assert_eq!(
        "10.0.0.0/033".parse::<IpNet>(),
        Err(NetParseError::PrefixTooLong)
    );
    assert_eq!(
        "10.0.0.0/+8".parse::<IpNet>(),
        Err(NetParseError::BadPrefix)
    );
    assert_eq!(
        "10.0.0.0/\u{0668}".parse::<IpNet>(),
        Err(NetParseError::BadPrefix)
    );
}

// ----- OWS-only trim -----

#[test]
fn ows_only_entries_and_inner_ows_follow_rfc_9110() {
    let c = loopback_proxy();
    let malformed: &[&[&str]] = &[
        &["\t"],
        &[" \t "],
        &["192.168.1.2,\t"],
        &["\u{feff}192.168.1.2"],
        &["192.168.1.2\u{200b}"],
        &["192.168.1.2 \u{a0}"],
    ];
    for lines in malformed {
        assert_eq!(
            c.classify(ip("127.0.0.1"), &xff(lines)),
            ClientClass::Remote,
            "{lines:?}"
        );
    }
    let ok: &[&[&str]] = &[
        &["192.168.1.2\t,\t127.0.0.1"],
        &[" 192.168.1.2 ", "\t127.0.0.1 "],
        &["\t \t192.168.1.2 \t "],
    ];
    for lines in ok {
        assert_eq!(
            c.classify(ip("127.0.0.1"), &xff(lines)),
            ClientClass::Local,
            "{lines:?}"
        );
    }
}

// ----- shared cap sum -----

#[test]
fn cap_sum_of_validated_limits_equals_check_cap_sum() {
    for (s, e, c, d) in [
        (32, 16, 4, 8),
        (64, 24, 8, 32),
        (1, 1, 1, 1),
        (64, 64, 0, 0),
    ] {
        let mut i = LiveLimitsInput::default();
        i.max_streams = s;
        i.max_streams_per_principal = s.min(32);
        i.remote_streams = s.min(8);
        i.remote_streams_per_principal = s.min(4);
        i.event_ws_max_connections = e;
        i.clip_max_concurrent = c.max(1);
        i.clip_max_concurrent_per_principal = 1;
        i.max_downloads = d.max(1);
        i.max_downloads_per_principal = 1;
        let direct = check_cap_sum(s, e, c.max(1), d.max(1));
        match (LiveLimits::new(i), direct) {
            (Ok(l), Ok(sum)) => assert_eq!(l.cap_sum(), sum),
            (Err(a), Err(b)) => assert_eq!(a, b),
            (a, b) => panic!("disagree: {a:?} vs {b:?}"),
        }
    }
    assert_eq!(
        LiveLimits::new(LiveLimitsInput::default())
            .expect("defaults")
            .cap_sum(),
        32 + 16 + 4 + 8
    );
    assert!(check_cap_sum(u32::MAX, u32::MAX, 1, 1).is_err());
    assert_eq!(check_cap_sum(MAX_CAP_SUM, 0, 0, 0), Ok(MAX_CAP_SUM));
}

// ----- Send + 'static port bounds (compile-time) -----

fn needs_send_static<T: Send + 'static>(_: T) {}

#[expect(dead_code, reason = "compile-time check only")]
fn subscription_is_send_and_static<S: LiveSource>(s: S::Subscription) {
    needs_send_static(s);
}

#[expect(dead_code, reason = "compile-time check only")]
fn sub_lease_is_send_and_static<C: SubSessionControl>(l: C::SubLease) {
    needs_send_static(l);
}

#[test]
fn port_bounds_compile() {
    needs_send_static(());
}
