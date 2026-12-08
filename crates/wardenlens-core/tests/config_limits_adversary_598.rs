//! Adversary tests of #598: the transfer, clip and recap limits in the serve config.
//! Synthetic config only; the paths are never opened.

#![expect(clippy::panic, reason = "test code")]

use wardenlens_core::config::{Config, ConfigError};
use wardenlens_core::live::{ClipLimits, LiveLimits, LiveLimitsInput};

const BASE: &str = "[api]\nlisten = \"127.0.0.1:8080\"\n[storage]\nhot_root = \"/srv/wardenlens/hot\"\n\
archive_root = \"/srv/wardenlens/archive\"\n[recording]\n[database]\npath = \"/srv/wardenlens/state/index.db\"\n\
[secrets]\nkey_file = \"/srv/wardenlens/state/secrets.key\"\n";

/// Builds a config: `api` lines go into `[api]`, the others become their own sections.
fn cfg(api: &[&str], sections: &[(&str, &[&str])]) -> String {
    let mut api_lines = String::new();
    for l in api {
        api_lines.push_str(l);
        api_lines.push('\n');
    }
    let mut text = BASE.replacen("[api]\n", &format!("[api]\n{api_lines}"), 1);
    for (name, lines) in sections {
        text.push('[');
        text.push_str(name);
        text.push_str("]\n");
        for l in *lines {
            text.push_str(l);
            text.push('\n');
        }
    }
    text
}

/// One key: its section, name, and how to set it on a config and on the core input.
struct Key {
    section: &'static str,
    name: &'static str,
    /// The values swept: in the oracle comparison, Config must accept exactly what core accepts.
    sweep: &'static [i64],
}

const KEYS: &[Key] = &[
    Key {
        section: "api",
        name: "max_downloads",
        sweep: &[-1, 0, 1, 2, 31, 32, 33, 64],
    },
    Key {
        section: "api",
        name: "max_downloads_per_principal",
        sweep: &[-1, 0, 1, 2, 15, 16, 17, 32],
    },
    Key {
        section: "api",
        name: "max_transfer_secs",
        sweep: &[0, 1, 59, 60, 61, 3599, 3600, 3601, 7200, 86_400],
    },
    Key {
        section: "clip",
        name: "max_concurrent",
        sweep: &[-1, 0, 1, 2, 7, 8, 9],
    },
    Key {
        section: "clip",
        name: "max_concurrent_per_principal",
        sweep: &[-1, 0, 1, 2, 3, 4, 5],
    },
    Key {
        section: "clip",
        name: "max_span_secs",
        sweep: &[0, 9, 10, 11, 899, 900, 901],
    },
    Key {
        section: "clip",
        name: "max_bytes",
        sweep: &[
            0,
            16 * 1024 * 1024 - 1,
            16 * 1024 * 1024,
            2048 * 1024 * 1024,
            2048 * 1024 * 1024 + 1,
            4_294_967_296,
            4_294_967_296 + 16 * 1024 * 1024,
        ],
    },
    Key {
        section: "clip",
        name: "max_fragments",
        sweep: &[0, 999, 1000, 1001, 99_999, 100_000, 100_001],
    },
    Key {
        section: "recap",
        name: "max_secs",
        sweep: &[0, 4, 5, 6, 119, 120, 121],
    },
    Key {
        section: "recap",
        name: "window_secs",
        sweep: &[0, 59, 60, 61, 3599, 3600, 3601],
    },
    Key {
        section: "live",
        name: "max_media_streams_per_connection",
        sweep: &[0, 1, 2, 3, 4, 11, 12, 13, 16],
    },
];

