//! Tests of the network list keys and their warnings (#287).

use super::ConfigWarning::{NetworkHostBitsSet, NetworkNeverMatchesIpv4};
use super::web_tests::{api, parse, plus};
use super::*;
use crate::live::NetParseError;

// --- network lists and their warnings --------------------------------------------------------

/// The two keys that hold network lists.
pub(super) fn network_cfg(key: &str, list: &[&str]) -> String {
    let items: Vec<String> = list.iter().map(|s| format!("{s:?}")).collect();
    let line = format!(
        "{} = [{}]",
        key.split('.').nth(1).unwrap_or(""),
        items.join(", ")
    );
    if key.starts_with("api.") {
        api("127.0.0.1:8080", &line)
    } else {
        plus(&format!("[live]\n{line}"))
    }
}

const NET_KEYS: [&str; 2] = ["api.trusted_proxies", "live.local_networks"];

fn key_of(name: &str) -> &'static str {
    if name == "api.trusted_proxies" {
        "api.trusted_proxies"
    } else {
        "live.local_networks"
    }
}

#[test]
fn network_entries_that_say_less_than_they_seem_warn() {
    // (entry, warnings by kind): H = host bits set, M = never matches an IPv4 peer.
    let rows: &[(&str, &str)] = &[
        // IPv4
        ("192.168.1.5/16", "H"),
        ("192.168.0.0/16", ""),
        ("192.168.1.5/32", ""),
        ("192.168.1.5/31", "H"),
        ("192.168.1.4/31", ""),
        ("0.0.0.0/0", ""),
        ("1.2.3.4/0", "H"),
        // IPv6
        ("fd00::1/64", "H"),
        ("fd00::/64", ""),
        ("::1/128", ""),
        ("::1/127", "H"),
        // IPv4-mapped: judged by the IPv4 part; /96 is IPv4 /0 and widens to every IPv4 peer
        ("::ffff:127.0.0.1/96", "H"),
        ("::ffff:127.0.0.1/104", "H"),
        ("::ffff:127.0.0.0/104", ""),
        ("::ffff:127.0.0.1/128", ""),
        ("::ffff:127.0.0.1/127", "H"),
        ("::ffff:0.0.0.0/96", ""),
        // below /96, covering the mapped range: never matches an IPv4 peer
        ("::/0", "M"),
        ("::/1", "M"),
        ("::/80", "M"),
        ("::/81", ""),
        ("::/95", ""),
        ("::/96", ""),
        ("8000::/1", ""),
        ("::ffff:0:0/95", "HM"),
        ("::fffe:0:0/95", "M"),
        ("::ffff:1.2.3.4/95", "HM"),
        ("::ffff:0:0/94", "HM"),
        ("::ffff:0:0/96", ""),
        ("::ffff:0:0/97", ""),
    ];
    for name in NET_KEYS {
        let key = key_of(name);
        for (entry, kinds) in rows {
            let c = parse(&network_cfg(name, &["10.0.0.0/8", entry]))
                .unwrap_or_else(|e| panic!("{entry}: {e}"));
            let mut want = Vec::new();
            if kinds.contains('H') {
                want.push(NetworkHostBitsSet { key, entry: 2 });
            }
            if kinds.contains('M') {
                want.push(NetworkNeverMatchesIpv4 { key, entry: 2 });
            }
            assert_eq!(c.warnings(), want.as_slice(), "{name} {entry}");
        }
    }
}

#[test]
fn host_bits_are_cleared_not_kept_and_the_config_still_loads() {
    let c = parse(&network_cfg("api.trusted_proxies", &["192.168.1.5/16"])).unwrap();
    let [net] = c.trusted_proxies() else {
        panic!("one network")
    };
    assert_eq!(net.to_string(), "192.168.0.0/16");
    assert!(net.contains("192.168.200.1".parse().unwrap()));
    // The mapped form is stored as the IPv4 network it widens to.
    let c = parse(&network_cfg(
        "api.trusted_proxies",
        &["::ffff:127.0.0.1/96"],
    ))
    .unwrap();
    assert_eq!(c.trusted_proxies()[0].to_string(), "0.0.0.0/0");
}

#[test]
fn warnings_accumulate_across_both_keys_in_order() {
    let text = format!(
        "{}\n[live]\nlocal_networks = [\"10.1.1.1/8\", \"::/0\"]\n",
        api("127.0.0.1:8080", "trusted_proxies = [\"10.1.1.1/8\"]")
    );
    let c = parse(&text).unwrap();
    assert_eq!(
        c.warnings(),
        [
            NetworkHostBitsSet {
                key: "api.trusted_proxies",
                entry: 1
            },
            NetworkHostBitsSet {
                key: "live.local_networks",
                entry: 1
            },
            NetworkNeverMatchesIpv4 {
                key: "live.local_networks",
                entry: 2
            },
        ]
    );
}

#[test]
fn network_entries_refuse_each_parse_failure() {
    for name in NET_KEYS {
        let key = key_of(name);
        for (entry, reason) in [
            ("10.0.0.0", NetParseError::NoPrefix),
            ("ten/8", NetParseError::BadAddress),
            ("10.0.0.0/x", NetParseError::BadPrefix),
            ("10.0.0.0/", NetParseError::BadPrefix),
            ("10.0.0.0/33", NetParseError::PrefixTooLong),
            ("::/129", NetParseError::PrefixTooLong),
        ] {
            assert_eq!(
                parse(&network_cfg(name, &["10.0.0.0/8", entry])),
                Err(ConfigError::Network {
                    key,
                    entry: 2,
                    reason
                }),
                "{name} {entry}"
            );
        }
        assert!(parse(&network_cfg(name, &["10.0.0.0/32", "::/128", "::/0"])).is_ok());
    }
}

#[test]
fn network_lists_are_bounded_and_typed() {
    for name in NET_KEYS {
        let key = key_of(name);
        let many: Vec<String> = (0..64).map(|i| format!("10.{i}.0.0/16")).collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        assert!(parse(&network_cfg(name, &refs)).is_ok(), "{name} 64");
        let mut over = refs.clone();
        over.push("10.99.0.0/16");
        assert_eq!(
            parse(&network_cfg(name, &over)),
            Err(ConfigError::TooMany { key, max: 64 }),
            "{name} 65"
        );
        let (section, short) = name.split_once('.').unwrap();
        let wrong = |value: &str| {
            let line = format!("{short} = {value}");
            if section == "api" {
                api("127.0.0.1:8080", &line)
            } else {
                plus(&format!("[live]\n{line}"))
            }
        };
        assert_eq!(
            parse(&wrong("\"10.0.0.0/8\"")),
            Err(ConfigError::WrongType { key })
        );
        assert_eq!(parse(&wrong("[8]")), Err(ConfigError::WrongType { key }));
    }
}

#[test]
fn an_empty_local_networks_list_replaces_the_default() {
    let c = parse(&network_cfg("live.local_networks", &[])).unwrap();
    assert_eq!(c.local_networks(), []);
}
