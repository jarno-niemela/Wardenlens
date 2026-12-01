//! Adversarial tests for the web config keys (#287, PR #428): mandatory TLS, the origin grammar,
//! the network warnings and the path guards, through the public API only.
#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::ip_constant,
    clippy::format_push_string,
    reason = "adversarial tests"
)]

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use wardenlens_core::config::{Config, ConfigError, ConfigWarning, ListenProblem};
use wardenlens_core::live::IpNet;

const TLS: &str = "tls_cert_file = \"/srv/wardenlens/tls/cert.pem\"\n\
                   tls_key_file = \"/srv/wardenlens/tls/key.pem\"\n";

fn cfg(api_lines: &str, rest: &str) -> String {
    format!(
        "[api]\n{api_lines}\n\
         [storage]\nhot_root = \"/srv/wardenlens/hot\"\narchive_root = \"/srv/wardenlens/archive\"\n\
         [database]\npath = \"/srv/wardenlens/state/index.db\"\n\
         [secrets]\nkey_file = \"/srv/wardenlens/state/secrets.key\"\n{rest}"
    )
}

/// Rust's `{:?}` writes `\0` and `\u{..}` escapes, which TOML spells `\u0000` and `\U........`.
fn parse(text: &str) -> Result<Config, ConfigError> {
    let text = text.replace("\\0", "\\u0000");
    let mut out = String::new();
    let mut rest = text.as_str();
    while let Some(i) = rest.find("\\u{") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 3..];
        let end = after.find('}').unwrap();
        out.push_str(&format!("\\U{:0>8}", &after[..end]));
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Config::from_toml_str(&out)
}

// ------------------------------------------------------------- mandatory TLS off loopback

/// Every spelling of a non-loopback listener needs TLS; every loopback spelling does not.
#[test]
fn mandatory_tls_cannot_be_bypassed_by_any_listen_spelling() {
    let flags = "allow_unspecified_bind = true\nallow_cgnat_bind = true\n";
    // (listen, is loopback)
    let rows: &[(&str, bool)] = &[
        ("127.0.0.1:8080", true),
        ("127.255.255.254:8080", true),
        ("[::1]:8080", true),
        ("[0:0:0:0:0:0:0:1]:8080", true),
        ("[::ffff:127.0.0.1]:8080", true),
        ("[::ffff:7f00:1]:8080", true),
        ("[::ffff:7fff:fffe]:8080", true),
        ("0.0.0.0:8080", false),
        ("[::]:8080", false),
        ("[0:0:0:0:0:0:0:0]:8080", false),
        ("[::ffff:0.0.0.0]:8080", false),
        ("[::ffff:0:0]:8080", false),
        ("192.168.1.10:8080", false),
        ("[::ffff:192.168.1.10]:8080", false),
        ("10.0.0.1:8080", false),
        ("172.16.0.1:8080", false),
        ("169.254.1.1:8080", false),
        ("100.64.0.1:8080", false),
        ("[::ffff:100.64.0.1]:8080", false),
        ("[fd00::1]:8080", false),
        ("[fe80::1]:8080", false),
    ];
    for (listen, loopback) in rows {
        let plain = parse(&cfg(&format!("listen = \"{listen}\"\n{flags}"), ""));
        if *loopback {
            assert!(plain.is_ok(), "{listen}: {plain:?}");
            assert!(!plain.unwrap().has_tls());
        } else {
            assert_eq!(plain, Err(ConfigError::TlsRequired), "{listen}");
        }
        // With TLS and an origin each passes (the bind classes are opted into above).
        let tls = parse(&cfg(
            &format!(
                "listen = \"{listen}\"\n{flags}{TLS}allowed_origins = [\"https://nvr.example\"]"
            ),
            "",
        ));
        assert!(tls.is_ok(), "{listen} with tls: {tls:?}");
        assert!(tls.unwrap().secure_origin(), "{listen}");
    }
}

/// Half a TLS pair never satisfies the rule, whichever half; neither does an empty path.
#[test]
fn half_or_empty_tls_pair_is_never_enough_off_loopback() {
    for lines in [
        "tls_cert_file = \"/srv/wardenlens/tls/cert.pem\"",
        "tls_key_file = \"/srv/wardenlens/tls/key.pem\"",
        "tls_cert_file = \"\"\ntls_key_file = \"\"",
        "tls_cert_file = \"/srv/wardenlens/tls/cert.pem\"\ntls_key_file = \"\"",
        "tls_cert_file = false\ntls_key_file = false",
    ] {
        let r = parse(&cfg(
            &format!("listen = \"192.168.1.10:8080\"\n{lines}"),
            "",
        ));
        assert!(r.is_err(), "{lines}: {r:?}");
    }
}