/// The config with just this key set (per-principal keys get a total of the maximum so only their
/// own range decides).
fn with_key(k: &Key, v: i64) -> String {
    let line = format!("{} = {v}", k.name);
    match (k.section, k.name) {
        ("api", "max_downloads_per_principal") => cfg(&["max_downloads = 32", line.as_str()], &[]),
        ("api", "max_downloads") => cfg(&["max_downloads_per_principal = 1", line.as_str()], &[]),
        ("api", _) => cfg(&[line.as_str()], &[]),
        ("clip", "max_concurrent_per_principal") => {
            cfg(&[], &[("clip", &["max_concurrent = 8", line.as_str()])])
        }
        ("clip", "max_concurrent") => cfg(
            &[],
            &[("clip", &["max_concurrent_per_principal = 1", line.as_str()])],
        ),
        (s, _) => cfg(&[], &[(s, &[line.as_str()])]),
    }
}

/// What the core types say about this value, independently of the loader.
fn core_accepts(k: &Key, value: i64) -> bool {
    let Ok(u) = u32::try_from(value) else {
        return false;
    };
    let base = LiveLimitsInput::default();
    let live = |input: LiveLimitsInput| LiveLimits::new(input).is_ok();
    let clip = ClipLimits::default();
    match k.name {
        "max_downloads" => live(LiveLimitsInput {
            max_downloads: u,
            max_downloads_per_principal: 1,
            ..base
        }),
        "max_downloads_per_principal" => live(LiveLimitsInput {
            max_downloads: 32,
            max_downloads_per_principal: u,
            ..base
        }),
        "max_transfer_secs" => live(LiveLimitsInput {
            max_transfer_secs: u,
            ..base
        }),
        "max_concurrent" => live(LiveLimitsInput {
            clip_max_concurrent: u,
            clip_max_concurrent_per_principal: 1,
            ..base
        }),
        "max_concurrent_per_principal" => live(LiveLimitsInput {
            clip_max_concurrent: 8,
            clip_max_concurrent_per_principal: u,
            ..base
        }),
        "max_media_streams_per_connection" => live(LiveLimitsInput {
            max_media_streams_per_connection: u,
            ..base
        }),
        "max_span_secs" => ClipLimits::new(u, clip.max_bytes(), clip.max_fragments()).is_ok(),
        "max_bytes" => {
            ClipLimits::new(clip.max_span_secs(), u64::from(u), clip.max_fragments()).is_ok()
        }
        "max_fragments" => ClipLimits::new(clip.max_span_secs(), clip.max_bytes(), u).is_ok(),
        "max_secs" => clip.with_recap(u, clip.recap_window_secs()).is_ok(),
        "window_secs" => clip.with_recap(clip.recap_max_secs(), u).is_ok(),
        other => panic!("no oracle for {other}"),
    }
}

/// The loader's duplicated range literals agree with the core types' own: for every key and swept
/// value, the config loads exactly when the core type accepts the value.
#[test]
fn loader_ranges_agree_with_the_core_types_for_every_key() {
    for k in KEYS {
        for &v in k.sweep {
            let loaded = Config::from_toml_str(&with_key(k, v));
            assert_eq!(
                loaded.is_ok(),
                core_accepts(k, v),
                "{}.{} = {v}: loader {loaded:?}",
                k.section,
                k.name
            );
        }
    }
}

/// SEC-6: a refusal never carries the rejected value, whatever the key or the value.
#[test]
fn no_refusal_echoes_the_rejected_value() {
    for k in KEYS {
        for v in [98_765_432_109_i64, -98_765_432_109, 987_654] {
            let text = with_key(k, v);
            let Err(e) = Config::from_toml_str(&text) else {
                // 987654 is legal for clip.max_bytes? No (below 16 MiB); every value here is out.
                panic!("{}.{} = {v} loaded", k.section, k.name);
            };
            let shown = format!("{e} {e:?}");
            assert!(
                !shown.contains("987654"),
                "{}.{}: {shown}",
                k.section,
                k.name
            );
            assert!(
                shown.contains(&format!("{}.{}", k.section, k.name)),
                "{}.{} not named: {shown}",
                k.section,
                k.name
            );
        }
    }
}

