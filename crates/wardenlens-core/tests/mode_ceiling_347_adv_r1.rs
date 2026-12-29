//! Adversarial tests for #347 (`[mode] max`, `MODE_GATED_KEYS`, `NO_EGRESS_KEYS`, `check_mode`),
//! written against the public API only, with literal oracles independent of `config/keys.rs`.

use wardenlens_core::config::{Config, ConfigError, MODE_GATED_KEYS, NO_EGRESS_KEYS};
use wardenlens_core::mode::Mode;

const MINIMAL: &str = r#"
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

fn parse(text: &str) -> Result<Config, ConfigError> {
    Config::from_toml_str(text)
}

/// `MINIMAL` with `key = value` added under `[section]` (header reused when present).
fn with_key(section: &str, key: &str, value: &str) -> String {
    let header = format!("[{section}]\n");
    if MINIMAL.contains(&header) {
        MINIMAL.replacen(&header, &format!("{header}{key} = {value}\n"), 1)
    } else {
        format!("{MINIMAL}\n{header}{key} = {value}\n")
    }
}

/// Sections the parser walks today (literal oracle, not the walker's table).
const PARSED_SECTIONS: &[&str] = &[
    "api",
    "storage",
    "recording",
    "database",
    "secrets",
    "auth",
    "ui",
    "service",
    "live",
    "clip",
    "recap",
    "mode",
    "analysis",
];

/// Keys an ADR table names that no parser accepts yet, each with its row. A key leaves this list
/// in the ticket that makes the parser accept it (`pending_keys_are_not_accepted_by_the_parser`
/// fails until it does). Controller ruling on #347 r2.
const PENDING_KEYS: &[&str] = &[
    // ADR 0015 section 6 table: ADR 0008 key, `NO_EGRESS_KEYS`.
    "live.tailnet_networks",
    // ADR 0015 section 6 table: the four `remote.*` keys, `NO_EGRESS_KEYS`.
    "remote.access",
    "remote.proxy_listen",
    "remote.allow_unprivileged_proxy_port",
    "remote.tailscaled_socket",
    // ADR 0014 section 6: `update.check`, any non-off value needs `full`.
    "update.check",
    // ADR 0014 section 6: restream upstream/direct, `privacy`, class check at load.
    "restream.upstream",
    "restream.direct",
    // ADR 0015 amendment: public bind, `full`.
    "api.allow_public_bind",
];

/// Privacy rows allowed in `MODE_GATED_KEYS` although `check_mode` can never refuse them (no mode
/// is below `privacy`): ADR 0014 section 6 gates them at `privacy`, enforced by the class check
/// at load in every mode; the rows keep the keys from being classed as no-egress.
const PRIVACY_ROW_ALLOWANCE: &[&str] = &["restream.upstream", "restream.direct"];

fn all_listed_keys() -> Vec<&'static str> {
    MODE_GATED_KEYS
        .iter()
        .map(|(k, _)| *k)
        .chain(NO_EGRESS_KEYS.iter().copied())
        .collect()
}

#[test]
fn every_listed_key_is_a_well_formed_section_dot_key() {
    for key in all_listed_keys() {
        let parts: Vec<&str> = key.split('.').collect();
        assert_eq!(parts.len(), 2, "{key}");
        for p in parts {
            assert!(!p.is_empty(), "{key}");
            assert!(
                p.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
                "{key}"
            );
        }
    }
}

#[test]
fn no_gated_row_sits_at_privacy_where_it_could_never_refuse() {
    // Changed in #347 r2 (controller ruling): a Privacy row was an unconditional failure; it is
    // now allowed only for the explicit ADR-cited allowance above. Any other Privacy row fails.
    for &(key, needed) in MODE_GATED_KEYS {
        assert!(
            needed > Mode::Privacy || PRIVACY_ROW_ALLOWANCE.contains(&key),
            "{key} at {needed} is a dead row"
        );
    }
}

#[test]
fn pending_keys_are_not_accepted_by_the_parser() {
    // A pending key the parser now accepts must leave PENDING_KEYS (and get its behavioural row).
    for key in PENDING_KEYS {
        let (section, name) = key.split_once('.').unwrap();
        assert!(
            matches!(
                parse(&with_key(section, name, "false")).err(),
                Some(ConfigError::UnknownKey { .. })
            ),
            "{key} is now accepted: remove it from PENDING_KEYS"
        );
    }
}

#[test]
fn every_pending_key_is_listed_in_one_of_the_two_lists() {
    for key in PENDING_KEYS {
        assert!(all_listed_keys().contains(key), "{key}");
    }
}

#[test]
fn every_listed_key_in_a_parsed_section_is_accepted_by_the_parser() {
    // A stale list entry (a key in a parsed section that the walker refuses as unknown) means
    // the lists and the walker disagree.
    for key in all_listed_keys() {
        let (section, name) = key.split_once('.').unwrap();
        if !PARSED_SECTIONS.contains(&section) || PENDING_KEYS.contains(&key) {
            continue;
        }
        let gated = MODE_GATED_KEYS.iter().any(|(k, _)| *k == key);
        let err = parse(&with_key(section, name, "{ zz = 1 }")).err();
        if gated {
            // No gated key is parsed yet: it must be refused, never ignored.
            assert!(err.is_some(), "{key} silently accepted");
        } else {
            assert_ne!(
                err,
                Some(ConfigError::UnknownKey {
                    section: PARSED_SECTIONS
                        .iter()
                        .copied()
                        .find(|s| *s == section)
                        .unwrap()
                }),
                "{key} listed but refused as unknown"
            );
        }
    }
}

