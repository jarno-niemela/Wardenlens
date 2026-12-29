//! Tests of the web keys: TLS, origins, sessions, assets, environment, network lists (#287).

use super::ConfigWarning::{NetworkHostBitsSet, NetworkNeverMatchesIpv4};
use super::net_tests::network_cfg;
use super::*;
use crate::live::{ClassifierConfig, NetParseError};

pub(super) const MINIMAL: &str = r#"
[api]
listen = "127.0.0.1:8080"
[storage]
hot_root = "/srv/wardenlens/hot"
archive_root = "/srv/wardenlens/archive"
[recording]
[database]
path = "/srv/wardenlens/state/index.db"
[secrets]
key_file = "/srv/wardenlens/state/secrets.key"
"#;

const TLS: &str = "tls_cert_file = \"/srv/wardenlens/tls/cert.pem\"\ntls_key_file = \"/srv/wardenlens/tls/key.pem\"\n";

/// `MINIMAL` with `[api]` extended by `lines` (the listen line is replaced when `listen` is set).
pub(super) fn api(listen: &str, lines: &str) -> String {
    MINIMAL.replacen(
        "listen = \"127.0.0.1:8080\"\n",
        &format!("listen = \"{listen}\"\n{lines}\n"),
        1,
    )
}

/// `MINIMAL` followed by a whole extra section.
pub(super) fn plus(section: &str) -> String {
    format!("{MINIMAL}\n{section}\n")
}

pub(super) fn parse(text: &str) -> Result<Config, ConfigError> {
    Config::from_toml_str(text)
}

pub(super) fn err(text: &str) -> ConfigError {
    parse(text).unwrap_err()
}

fn path_err(key: &'static str, reason: PathProblem) -> ConfigError {
    ConfigError::Path { key, reason }
}

fn out_of_range(key: &'static str, min: i64, max: i64) -> ConfigError {
    ConfigError::OutOfRange { key, min, max }
}

#[test]
fn every_new_key_has_the_adr_default() {
    let c = parse(MINIMAL).unwrap();
    assert_eq!(c.tls_files(), None);
    assert!(!c.has_tls());
    assert_eq!(c.allowed_origins(), []);
    assert_eq!(c.hsts_max_age_secs(), 86_400);
    assert_eq!(c.session_idle_secs(), 34_560_000);
    assert_eq!(c.session_absolute_secs(), 0);
    assert!(c.session_limits_unset());
    assert_eq!(c.assets_dir(), None);
    assert_eq!(c.environment(), Environment::Production);
    assert_eq!(c.trusted_proxies(), []);
    assert_eq!(
        c.local_networks(),
        ClassifierConfig::default().local_networks.as_slice()
    );
    assert_eq!(c.warnings(), []);
    assert!(!c.secure_origin());
}

#[test]
fn every_new_key_parses_from_an_explicit_value() {
    let text = format!(
        "{}\n[auth]\nsession_idle_secs = 7200\nsession_absolute_secs = 86400\n\
         [ui]\nassets_dir = \"/usr/local/share/wardenlens/ui\"\n\
         [service]\nenvironment = \"staging\"\n\
         [live]\nlocal_networks = [\"192.0.2.0/24\"]\n",
        api(
            "192.168.1.5:8080",
            &format!(
                "{TLS}allowed_origins = [\"https://nvr.example:8443\"]\nhsts_max_age_secs = 0\n\
                 trusted_proxies = [\"198.51.100.0/24\"]"
            )
        )
    );
    let c = parse(&text).unwrap();
    assert_eq!(
        c.tls_files(),
        Some((
            Path::new("/srv/wardenlens/tls/cert.pem"),
            Path::new("/srv/wardenlens/tls/key.pem")
        ))
    );
    assert_eq!(c.allowed_origins().len(), 1);
    assert_eq!(c.hsts_max_age_secs(), 0);
    assert_eq!(c.session_idle_secs(), 7_200);
    assert_eq!(c.session_absolute_secs(), 86_400);
    assert_eq!(
        c.assets_dir(),
        Some(Path::new("/usr/local/share/wardenlens/ui"))
    );
    assert_eq!(c.environment(), Environment::Staging);
    assert_eq!(c.trusted_proxies().len(), 1);
    assert!(c.trusted_proxies()[0].contains("198.51.100.9".parse().unwrap()));
    assert_eq!(c.local_networks().len(), 1);
    assert!(!c.local_networks()[0].contains("10.0.0.1".parse().unwrap()));
}