/// SEC-6 for the relations: neither value appears in the message.
#[test]
fn a_relation_refusal_names_both_keys_and_no_value() {
    for (text, key, total) in [
        (
            cfg(
                &["max_downloads = 13", "max_downloads_per_principal = 14"],
                &[],
            ),
            "api.max_downloads_per_principal",
            "api.max_downloads",
        ),
        (
            cfg(
                &[],
                &[(
                    "clip",
                    &["max_concurrent = 3", "max_concurrent_per_principal = 4"],
                )],
            ),
            "clip.max_concurrent_per_principal",
            "clip.max_concurrent",
        ),
    ] {
        let e = Config::from_toml_str(&text).unwrap_err();
        let shown = format!("{e} {e:?}");
        assert!(shown.contains(key) && shown.contains(total), "{shown}");
        for digits in ["13", "14", " 3", " 4"] {
            assert!(!e.to_string().contains(digits), "{digits} in {e}");
        }
    }
}

/// Every non-integer form of every key is a type error naming the key (never a silent default).
#[test]
fn every_non_integer_form_is_a_type_error_naming_the_key() {
    let forms = [
        "1.0",
        "3600.0",
        "true",
        "\"8\"",
        "[8]",
        "{ v = 8 }",
        "1979-05-27",
        "07:32:00",
        "nan",
        "inf",
    ];
    for k in KEYS {
        for f in forms {
            let text = match k.section {
                "api" => cfg(&[&format!("{} = {f}", k.name)], &[]),
                s => cfg(&[], &[(s, &[&format!("{} = {f}", k.name)])]),
            };
            let e = Config::from_toml_str(&text).unwrap_err();
            let dotted = format!("{}.{}", k.section, k.name);
            assert!(
                matches!(e, ConfigError::WrongType { key } if key == dotted),
                "{dotted} = {f}: {e:?}"
            );
        }
    }
}

/// The new sections must be tables; any other form is refused, never treated as empty.
#[test]
fn the_new_sections_in_any_other_form_are_refused() {
    for section in ["clip", "recap"] {
        for form in [
            format!("{section} = 5\n"),
            format!("{section} = \"x\"\n"),
            format!("{section} = []\n"),
            format!("[[{section}]]\nmax_secs = 30\n"),
        ] {
            let text = format!("{form}{BASE}");
            assert!(
                Config::from_toml_str(&text).is_err(),
                "{section}: {form:?} loaded"
            );
        }
        // An empty table is the defaults.
        let c = Config::from_toml_str(&cfg(&[], &[(section, &[])])).unwrap();
        assert_eq!(c.clip_limits(), ClipLimits::default());
    }
}

/// Unknown keys in the new sections are refused, including near misses and keys of other sections.
#[test]
fn unknown_and_misplaced_keys_are_refused() {
    let cases: &[(&str, &str)] = &[
        ("clip", "max_secs = 30"),
        ("clip", "window_secs = 600"),
        ("clip", "max_concurrent_per_principle = 1"),
        ("clip", "Max_bytes = 16777216"),
        ("clip", "max_downloads = 8"),
        ("recap", "max_span_secs = 300"),
        ("recap", "max_concurrent = 4"),
        ("recap", "max_secs_ = 30"),
        ("live", "max_live_streams_per_connection = 1"),
        ("live", "max_transfer_secs = 60"),
        ("live", "max_downloads = 8"),
    ];
    for (section, line) in cases {
        let r = Config::from_toml_str(&cfg(&[], &[(section, &[line])]));
        assert!(
            matches!(r, Err(ConfigError::UnknownKey { .. })),
            "[{section}] {line}: {r:?}"
        );
    }
    for line in [
        "max_span_secs = 300",
        "max_concurrent = 4",
        "max_secs = 30",
        "max_media_streams_per_connection = 3",
    ] {
        let r = Config::from_toml_str(&cfg(&[line], &[]));
        assert!(
            matches!(r, Err(ConfigError::UnknownKey { .. })),
            "[api] {line}: {r:?}"
        );
    }
}

