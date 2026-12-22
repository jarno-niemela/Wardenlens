//! `[mode] max`, `MODE_GATED_KEYS`, `NO_EGRESS_KEYS` and `check_mode` (ADR 0014 sections 5, 6).

use super::gate::first_refusal;
use super::keys::{ROOT, SECTIONS};
use super::*;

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

fn with_mode(body: &str) -> String {
    format!("{MINIMAL}\n[mode]\n{body}\n")
}

/// Every `section.key` the walker accepts, from the walker's own tables.
fn accepted_keys() -> Vec<String> {
    SECTIONS
        .iter()
        .flat_map(|s| s.keys.iter().map(move |k| format!("{}.{k}", s.name)))
        .collect()
}

#[test]
fn absent_mode_section_gives_privacy_ceiling() {
    assert_eq!(parse(MINIMAL).unwrap().mode_ceiling(), Mode::Privacy);
    assert_eq!(
        parse(&with_mode("")).unwrap().mode_ceiling(),
        Mode::Privacy,
        "an empty [mode] is the default too"
    );
}

#[test]
fn each_of_the_four_names_parses() {
    for mode in Mode::ALL {
        let c = parse(&with_mode(&format!("max = \"{}\"", mode.as_str()))).unwrap();
        assert_eq!(c.mode_ceiling(), mode);
    }
}

#[test]
fn unknown_key_in_mode_is_refused_like_other_sections() {
    assert_eq!(
        parse(&with_mode("maximum = \"full\"")).unwrap_err(),
        ConfigError::UnknownKey { section: "mode" }
    );
}

#[test]
fn wrong_type_and_unknown_name_are_typed_and_never_echoed() {
    let wrong_type = ConfigError::WrongType { key: "mode.max" };
    for body in ["max = 3", "max = true", "max = [\"full\"]"] {
        assert_eq!(parse(&with_mode(body)).unwrap_err(), wrong_type, "{body}");
    }
    assert_eq!(
        parse(&format!("mode = 1\n{MINIMAL}")).unwrap_err(),
        ConfigError::WrongType { key: "mode" }
    );
    let unknown = ConfigError::UnknownMode { key: "mode.max" };
    for name in [
        "Privacy",
        "FULL",
        " full",
        "full ",
        "",
        "pr1vacy",
        "maximum",
        "ful\u{6c}\u{200b}",
    ] {
        let err = parse(&with_mode(&format!("max = \"{name}\""))).unwrap_err();
        assert_eq!(err, unknown, "{name:?}");
        let shown = err.to_string();
        for echoed in ["pr1vacy", "maximum", "FULL", "Privacy"] {
            assert!(!shown.contains(echoed), "{shown}");
        }
    }
}

#[test]
fn every_gated_row_is_refused_iff_mode_is_below_it() {
    assert!(MODE_GATED_KEYS.len() >= 2, "the table is not empty");
    for &(row_key, needed) in MODE_GATED_KEYS {
        for mode in Mode::ALL {
            // Only this row is set, so an earlier row cannot mask it.
            let got = first_refusal(MODE_GATED_KEYS, |k| k == row_key, mode);
            if mode < needed {
                assert_eq!(
                    got,
                    Err(ConfigError::NeedsMode {
                        key: row_key,
                        needed,
                        current: mode
                    }),
                    "{row_key} in {mode}"
                );
            } else {
                assert_eq!(got, Ok(()), "{row_key} in {mode}");
            }
        }
    }
}

#[test]
fn a_gated_key_at_its_off_value_is_accepted_in_every_mode() {
    for mode in Mode::ALL {
        assert_eq!(first_refusal(MODE_GATED_KEYS, |_| false, mode), Ok(()));
        assert_eq!(parse(MINIMAL).unwrap().check_mode(mode), Ok(()));
    }
}

#[test]
fn needs_mode_message_names_key_and_modes_only() {
    let err = first_refusal(MODE_GATED_KEYS, |_| true, Mode::Privacy).unwrap_err();
    assert_eq!(
        err.to_string(),
        "api.allow_public_bind needs mode full (current: privacy)"
    );
    let err = ConfigError::NeedsMode {
        key: "api.allow_cgnat_bind",
        needed: Mode::Agents,
        current: Mode::Privacy,
    };
    assert_eq!(
        err.to_string(),
        "api.allow_cgnat_bind needs mode agents (current: privacy)"
    );
}

#[test]
fn every_accepted_key_is_in_exactly_one_list() {
    let keys = accepted_keys();
    assert!(keys.len() > 30, "the enumeration is not empty");
    for key in &keys {
        let gated = MODE_GATED_KEYS.iter().filter(|(k, _)| k == key).count();
        let no_egress = NO_EGRESS_KEYS.iter().filter(|k| *k == key).count();
        assert_eq!(
            gated + no_egress,
            1,
            "{key}: gated {gated}, no-egress {no_egress}"
        );
    }
}

#[test]
fn no_key_is_listed_twice_or_in_both_lists() {
    for (i, key) in NO_EGRESS_KEYS.iter().enumerate() {
        assert!(!NO_EGRESS_KEYS[i + 1..].contains(key), "{key} twice");
        assert!(
            MODE_GATED_KEYS.iter().all(|(k, _)| k != key),
            "{key} in both"
        );
    }
    for (i, (key, _)) in MODE_GATED_KEYS.iter().enumerate() {
        assert!(
            MODE_GATED_KEYS[i + 1..].iter().all(|(k, _)| k != key),
            "{key} twice"
        );
    }
}