#[test]
fn tls_file_keys_are_validated_like_every_other_path() {
    let one = |line: &str| err(&api("127.0.0.1:8080", line));
    let cert = |p: &str| {
        format!("tls_cert_file = \"{p}\"\ntls_key_file = \"/srv/wardenlens/tls/key.pem\"")
    };
    let key = |p: &str| {
        format!("tls_cert_file = \"/srv/wardenlens/tls/cert.pem\"\ntls_key_file = \"{p}\"")
    };
    assert_eq!(
        one(&cert("tls/cert.pem")),
        path_err("api.tls_cert_file", PathProblem::NotAbsolute)
    );
    assert_eq!(
        one(&key("tls/key.pem")),
        path_err("api.tls_key_file", PathProblem::NotAbsolute)
    );
    assert_eq!(
        one(&cert("/srv/../cert.pem")),
        path_err("api.tls_cert_file", PathProblem::DotComponent)
    );
    assert_eq!(
        one(&key("/srv//key.pem")),
        path_err("api.tls_key_file", PathProblem::NotCanonical)
    );
    assert_eq!(
        one("tls_cert_file = 1\ntls_key_file = \"/srv/wardenlens/tls/key.pem\""),
        ConfigError::WrongType {
            key: "api.tls_cert_file"
        }
    );
    assert_eq!(
        one("tls_cert_file = \"/srv/wardenlens/tls/cert.pem\"\ntls_key_file = true"),
        ConfigError::WrongType {
            key: "api.tls_key_file"
        }
    );
}

#[test]
fn tls_files_are_set_together_or_not_at_all() {
    assert_eq!(
        err(&api(
            "127.0.0.1:8080",
            "tls_cert_file = \"/srv/wardenlens/tls/cert.pem\""
        )),
        ConfigError::TlsFilesUnpaired {
            set: "api.tls_cert_file",
            missing: "api.tls_key_file"
        }
    );
    assert_eq!(
        err(&api(
            "127.0.0.1:8080",
            "tls_key_file = \"/srv/wardenlens/tls/key.pem\""
        )),
        ConfigError::TlsFilesUnpaired {
            set: "api.tls_key_file",
            missing: "api.tls_cert_file"
        }
    );
    // A lone file is refused on a non-loopback listener with the pairing error, not the
    // mandatory-TLS one: the observed cause is the unpaired key.
    assert!(matches!(
        err(&api(
            "192.168.1.5:8080",
            "tls_key_file = \"/srv/wardenlens/tls/key.pem\""
        )),
        ConfigError::TlsFilesUnpaired { .. }
    ));
}

/// ADR 0009 section 8.1: one row per listener class. `Ok` rows also have TLS on a wildcard only
/// with an origin, so the TLS rows add one.
#[test]
fn non_loopback_listener_needs_both_tls_files() {
    let rows: &[(&str, &str, bool)] = &[
        // (listen, extra flags, loopback)
        ("127.0.0.1:8080", "", true),
        ("127.255.255.254:8080", "", true),
        ("[::1]:8080", "", true),
        ("[::ffff:127.0.0.1]:8080", "", true),
        ("[::ffff:127.9.9.9]:8080", "", true),
        ("192.168.1.5:8080", "", false),
        ("10.0.0.1:8080", "", false),
        ("172.16.0.1:8080", "", false),
        ("169.254.1.1:8080", "", false),
        ("[fd00::1]:8080", "", false),
        ("[fe80::1]:8080", "", false),
        ("[::ffff:192.168.1.5]:8080", "", false),
        ("100.64.0.1:8080", "allow_cgnat_bind = true", false),
        ("0.0.0.0:8080", "allow_unspecified_bind = true", false),
        ("[::]:8080", "allow_unspecified_bind = true", false),
        (
            "[::ffff:0.0.0.0]:8080",
            "allow_unspecified_bind = true",
            false,
        ),
    ];
    let origin = "allowed_origins = [\"https://nvr.example\"]";
    for (listen, flags, loopback) in rows {
        let plain = parse(&api(listen, flags));
        if *loopback {
            assert!(plain.is_ok(), "{listen}: {plain:?}");
        } else {
            assert_eq!(plain, Err(ConfigError::TlsRequired), "{listen}");
        }
        let tls = parse(&api(listen, &format!("{flags}\n{TLS}{origin}")));
        assert!(tls.is_ok(), "{listen} with tls: {tls:?}");
    }
}