/// The dotted and inline-table spellings TOML allows set the same keys as the `[section]` form.
#[test]
fn dotted_and_inline_spellings_reach_the_same_keys() {
    let dotted = format!(
        "clip.max_span_secs = 60\nrecap.max_secs = 12\nlive.max_media_streams_per_connection = 4\n{BASE}"
    );
    let inline = format!(
        "clip = {{ max_span_secs = 60 }}\nrecap = {{ max_secs = 12 }}\nlive = {{ max_media_streams_per_connection = 4 }}\n{BASE}"
    );
    for text in [dotted, inline] {
        let c = Config::from_toml_str(&text).unwrap_or_else(|e| panic!("{text}: {e}"));
        assert_eq!(c.clip_limits().max_span_secs(), 60);
        assert_eq!(c.clip_limits().recap_max_secs(), 12);
        assert_eq!(c.live_limits().max_media_streams_per_connection(), 4);
        assert_eq!(c.live_limits().max_live_streams_per_connection(), 2);
    }
}

/// Every legal budget leaves at least one live stream and two other media places, and the
/// derived live sub-cap never exceeds the budget minus two (ADR 0008 section 7 table).
#[test]
fn every_legal_budget_derives_a_legal_live_sub_cap() {
    for n in 3..=12_u32 {
        let c = Config::from_toml_str(&cfg(
            &[],
            &[(
                "live",
                &[&format!("max_media_streams_per_connection = {n}")],
            )],
        ))
        .unwrap();
        let l = c.live_limits();
        assert_eq!(l.max_media_streams_per_connection(), n);
        assert_eq!(l.max_live_streams_per_connection(), (n - 2).min(10), "{n}");
    }
}

/// Setting only a per-principal key below its default total keeps the default total; setting it
/// above the default total (without raising the total) is refused, never silently raised.
#[test]
fn a_per_principal_key_alone_never_raises_its_total() {
    let c = Config::from_toml_str(&cfg(&["max_downloads_per_principal = 8"], &[])).unwrap();
    assert_eq!(c.live_limits().max_downloads(), 8);
    assert!(matches!(
        Config::from_toml_str(&cfg(&["max_downloads_per_principal = 9"], &[])),
        Err(ConfigError::AboveTotal { .. })
    ));
    let c = Config::from_toml_str(&cfg(
        &[],
        &[("clip", &["max_concurrent_per_principal = 4"])],
    ))
    .unwrap();
    assert_eq!(c.live_limits().clip_max_concurrent(), 4);
}

/// The cap sum over every legal (event sockets, clips, downloads) triple: the config loads exactly
/// when 32 + events + clips + downloads <= 128, independently computed.
#[test]
fn the_cap_sum_matches_an_independent_oracle_over_every_triple() {
    for events in [1_u32, 16, 40, 60, 63, 64] {
        for clips in 1..=8_u32 {
            for downloads in 1..=32_u32 {
                let text = cfg(
                    &[
                        &format!("event_ws_max_connections = {events}"),
                        "event_ws_per_principal = 1",
                        &format!("max_downloads = {downloads}"),
                        "max_downloads_per_principal = 1",
                    ],
                    &[(
                        "clip",
                        &[
                            &format!("max_concurrent = {clips}"),
                            "max_concurrent_per_principal = 1",
                        ],
                    )],
                );
                let ok = 32 + events + clips + downloads <= 128;
                let r = Config::from_toml_str(&text);
                assert_eq!(r.is_ok(), ok, "{events} {clips} {downloads}: {r:?}");
                if !ok {
                    assert_eq!(r.unwrap_err(), ConfigError::CapSumTooLarge { max: 128 });
                }
            }
        }
    }
}

/// Loading the same text twice gives equal limits (no hidden state), and the limits of an
/// unrelated config change do not move.
#[test]
fn loading_is_deterministic_and_unrelated_keys_do_not_move_the_limits() {
    let a = Config::from_toml_str(BASE).unwrap();
    let b = Config::from_toml_str(&cfg(&["event_ws_per_principal = 1"], &[])).unwrap();
    assert_eq!(a.clip_limits(), b.clip_limits());
    assert_eq!(a.live_limits().max_transfer_secs(), 3600);
    assert_eq!(
        a.live_limits(),
        Config::from_toml_str(BASE).unwrap().live_limits()
    );
}