/// A hostname listener is refused as a socket address, never treated as loopback.
#[test]
fn hostname_listeners_are_refused_before_the_tls_rule() {
    for listen in [
        "localhost:8080",
        "ip6-localhost:8080",
        "127.1:8080",
        "0x7f000001:8080",
    ] {
        assert_eq!(
            parse(&cfg(&format!("listen = \"{listen}\""), "")),
            Err(ConfigError::Listen {
                reason: ListenProblem::NotSocketAddr
            }),
            "{listen}"
        );
    }
}

/// The wildcard rule covers every wildcard spelling, including the mapped one.
#[test]
fn every_wildcard_spelling_with_tls_needs_an_origin() {
    for listen in ["0.0.0.0:8080", "[::]:8080", "[::ffff:0.0.0.0]:8080"] {
        let text = cfg(
            &format!("listen = \"{listen}\"\nallow_unspecified_bind = true\n{TLS}"),
            "",
        );
        assert_eq!(
            parse(&text),
            Err(ConfigError::WildcardNeedsOrigins),
            "{listen}"
        );
        let text = cfg(
            &format!(
                "listen = \"{listen}\"\nallow_unspecified_bind = true\n{TLS}allowed_origins = []"
            ),
            "",
        );
        assert_eq!(
            parse(&text),
            Err(ConfigError::WildcardNeedsOrigins),
            "{listen} []"
        );
    }
}

// ------------------------------------------------------------- unknown and misplaced keys

#[test]
fn keys_in_the_wrong_section_are_refused() {
    let base = "listen = \"127.0.0.1:8080\"";
    for (api_extra, rest) in [
        ("local_networks = []", ""),
        ("assets_dir = \"/opt/ui\"", ""),
        ("environment = \"production\"", ""),
        ("session_idle_secs = 600", ""),
        ("", "[live]\ntrusted_proxies = []\n"),
        ("", "[ui]\ntls_cert_file = \"/a/b\"\n"),
        ("", "[service]\nassets_dir = \"/opt/ui\"\n"),
        ("", "[auth]\nhsts_max_age_secs = 0\n"),
        ("", "[tls]\ncert = \"/a/b\"\n"),
        ("", "[ui.extra]\nx = 1\n"),
        ("", "[[live]]\nlocal_networks = []\n"),
        ("", "ui = \"x\"\n"),
    ] {
        let text = cfg(&format!("{base}\n{api_extra}"), rest);
        assert!(parse(&text).is_err(), "{api_extra} {rest}");
    }
}

// ------------------------------------------------------------- network notes, naive oracle

fn naive_v6_contains(net_addr: Ipv6Addr, prefix: u32, peer: Ipv6Addr) -> bool {
    if prefix == 0 {
        return true;
    }
    let shift = 128 - prefix;
    (u128::from(net_addr) >> shift) == (u128::from(peer) >> shift)
}

fn naive_host_bits_v6(a: Ipv6Addr, prefix: u32) -> bool {
    if prefix >= 128 {
        return false;
    }
    let low = if prefix == 0 {
        u128::MAX
    } else {
        u128::MAX >> prefix
    };
    u128::from(a) & low != 0
}