#[test]
fn the_bind_rules_stay_under_the_tls_rule() {
    // A refused bind is reported as the bind problem, not as missing TLS.
    assert!(matches!(
        err(&api("8.8.8.8:80", "")),
        ConfigError::Listen {
            reason: ListenProblem::Bind(BindError::NotLan)
        }
    ));
    assert!(matches!(
        err(&api(
            "0.0.0.0:80",
            &format!("{TLS}allowed_origins = [\"https://nvr.example\"]")
        )),
        ConfigError::Listen {
            reason: ListenProblem::Bind(BindError::UnspecifiedNotAllowed)
        }
    ));
}

#[test]
fn wildcard_tls_listener_needs_an_allowed_origin() {
    let flags = "allow_unspecified_bind = true";
    for listen in ["0.0.0.0:8080", "[::]:8080", "[::ffff:0.0.0.0]:8080"] {
        assert_eq!(
            err(&api(listen, &format!("{flags}\n{TLS}"))),
            ConfigError::WildcardNeedsOrigins,
            "{listen}"
        );
        assert_eq!(
            err(&api(listen, &format!("{flags}\n{TLS}allowed_origins = []"))),
            ConfigError::WildcardNeedsOrigins,
            "{listen} empty list"
        );
        assert!(
            parse(&api(
                listen,
                &format!("{flags}\n{TLS}allowed_origins = [\"https://nvr.example\"]")
            ))
            .is_ok(),
            "{listen}"
        );
    }
    // A specific address derives its own origin, so no entry is needed.
    assert!(parse(&api("192.168.1.5:8080", TLS)).is_ok());
    assert!(parse(&api("127.0.0.1:8080", TLS)).is_ok());
}

/// ADR 0009 section 8.7 as a literal table: (listen, tls, origins) -> `secure_origin`.
#[test]
fn secure_origin_truth_table() {
    let https = "allowed_origins = [\"https://nvr.example\"]";
    let http_only = "allowed_origins = [\"http://localhost:8080\"]";
    let rows: &[(&str, bool, &str, Result<bool, ConfigError>)] = &[
        // non-loopback, TLS (mandatory): yes whatever the origins
        ("192.168.1.5:8080", true, "", Ok(true)),
        ("192.168.1.5:8080", true, https, Ok(true)),
        ("192.168.1.5:8080", true, http_only, Ok(true)),
        // loopback, TLS: yes
        ("127.0.0.1:8080", true, "", Ok(true)),
        ("127.0.0.1:8080", true, http_only, Ok(true)),
        // loopback, plain, behind a TLS proxy (https origin): yes
        ("127.0.0.1:8080", false, https, Ok(true)),
        ("[::1]:8080", false, https, Ok(true)),
        // loopback, plain, direct browser: no
        ("127.0.0.1:8080", false, "", Ok(false)),
        ("127.0.0.1:8080", false, http_only, Ok(false)),
        // non-loopback, plain: refused at load
        ("192.168.1.5:8080", false, "", Err(ConfigError::TlsRequired)),
        (
            "192.168.1.5:8080",
            false,
            https,
            Err(ConfigError::TlsRequired),
        ),
    ];
    for (listen, tls, origins, want) in rows {
        let lines = format!("{}{origins}", if *tls { TLS } else { "" });
        let got = parse(&api(listen, &lines)).map(|c| c.secure_origin());
        assert_eq!(&got, want, "{listen} tls={tls} {origins}");
    }
}