#[test]
fn the_walker_accepts_exactly_the_enumerated_keys() {
    // Sections: the root table accepts exactly the enumerated sections.
    let mut names: Vec<&str> = SECTIONS.iter().map(|s| s.name).collect();
    let mut root: Vec<&str> = ROOT.keys.to_vec();
    names.sort_unstable();
    root.sort_unstable();
    assert_eq!(names, root);

    // MINIMAL already sets some keys; replace that line, so the text never carries a duplicate
    // TOML key (which would fail to parse before the walker sees it and pass vacuously).
    let with_key = |section: &str, key: &str| {
        let header = format!("[{section}]\n");
        let set = format!("{key} = []\n");
        let mut out = String::new();
        let mut in_section = false;
        let mut done = false;
        for line in MINIMAL.lines() {
            if line.starts_with('[') {
                in_section = line == header.trim_end();
                if in_section && !done {
                    out.push_str(line);
                    out.push('\n');
                    out.push_str(&set);
                    done = true;
                    continue;
                }
            } else if in_section && line.starts_with(&format!("{key} = ")) {
                continue;
            }
            out.push_str(line);
            out.push('\n');
        }
        if !done {
            out.push('\n');
            out.push_str(&header);
            out.push_str(&set);
        }
        out
    };
    for s in SECTIONS {
        for key in s.keys {
            // An empty array is valid for the list keys and the wrong type for the rest; it
            // must never be "unknown".
            assert_ne!(
                parse(&with_key(s.name, key)).err(),
                Some(ConfigError::UnknownKey { section: s.name }),
                "{}.{key}",
                s.name
            );
        }
        assert_eq!(
            parse(&with_key(s.name, "zz_not_a_key")).unwrap_err(),
            ConfigError::UnknownKey { section: s.name },
            "{}",
            s.name
        );
    }
}

#[test]
fn no_gated_key_is_accepted_by_the_parser_yet() {
    // Tripwire: `Config::gated_value_set` answers `false` for every key. The ticket that makes
    // the parser accept a gated key must read it there; this test then fails and says so.
    let keys = accepted_keys();
    for (key, _) in MODE_GATED_KEYS {
        assert!(
            !keys.contains(&(*key).to_owned()),
            "{key} is now parsed: add the behavioural row and wire gated_value_set"
        );
    }
}

/// Behavioural form of the tripwire: a parsed gated key set to a non-off value is refused below
/// its row. Today no gated key is parsed, so this loop runs over zero keys (it asserts that, so
/// the day it starts running the tripwire above has already told the author to wire the key).
#[test]
fn every_parsed_gated_key_set_non_off_is_refused_below_its_row() {
    let keys = accepted_keys();
    let mut checked = 0;
    for &(key, needed) in MODE_GATED_KEYS {
        if !keys.contains(&key.to_owned()) {
            continue;
        }
        let Some((section, name)) = key.split_once('.') else {
            panic!("{key} is not section.key");
        };
        let text = format!("{MINIMAL}\n[{section}]\n{name} = true\n");
        let config = parse(&text).expect("a boolean non-off value parses");
        for mode in Mode::ALL.into_iter().filter(|m| *m < needed) {
            assert_eq!(
                config.check_mode(mode),
                Err(ConfigError::NeedsMode {
                    key,
                    needed,
                    current: mode
                }),
                "{key} in {mode}: wire gated_value_set"
            );
        }
        checked += 1;
    }
    assert_eq!(checked, 0, "no gated key is parsed yet");
}

#[test]
fn the_four_remote_keys_are_no_egress() {
    for key in [
        "remote.access",
        "remote.proxy_listen",
        "remote.allow_unprivileged_proxy_port",
        "remote.tailscaled_socket",
    ] {
        assert!(NO_EGRESS_KEYS.contains(&key), "{key}");
    }
    assert!(NO_EGRESS_KEYS.contains(&"mode.max"));
    // ADR 0015 section 6 table: the existing ADR 0008 key keeps its role and is no-egress.
    assert!(NO_EGRESS_KEYS.contains(&"live.tailnet_networks"));
}

#[test]
fn gated_rows_are_the_adr_rows() {
    assert!(MODE_GATED_KEYS.contains(&("api.allow_public_bind", Mode::Full)));
    assert!(MODE_GATED_KEYS.contains(&("update.check", Mode::Full)));
    assert!(MODE_GATED_KEYS.contains(&("restream.upstream", Mode::Privacy)));
    assert!(MODE_GATED_KEYS.contains(&("restream.direct", Mode::Privacy)));
    assert!(
        MODE_GATED_KEYS
            .iter()
            .all(|(k, _)| k != &"api.allow_cgnat_bind")
    );
}

#[test]
fn both_documented_configs_carry_a_mode_section_at_privacy() {
    for text in [
        include_str!("../../../../docs/config.example.toml"),
        include_str!("../../../../docs/config.docker.toml"),
    ] {
        assert!(text.lines().any(|l| l == "[mode]"));
        assert_eq!(parse(text).unwrap().mode_ceiling(), Mode::Privacy);
    }
}