/// For every prefix of a few mapped and plain IPv6 entries: the stored network matches an IPv4
/// peer exactly when the naive IPv6 network contains the peer's mapped form, or the entry warns
/// that it never matches IPv4. A mapped entry never trusts an IPv4 peer that its written IPv6
/// network would not contain (silent widening only with a host-bits warning).
#[test]
fn network_notes_agree_with_a_naive_ipv6_oracle_at_every_prefix() {
    let addrs: [Ipv6Addr; 8] = [
        Ipv4Addr::new(127, 0, 0, 1).to_ipv6_mapped(),
        Ipv4Addr::new(192, 168, 1, 5).to_ipv6_mapped(),
        Ipv4Addr::new(0, 0, 0, 0).to_ipv6_mapped(),
        Ipv4Addr::new(255, 255, 255, 255).to_ipv6_mapped(),
        "::".parse().unwrap(),
        "::fffe:ffff:ffff".parse().unwrap(),
        "::1:ffff:0:0".parse().unwrap(),
        "fd00::1".parse().unwrap(),
    ];
    let peers: [Ipv4Addr; 6] = [
        Ipv4Addr::new(127, 0, 0, 1),
        Ipv4Addr::new(192, 168, 1, 5),
        Ipv4Addr::new(192, 168, 200, 1),
        Ipv4Addr::new(8, 8, 8, 8),
        Ipv4Addr::new(0, 0, 0, 0),
        Ipv4Addr::new(255, 255, 255, 255),
    ];
    for a in addrs {
        for prefix in 0..=128_u32 {
            let text = format!("{a}/{prefix}");
            let (net, notes) = IpNet::parse_noting(&text).unwrap();
            let host_bits = naive_host_bits_v6(a, prefix);
            assert_eq!(notes.host_bits_set, host_bits, "{text} host bits");
            let masked = u128::from(a) & !u128::MAX.checked_shr(prefix).unwrap_or(0);
            let masked = Ipv6Addr::from(masked);
            let mapped_zero = Ipv4Addr::UNSPECIFIED.to_ipv6_mapped();
            let covers = prefix < 96 && naive_v6_contains(masked, prefix, mapped_zero);
            assert_eq!(notes.covers_mapped_range, covers, "{text} covers");
            for peer in peers {
                let naive = naive_v6_contains(masked, prefix, peer.to_ipv6_mapped());
                let got = net.contains(IpAddr::V4(peer));
                if covers {
                    // Warned: never matches IPv4.
                    assert!(!got, "{text} {peer}");
                } else if !host_bits {
                    assert_eq!(got, naive, "{text} {peer}");
                } else {
                    // Host bits warned: the stored net is the masked one.
                    assert_eq!(got, naive, "{text} {peer} masked");
                }
            }
        }
    }
}

/// Every IPv4 prefix boundary: host bits warn exactly when bits below the prefix are set.
#[test]
fn ipv4_host_bit_warning_is_exact_at_every_prefix() {
    for a in [
        Ipv4Addr::new(192, 168, 1, 5),
        Ipv4Addr::new(128, 0, 0, 0),
        Ipv4Addr::new(0, 0, 0, 1),
        Ipv4Addr::new(255, 255, 255, 255),
        Ipv4Addr::new(0, 0, 0, 0),
    ] {
        for prefix in 0..=32_u32 {
            let low = if prefix == 0 {
                u32::MAX
            } else {
                u32::MAX.checked_shr(prefix).unwrap_or(0)
            };
            let want = u32::from(a) & low != 0;
            for text in [
                format!("{a}/{prefix}"),
                format!("{}/{}", a.to_ipv6_mapped(), prefix + 96),
            ] {
                let (_, notes) = IpNet::parse_noting(&text).unwrap();
                assert_eq!(notes.host_bits_set, want, "{text}");
                assert!(!notes.covers_mapped_range, "{text}");
            }
        }
    }
}

/// A prefix with leading zeros means the same network as without them and warns the same.
#[test]
fn zero_padded_prefixes_parse_like_the_plain_ones() {
    for (padded, plain) in [
        ("10.1.0.0/008", "10.1.0.0/8"),
        ("0.0.0.0/00", "0.0.0.0/0"),
        ("::ffff:127.0.0.1/096", "::ffff:127.0.0.1/96"),
        ("::/000", "::/0"),
    ] {
        assert_eq!(
            IpNet::parse_noting(padded).unwrap(),
            IpNet::parse_noting(plain).unwrap(),
            "{padded}"
        );
    }
}

/// A wide list entry that silently trusts more than written must warn through the config too.
#[test]
fn config_warns_for_every_widening_mapped_entry_in_both_keys() {
    for entry in [
        "::ffff:127.0.0.1/96",
        "::ffff:10.1.2.3/100",
        "::ffff:192.168.1.1/120",
    ] {
        let text = cfg(
            &format!("listen = \"127.0.0.1:8080\"\ntrusted_proxies = [\"{entry}\"]"),
            &format!("[live]\nlocal_networks = [\"{entry}\"]\n"),
        );
        let c = parse(&text).unwrap();
        assert_eq!(
            c.warnings(),
            [
                ConfigWarning::NetworkHostBitsSet {
                    key: "api.trusted_proxies",
                    entry: 1
                },
                ConfigWarning::NetworkHostBitsSet {
                    key: "live.local_networks",
                    entry: 1
                },
            ],
            "{entry}"
        );
        for w in c.warnings() {
            let shown = w.to_string();
            assert!(!shown.contains("ffff") && !shown.contains('/'), "{shown}");
        }
    }
}