#[test]
fn hsts_max_age_range() {
    let hsts = |v: &str| parse(&api("127.0.0.1:8080", &format!("hsts_max_age_secs = {v}")));
    for (v, want) in [
        ("0", 0),
        ("1", 1),
        ("86400", 86_400),
        ("31536000", 31_536_000),
    ] {
        assert_eq!(hsts(v).unwrap().hsts_max_age_secs(), want, "{v}");
    }
    for v in ["31536001", "-1", "4294967296"] {
        assert_eq!(
            hsts(v),
            Err(out_of_range("api.hsts_max_age_secs", 0, 31_536_000)),
            "{v}"
        );
    }
    assert_eq!(
        hsts("\"1\""),
        Err(ConfigError::WrongType {
            key: "api.hsts_max_age_secs"
        })
    );
}

#[test]
fn session_lifetime_ranges_and_order() {
    let auth = |lines: &str| parse(&plus(&format!("[auth]\n{lines}")));
    for (v, ok) in [
        (599, false),
        (600, true),
        (34_560_000, true),
        (34_560_001, false),
    ] {
        let r = auth(&format!(
            "session_idle_secs = {v}\nsession_absolute_secs = 34560000"
        ));
        assert_eq!(r.is_ok(), ok, "idle {v}: {r:?}");
        if !ok {
            assert_eq!(
                r,
                Err(out_of_range("auth.session_idle_secs", 600, 34_560_000))
            );
        }
    }
    for (v, ok) in [
        (-1, false),
        (0, true),
        (1, false),
        (3_599, false),
        (3_600, true),
        (34_560_000, true),
        (34_560_001, false),
    ] {
        let r = auth(&format!(
            "session_idle_secs = 600\nsession_absolute_secs = {v}"
        ));
        assert_eq!(r.is_ok(), ok, "absolute {v}: {r:?}");
        if !ok {
            assert_eq!(
                r,
                Err(out_of_range(
                    "auth.session_absolute_secs",
                    3_600,
                    34_560_000
                ))
            );
        }
    }
    // idle <= absolute: equal passes, one above fails; defaults take part in the comparison.
    assert!(auth("session_idle_secs = 7200\nsession_absolute_secs = 7200").is_ok());
    assert_eq!(
        auth("session_idle_secs = 7201\nsession_absolute_secs = 7200"),
        Err(ConfigError::SessionIdleAboveAbsolute)
    );
    assert_eq!(
        auth("session_idle_secs = \"1\""),
        Err(ConfigError::WrongType {
            key: "auth.session_idle_secs"
        })
    );
}

/// ADR 0020 section 1: what each combination of set and unset keys means, `(idle, absolute, unset)`.
#[test]
fn session_limits_that_are_not_set_follow_the_ones_that_are() {
    for (lines, want) in [
        ("", (34_560_000, 0, true)),
        // Only the absolute limit: the idle default is capped by it, so the install still starts.
        ("session_absolute_secs = 3600", (3_600, 3_600, false)),
        ("session_absolute_secs = 604800", (604_800, 604_800, false)),
        (
            "session_absolute_secs = 34560000",
            (34_560_000, 34_560_000, false),
        ),
        ("session_absolute_secs = 0", (34_560_000, 0, false)),
        // Only the idle limit: no absolute limit any more.
        ("session_idle_secs = 43200", (43_200, 0, false)),
        ("session_idle_secs = 34560000", (34_560_000, 0, false)),
        // Explicit values keep their meaning, also when they are the former defaults, and with
        // no absolute limit no idle limit is above it.
        (
            "session_idle_secs = 43200\nsession_absolute_secs = 604800",
            (43_200, 604_800, false),
        ),
        (
            "session_idle_secs = 604800\nsession_absolute_secs = 2592000",
            (604_800, 2_592_000, false),
        ),
        (
            "session_idle_secs = 600\nsession_absolute_secs = 0",
            (600, 0, false),
        ),
    ] {
        let c = parse(&plus(&format!("[auth]\n{lines}"))).unwrap();
        let got = (
            c.session_idle_secs(),
            c.session_absolute_secs(),
            c.session_limits_unset(),
        );
        assert_eq!(got, want, "{lines}");
    }
    let bad = parse(&plus("[auth]\nsession_absolute_secs = \"0\""));
    assert_eq!(
        bad,
        Err(ConfigError::WrongType {
            key: "auth.session_absolute_secs"
        })
    );
}