#[test]
fn every_accepted_key_rejects_a_wrong_typed_value_rather_than_ignoring_it() {
    // An inline table is the wrong type for every scalar or list key: a key the walker accepts
    // but nobody reads would be "never refused, silently ignored" (ADR 0014 section 6).
    for key in NO_EGRESS_KEYS {
        let (section, name) = key.split_once('.').unwrap();
        if !PARSED_SECTIONS.contains(&section) {
            continue;
        }
        assert!(
            parse(&with_key(section, name, "{ zz = 1 }")).is_err(),
            "{key} accepted an inline table: read by nobody?"
        );
    }
}

#[test]
fn unparsed_listed_sections_are_refused_at_the_root_today() {
    // `remote.*` and `update.*` are listed but not parsed: a config using them is refused, not
    // silently accepted (fail closed until their ticket lands).
    for key in all_listed_keys() {
        let (section, name) = key.split_once('.').unwrap();
        if PARSED_SECTIONS.contains(&section) {
            continue;
        }
        for value in ["false", "true", "\"x\"", "[]"] {
            assert_eq!(
                parse(&with_key(section, name, value)).unwrap_err(),
                ConfigError::UnknownKey { section: "<root>" },
                "{key} = {value}"
            );
        }
    }
}

#[test]
fn gated_keys_at_any_value_are_refused_at_load_until_parsed() {
    // Fail closed: `api.allow_public_bind = true` in a privacy config must not load.
    for &(key, _) in MODE_GATED_KEYS {
        let (section, name) = key.split_once('.').unwrap();
        for value in ["true", "\"0.0.0.0\"", "1"] {
            assert!(parse(&with_key(section, name, value)).is_err(), "{key}");
        }
    }
}

#[test]
fn unknown_key_in_every_section_keeps_its_section_name() {
    for section in PARSED_SECTIONS {
        assert_eq!(
            parse(&with_key(section, "zz_not_a_key", "1")).unwrap_err(),
            ConfigError::UnknownKey { section },
            "{section}"
        );
    }
    assert_eq!(
        parse(&format!("zz_section = 1\n{MINIMAL}")).unwrap_err(),
        ConfigError::UnknownKey { section: "<root>" }
    );
}

#[test]
fn mode_table_shapes() {
    // Dotted key at the root and an inline table are the same TOML table.
    let dotted = format!("mode.max = \"full\"\n{MINIMAL}");
    assert_eq!(parse(&dotted).unwrap().mode_ceiling(), Mode::Full);
    let inline = format!("mode = {{ max = \"backup\" }}\n{MINIMAL}");
    assert_eq!(parse(&inline).unwrap().mode_ceiling(), Mode::Backup);
    // An array of tables is the wrong type for the section.
    let aot = format!("{MINIMAL}\n[[mode]]\nmax = \"full\"\n");
    assert_eq!(
        parse(&aot).unwrap_err(),
        ConfigError::WrongType { key: "mode" }
    );
    // A nested table under max is the wrong type, not an unknown key.
    assert_eq!(
        parse(&with_key("mode", "max", "{ v = \"full\" }")).unwrap_err(),
        ConfigError::WrongType { key: "mode.max" }
    );
}

#[test]
fn hostile_mode_names_are_refused_and_never_echoed() {
    let marker = "ZZSECRET";
    for name in [
        "full\\u0000",
        "privacy\\r\\n",
        "\\u202efull",
        "ﬁll",
        "Ｆull",
        "full\\t",
        "ZZSECRET",
        "full ZZSECRET",
        "privacy,full",
        "agents|full",
    ] {
        let err = parse(&with_key("mode", "max", &format!("\"{name}\""))).unwrap_err();
        assert_eq!(err, ConfigError::UnknownMode { key: "mode.max" }, "{name}");
        let shown = format!("{err} {err:?}");
        assert!(!shown.contains(marker), "{shown}");
    }
    // A very long name: refused, message bounded.
    let long = "f".repeat(100_000);
    let err = parse(&with_key("mode", "max", &format!("\"{long}\""))).unwrap_err();
    assert!(err.to_string().len() < 200);
}

#[test]
fn unknown_key_in_mode_wins_over_a_bad_max() {
    let text = format!("{MINIMAL}\n[mode]\nmax = \"bogus\"\nextra = 1\n");
    assert_eq!(
        parse(&text).unwrap_err(),
        ConfigError::UnknownKey { section: "mode" }
    );
}

#[test]
fn check_mode_accepts_every_parseable_config_in_every_mode_and_ceiling() {
    for ceiling in Mode::ALL {
        let c = parse(&with_key("mode", "max", &format!("\"{ceiling}\""))).unwrap();
        assert_eq!(c.mode_ceiling(), ceiling);
        for mode in Mode::ALL {
            assert_eq!(c.check_mode(mode), Ok(()), "ceiling {ceiling}, mode {mode}");
        }
    }
}

#[test]
fn needs_mode_message_for_every_row_and_mode_has_exact_form() {
    for &(key, needed) in MODE_GATED_KEYS {
        for current in Mode::ALL {
            let e = ConfigError::NeedsMode {
                key,
                needed,
                current,
            };
            assert_eq!(
                e.to_string(),
                format!("{key} needs mode {needed} (current: {current})")
            );
        }
    }
}

#[test]
fn documented_configs_still_parse_with_each_ceiling() {
    for text in [
        include_str!("../../../docs/config.example.toml"),
        include_str!("../../../docs/config.docker.toml"),
    ] {
        for m in Mode::ALL {
            let edited = text.replace("max = \"privacy\"", &format!("max = \"{m}\""));
            assert_eq!(parse(&edited).unwrap().mode_ceiling(), m);
        }
    }
}