/// Network entries with odd text are refused, not trimmed or reinterpreted.
#[test]
fn network_entries_with_odd_text_are_refused() {
    for entry in [
        " 10.0.0.0/8",
        "10.0.0.0/8 ",
        "10.0.0.0 /8",
        "10.0.0.0/ 8",
        "10.0.0.0/+8",
        "10.0.0.0/-0",
        "10.0.0.0/8/8",
        "10.0.0.0//8",
        "010.0.0.0/8",
        "10.0.0/8",
        "fe80::1%eth0/64",
        "[::1]/128",
        "::1/1280",
        "10.0.0.0/\u{0661}",
        "10.0.0.0/8\0",
        "",
        "/",
    ] {
        let text = cfg(
            &format!("listen = \"127.0.0.1:8080\"\ntrusted_proxies = [{entry:?}]"),
            "",
        );
        assert!(
            matches!(parse(&text), Err(ConfigError::Network { .. })),
            "{entry:?}: {:?}",
            parse(&text)
        );
    }
}

// ------------------------------------------------------------- origins

#[test]
fn http_origins_are_limited_to_the_three_loopback_hosts() {
    for bad in [
        "http://127.0.0.2",
        "http://127.1",
        "http://0x7f.0.0.1",
        "http://2130706433",
        "http://[::ffff:127.0.0.1]",
        "http://localhost.",
        "http://foo.localhost",
        "http://localhost.nvr.example",
        "http://[::2]",
        "http://192.168.1.10",
    ] {
        let text = cfg(
            &format!("listen = \"127.0.0.1:8080\"\nallowed_origins = [\"{bad}\"]"),
            "",
        );
        assert!(parse(&text).is_err(), "{bad}");
    }
    for good in [
        "http://localhost",
        "HTTP://LOCALHOST:8080",
        "http://127.0.0.1:1",
        "http://[0:0:0:0:0:0:0:1]:65535",
    ] {
        let text = cfg(
            &format!("listen = \"127.0.0.1:8080\"\nallowed_origins = [\"{good}\"]"),
            "",
        );
        let c = parse(&text).unwrap();
        assert!(!c.secure_origin(), "{good}");
    }
}

#[test]
fn origin_entries_with_hidden_parts_are_refused() {
    for bad in [
        "https://nvr.example:",
        "https://nvr.example:0",
        "https://nvr.example:65536",
        "https://nvr.example:+443",
        "https://nvr.example:443 ",
        " https://nvr.example",
        "https://nvr.example.",
        "https://nvr..example",
        "https://.nvr.example",
        "https://nvr.example%2f",
        "https://nvr_example",
        "https://nvr.example\t",
        "https://nvr.example\u{0}",
        "https://[::1",
        "https://[::1]x",
        "https://[::1]:",
        "https://[::1%25eth0]",
        "https://[fe80::1%eth0]",
        "https://[1.2.3.4]",
        "https://[]",
        "https://",
        "https:///",
        "https:nvr.example",
        "https//nvr.example",
        "ws://nvr.example",
        "https://a@nvr.example",
        "https://nvr.example;x",
        "https://nv\u{0435}r.example",
        "https://nvr.example\u{200b}",
        "https://ＮＶＲ.example",
    ] {
        let text = cfg(
            &format!("listen = \"127.0.0.1:8080\"\nallowed_origins = [{bad:?}]"),
            "",
        );
        assert!(
            matches!(parse(&text), Err(ConfigError::Origin { .. })),
            "{bad:?}: {:?}",
            parse(&text)
        );
    }
}