#[test]
fn environment_accepts_exactly_two_values() {
    let env = |v: &str| parse(&plus(&format!("[service]\nenvironment = {v}")));
    assert_eq!(
        env("\"production\"").unwrap().environment(),
        Environment::Production
    );
    assert_eq!(
        env("\"staging\"").unwrap().environment(),
        Environment::Staging
    );
    for bad in [
        "\"Production\"",
        "\"STAGING\"",
        "\"dev\"",
        "\"\"",
        "\"production \"",
        "\"stagin\"",
    ] {
        assert_eq!(env(bad), Err(ConfigError::UnknownEnvironment), "{bad}");
    }
    for bad in ["1", "true", "[\"staging\"]"] {
        assert_eq!(
            env(bad),
            Err(ConfigError::WrongType {
                key: "service.environment"
            }),
            "{bad}"
        );
    }
}

#[test]
fn assets_dir_is_an_absolute_canonical_path_outside_the_data() {
    use ConflictKind::{Nested, Same};
    let assets = |v: &str| parse(&plus(&format!("[ui]\nassets_dir = \"{v}\"")));
    assert!(assets("/work/wardenlens/target/ui/dist").is_ok());
    for (v, reason) in [
        ("ui/dist", PathProblem::NotAbsolute),
        ("", PathProblem::BadLength),
        ("/", PathProblem::Root),
        ("/srv/../ui", PathProblem::DotComponent),
        ("/srv//ui", PathProblem::NotCanonical),
        ("/srv/ui/", PathProblem::NotCanonical),
    ] {
        assert_eq!(assets(v), Err(path_err("ui.assets_dir", reason)), "{v:?}");
    }
    assert_eq!(
        parse(&plus("[ui]\nassets_dir = 1")),
        Err(ConfigError::WrongType {
            key: "ui.assets_dir"
        })
    );
    let conflict = |other, reason| {
        Err(ConfigError::Conflict {
            key: "ui.assets_dir",
            other,
            reason,
        })
    };
    for (v, other, reason) in [
        ("/srv/wardenlens/hot", "storage.hot_root", Same),
        ("/srv/wardenlens/hot/ui", "storage.hot_root", Nested),
        ("/srv/wardenlens/archive", "storage.archive_root", Same),
        ("/srv/wardenlens/archive/ui", "storage.archive_root", Nested),
        ("/srv/wardenlens/state", "database.path", Same),
        ("/srv/wardenlens/state/ui", "database.path", Nested),
    ] {
        assert_eq!(assets(v), conflict(other, reason), "{v}");
    }
    // The secrets directory is its own directory here.
    let text = plus("[ui]\nassets_dir = \"/run/secrets/ui\"")
        .replace("/srv/wardenlens/state/secrets.key", "/run/secrets/key");
    assert_eq!(parse(&text), conflict("secrets.key_file", Nested));
    let text = plus("[ui]\nassets_dir = \"/run/secrets\"")
        .replace("/srv/wardenlens/state/secrets.key", "/run/secrets/key");
    assert_eq!(parse(&text), conflict("secrets.key_file", Same));
    // A sibling whose name merely starts like a root is not inside it.
    assert!(assets("/srv/wardenlens/hotel").is_ok());
    assert!(assets("/srv/wardenlens/state2").is_ok());
}

// --- unknown keys, echo, messages, documentation ---------------------------------------------