#[test]
fn origin_spellings_of_one_origin_are_duplicates() {
    for (a, b) in [
        ("https://nvr.example", "https://NVR.EXAMPLE:443"),
        ("https://nvr.example:443", "HTTPS://nvr.example:0443"),
        ("https://[::1]", "https://[0:0:0:0:0:0:0:1]:443"),
        ("https://[::ffff:7f00:1]", "https://[::ffff:127.0.0.1]"),
        ("http://localhost", "http://localhost:80"),
    ] {
        let text = cfg(
            &format!("listen = \"127.0.0.1:8080\"\nallowed_origins = [\"{a}\", \"{b}\"]"),
            "",
        );
        assert!(
            matches!(parse(&text), Err(ConfigError::Origin { entry: 2, .. })),
            "{a} {b}"
        );
    }
    // Different ports and schemes are different origins.
    let text = cfg(
        "listen = \"127.0.0.1:8080\"\nallowed_origins = [\"https://localhost\", \"http://localhost:443\", \"https://localhost:80\"]",
        "",
    );
    assert!(parse(&text).is_ok());
}

/// A plain loopback listener whose only https origin was refused can never be secure.
#[test]
fn secure_origin_only_from_https_entries_or_tls() {
    let c = parse(&cfg(
        "listen = \"127.0.0.1:8080\"\nallowed_origins = [\"http://localhost\", \"http://127.0.0.1\", \"http://[::1]\"]",
        "",
    ))
    .unwrap();
    assert!(!c.secure_origin());
    let c = parse(&cfg(
        "listen = \"127.0.0.1:8080\"\nallowed_origins = [\"http://localhost\", \"https://localhost\"]",
        "",
    ))
    .unwrap();
    assert!(c.secure_origin());
    let c = parse(&cfg(&format!("listen = \"127.0.0.1:8080\"\n{TLS}"), "")).unwrap();
    assert!(c.secure_origin());
}

// ------------------------------------------------------------- paths

/// Every path key refuses invisible and control characters and non-canonical forms.
#[test]
fn every_new_path_key_refuses_spoofable_paths() {
    for bad in [
        "/srv/ui\u{202e}",
        "/srv/ui\u{200b}x",
        "/srv/ui\n",
        "/srv/./ui",
        "/srv/ui/.",
        "/srv/ui/..",
        "srv/ui",
        "~/ui",
        "\\srv\\ui",
    ] {
        let ui = parse(&cfg(
            "listen = \"127.0.0.1:8080\"",
            &format!("[ui]\nassets_dir = {bad:?}\n"),
        ));
        assert!(ui.is_err(), "assets_dir {bad:?}");
        let cert = parse(&cfg(
            &format!(
                "listen = \"127.0.0.1:8080\"\ntls_cert_file = {bad:?}\ntls_key_file = \"/srv/k.pem\""
            ),
            "",
        ));
        assert!(cert.is_err(), "cert {bad:?}");
        let key = parse(&cfg(
            &format!(
                "listen = \"127.0.0.1:8080\"\ntls_key_file = {bad:?}\ntls_cert_file = \"/srv/c.pem\""
            ),
            "",
        ));
        assert!(key.is_err(), "key {bad:?}");
    }
}

// ------------------------------------------------------------- ranges and environment

#[test]
fn integer_keys_refuse_floats_strings_and_extremes() {
    for (section, key) in [
        ("api", "hsts_max_age_secs"),
        ("auth", "session_idle_secs"),
        ("auth", "session_absolute_secs"),
    ] {
        for v in [
            "86400.0",
            "\"86400\"",
            "-1",
            "9223372036854775807",
            "-9223372036854775808",
            "true",
            "[]",
            "nan",
            "inf",
        ] {
            let text = if section == "api" {
                cfg(&format!("listen = \"127.0.0.1:8080\"\n{key} = {v}"), "")
            } else {
                cfg(
                    "listen = \"127.0.0.1:8080\"",
                    &format!("[auth]\n{key} = {v}\n"),
                )
            };
            assert!(parse(&text).is_err(), "{key} = {v}");
        }
    }
}

#[test]
fn environment_refuses_near_misses() {
    for v in [
        "Production",
        "PRODUCTION",
        "production ",
        " staging",
        "prod",
        "stage",
        "dev",
        "",
        "staging\u{0}",
        "st\u{0430}ging",
    ] {
        let text = cfg(
            "listen = \"127.0.0.1:8080\"",
            &format!("[service]\nenvironment = {v:?}\n"),
        );
        assert_eq!(parse(&text), Err(ConfigError::UnknownEnvironment), "{v:?}");
    }
}