#[test]
fn unknown_keys_in_the_new_sections_are_refused() {
    for section in ["auth", "ui", "service", "live"] {
        assert_eq!(
            parse(&plus(&format!("[{section}]\nbogus = 1"))),
            Err(ConfigError::UnknownKey {
                section: match section {
                    "auth" => "auth",
                    "ui" => "ui",
                    "service" => "service",
                    _ => "live",
                }
            }),
            "{section}"
        );
    }
    assert_eq!(
        parse(&api("127.0.0.1:8080", "bogus = 1")),
        Err(ConfigError::UnknownKey { section: "api" })
    );
    // A key of another section is unknown here.
    assert_eq!(
        parse(&plus("[auth]\nassets_dir = \"/x\"")),
        Err(ConfigError::UnknownKey { section: "auth" })
    );
    assert_eq!(
        parse(&plus("[live]\ntrusted_proxies = []")),
        Err(ConfigError::UnknownKey { section: "live" })
    );
    assert_eq!(
        parse(&plus("[ui]\nenvironment = \"staging\"")),
        Err(ConfigError::UnknownKey { section: "ui" })
    );
}

#[test]
fn new_sections_must_be_tables() {
    for section in ["auth", "ui", "service", "live"] {
        let text = format!("{section} = 1\n{MINIMAL}");
        assert!(
            matches!(parse(&text), Err(ConfigError::WrongType { key }) if key == section),
            "{section}"
        );
    }
}

#[test]
fn no_new_error_or_warning_echoes_the_value() {
    let s = "SENTINEL4f9a7c";
    let texts = [
        api(
            "127.0.0.1:8080",
            &format!("allowed_origins = [\"https://{s}/x\"]"),
        ),
        api(
            "127.0.0.1:8080",
            &format!("allowed_origins = [\"ftp://{s}\"]"),
        ),
        api(
            "127.0.0.1:8080",
            &format!("allowed_origins = [\"http://{s}\"]"),
        ),
        api(
            "127.0.0.1:8080",
            &format!("allowed_origins = [\"https://{s}\\u00e9\"]"),
        ),
        api("127.0.0.1:8080", &format!("trusted_proxies = [\"{s}/8\"]")),
        api(
            "127.0.0.1:8080",
            &format!("trusted_proxies = [\"10.0.0.0/{s}\"]"),
        ),
        api(
            "127.0.0.1:8080",
            &format!("tls_cert_file = \"{s}\"\ntls_key_file = \"/k\""),
        ),
        plus(&format!("[service]\nenvironment = \"{s}\"")),
        plus(&format!("[ui]\nassets_dir = \"{s}\"")),
        plus(&format!("[live]\nlocal_networks = [\"{s}\"]")),
        plus(&format!("[auth]\n{s} = 1")),
    ];
    for text in texts {
        let e = err(&text);
        for shown in [e.to_string(), format!("{e:?}")] {
            assert!(
                !shown.contains("SENTINEL") && !shown.contains("4f9a7c"),
                "{shown}"
            );
        }
    }
    for w in [
        NetworkHostBitsSet {
            key: "k.x",
            entry: 1,
        },
        NetworkNeverMatchesIpv4 {
            key: "k.x",
            entry: 1,
        },
    ] {
        assert!(w.to_string().contains("k.x entry 1"), "{w}");
    }
    // A warning names the entry, never its text.
    let c = parse(&network_cfg("api.trusted_proxies", &["10.20.30.40/8"])).unwrap();
    assert!(!c.warnings()[0].to_string().contains("10.20"));
}

#[test]
fn every_new_error_variant_names_its_subject() {
    use OriginProblem::*;
    let samples = [
        (
            ConfigError::Network {
                key: "k.x",
                entry: 4,
                reason: NetParseError::NoPrefix,
            },
            "k.x entry 4",
        ),
        (ConfigError::TooMany { key: "k.x", max: 9 }, "more than 9"),
        (
            ConfigError::Origin {
                entry: 3,
                reason: OriginProblem::Duplicate,
            },
            "entry 3",
        ),
        (ConfigError::UnknownEnvironment, "service.environment"),
        (
            ConfigError::TlsFilesUnpaired {
                set: "k.a",
                missing: "k.b",
            },
            "k.a is set but k.b is not",
        ),
        (ConfigError::TlsRequired, "not loopback"),
        (ConfigError::WildcardNeedsOrigins, "api.allowed_origins"),
        (
            ConfigError::SessionIdleAboveAbsolute,
            "session_absolute_secs",
        ),
    ];
    for (e, needle) in samples {
        assert!(e.to_string().contains(needle), "{e}");
    }
    // Every origin and network reason has its own message.
    let reasons = [
        TooLong,
        NoScheme,
        BadScheme,
        Userinfo,
        PathQueryOrFragment,
        Wildcard,
        NonAsciiHost,
        BadHost,
        BadPort,
        HttpNotLoopback,
        Duplicate,
    ];
    let msgs: std::collections::BTreeSet<String> = reasons
        .iter()
        .map(|&reason| ConfigError::Origin { entry: 1, reason }.to_string())
        .collect();
    assert_eq!(msgs.len(), reasons.len());
    let nets = [
        NetParseError::NoPrefix,
        NetParseError::BadAddress,
        NetParseError::BadPrefix,
        NetParseError::PrefixTooLong,
    ];
    let msgs: std::collections::BTreeSet<String> = nets
        .iter()
        .map(|&reason| {
            ConfigError::Network {
                key: "k",
                entry: 1,
                reason,
            }
            .to_string()
        })
        .collect();
    assert_eq!(msgs.len(), nets.len());
}

#[test]
fn container_config_has_tls_origin_assets_and_environment() {
    let text = include_str!("../../../../docs/config.docker.toml");
    let c = parse(text).unwrap();
    assert!(c.has_tls());
    assert!(c.secure_origin());
    assert_eq!(c.allowed_origins().len(), 1);
    assert_eq!(
        c.assets_dir(),
        Some(Path::new("/usr/local/share/wardenlens/ui"))
    );
    assert_eq!(c.environment(), Environment::Production);
    assert_eq!(c.warnings(), []);
    // It no longer starts without TLS, nor without an origin (ADR 0009 section 8.8).
    let no_tls = text
        .lines()
        .filter(|l| !l.starts_with("tls_"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(parse(&no_tls), Err(ConfigError::TlsRequired));
    let no_origin = text.replace("allowed_origins = [\"https://nvr.example\"]", "");
    assert_eq!(parse(&no_origin), Err(ConfigError::WildcardNeedsOrigins));
}

#[test]
fn example_file_documents_every_key_and_the_documented_values_parse() {
    let text = include_str!("../../../../docs/config.example.toml");
    for key in [
        "tls_cert_file",
        "tls_key_file",
        "allowed_origins",
        "hsts_max_age_secs",
        "trusted_proxies",
        "event_ws_max_connections",
        "event_ws_per_principal",
        "session_idle_secs",
        "session_absolute_secs",
        "assets_dir",
        "environment",
        "local_networks",
        "max_downloads_per_principal",
        "max_transfer_secs",
        "max_media_streams_per_connection",
        "max_concurrent_per_principal",
        "max_span_secs",
        "max_bytes",
        "max_fragments",
        "window_secs",
    ] {
        assert!(text.contains(key), "{key}");
    }
    // Uncommenting the documented key lines gives a valid config that uses every key.
    let active = text
        .lines()
        .map(|l| {
            let bare = l.strip_prefix("# ").unwrap_or(l);
            let is_key = bare.contains(" = ")
                && !bare.starts_with(char::is_uppercase)
                && !bare.contains("Example")
                && !bare.contains("e.g.");
            if is_key { bare } else { l }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let c = parse(&active).unwrap_or_else(|e| panic!("{e}\n{active}"));
    assert!(c.has_tls());
    assert_eq!(c.allowed_origins().len(), 1);
    assert_eq!(c.hsts_max_age_secs(), 86_400);
    assert_eq!(c.session_idle_secs(), 34_560_000);
    assert_eq!(c.session_absolute_secs(), 0);
    assert!(c.assets_dir().is_some());
    assert_eq!(c.trusted_proxies().len(), 1);
    assert_eq!(c.local_networks().len(), 1);
    assert_eq!(c.warnings(), []);
    // The documented limit values are the defaults.
    assert_eq!(c.clip_limits(), ClipLimits::default());
    assert_eq!(c.live_limits().max_transfer_secs(), 3600);
    for line in text
        .lines()
        .filter(|l| l.contains("/srv/") || l.contains("/run/"))
    {
        assert!(line.contains("/srv/wardenlens/"), "{line}");
    }
}

/// ADR 0007 section 9 limits table: `api.event_ws_max_connections` (default 16, 1 to 64) and
/// `api.event_ws_per_principal` (default `min(4, max)`, 1 to 16).
#[test]
fn event_socket_caps_have_the_adr_defaults() {
    let c = parse(MINIMAL).unwrap();
    assert_eq!(c.event_ws_max_connections(), 16);
    assert_eq!(c.event_ws_per_principal(), 4);
}

#[test]
fn event_socket_global_cap_range() {
    let cap = |v: &str| {
        parse(&api(
            "127.0.0.1:8080",
            &format!("event_ws_max_connections = {v}"),
        ))
    };
    for v in [1, 2, 16, 63, 64] {
        assert_eq!(
            cap(&v.to_string()).unwrap().event_ws_max_connections(),
            v,
            "{v}"
        );
    }
    for v in ["0", "65", "-1", "4294967296"] {
        assert_eq!(
            cap(v),
            Err(out_of_range("api.event_ws_max_connections", 1, 64)),
            "{v}"
        );
    }
    assert_eq!(
        cap("\"16\""),
        Err(ConfigError::WrongType {
            key: "api.event_ws_max_connections"
        })
    );
}

#[test]
fn event_socket_per_principal_range() {
    let per = |v: &str| {
        parse(&api(
            "127.0.0.1:8080",
            &format!("event_ws_max_connections = 64\nevent_ws_per_principal = {v}"),
        ))
    };
    for v in [1, 4, 15, 16] {
        assert_eq!(
            per(&v.to_string()).unwrap().event_ws_per_principal(),
            v,
            "{v}"
        );
    }
    for v in ["0", "17", "-1"] {
        assert_eq!(
            per(v),
            Err(out_of_range("api.event_ws_per_principal", 1, 16)),
            "{v}"
        );
    }
}

/// TEST-9: the default per-principal cap is `min(4, max)` for every legal global cap, and the
/// config with only the global cap set loads (it never trips the "above the global cap" rule).
#[test]
fn the_default_per_principal_cap_is_accepted_for_every_global_cap() {
    for max in 1..=64_u32 {
        let c = parse(&api(
            "127.0.0.1:8080",
            &format!("event_ws_max_connections = {max}"),
        ))
        .unwrap_or_else(|e| panic!("max {max}: {e}"));
        assert_eq!(c.event_ws_per_principal(), max.min(4), "max {max}");
        assert_eq!(c.event_ws_max_connections(), max);
    }
}

/// A per-principal cap above the global cap could never be reached: refused at load, not
/// clamped, for every pair around the boundary.
#[test]
fn a_per_principal_cap_above_the_global_cap_is_refused_at_load() {
    for max in 1..=16_u32 {
        for per in 1..=16_u32 {
            let got = parse(&api(
                "127.0.0.1:8080",
                &format!("event_ws_max_connections = {max}\nevent_ws_per_principal = {per}"),
            ));
            if per > max {
                assert_eq!(
                    got,
                    Err(ConfigError::EventWsPerPrincipalAboveMax),
                    "{per}>{max}"
                );
            } else {
                assert_eq!(got.unwrap().event_ws_per_principal(), per, "{per}<={max}");
            }
        }
    }
    // The per-principal key alone above the default global cap of 16 is refused too: 17 is out
    // of its own range, but 5 against a global cap of 4 is the case.
    let got = parse(&api(
        "127.0.0.1:8080",
        "event_ws_max_connections = 4\nevent_ws_per_principal = 5",
    ));
    assert_eq!(got, Err(ConfigError::EventWsPerPrincipalAboveMax));
}

#[test]
fn the_per_principal_cap_alone_is_checked_against_the_default_global_cap() {
    // The global default is 16, so a per-principal 16 is exactly at the cap and accepted.
    let c = parse(&api("127.0.0.1:8080", "event_ws_per_principal = 16")).unwrap();
    assert_eq!(c.event_ws_per_principal(), 16);
    assert_eq!(c.event_ws_max_connections(), 16);
}
