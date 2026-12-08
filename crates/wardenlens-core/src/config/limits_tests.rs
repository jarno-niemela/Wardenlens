//! Tests of the transfer, clip and recap keys (#598): one table row per key, so no key is missed.

use super::web_tests::{MINIMAL, parse, plus};
use super::*;
use crate::live::LiveLimitsInput;

/// One key: where it lives, its ADR range and default, lines that make its range edges legal on
/// their own (a per-principal key needs a total at least as large), and how to read it back.
struct Key {
    section: &'static str,
    name: &'static str,
    min: i64,
    max: i64,
    default: i64,
    support: &'static [(&'static str, &'static str)],
    read: fn(&Config) -> i64,
}

impl Key {
    fn dotted(&self) -> String {
        format!("{}.{}", self.section, self.name)
    }

    /// The config with this key set to `v` (and the supporting lines), as text.
    fn with(&self, v: &str) -> String {
        let own = format!("{} = {v}", self.name);
        let mut api = String::new();
        let mut others = String::new();
        let lines = self
            .support
            .iter()
            .copied()
            .chain([(self.section, own.as_str())]);
        for (section, line) in lines {
            if section == "api" {
                api = format!("{api}{line}\n");
            } else {
                others = format!("{others}[{section}]\n{line}\n");
            }
        }
        // A section may repeat in `support`; toml refuses that, so each is merged by name.
        let text = MINIMAL.replacen("[api]\n", &format!("[api]\n{api}"), 1);
        format!("{text}\n{}", merge(&others))
    }

    fn load(&self, v: &str) -> Result<Config, ConfigError> {
        parse(&self.with(v))
    }
}

/// `[s]\nline` pairs with repeated sections folded into one table each.
fn merge(text: &str) -> String {
    let mut order: Vec<(String, Vec<String>)> = Vec::new();
    let mut lines = text.lines();
    while let (Some(head), Some(line)) = (lines.next(), lines.next()) {
        match order.iter_mut().find(|(h, _)| h == head) {
            Some((_, body)) => body.push(line.to_owned()),
            None => order.push((head.to_owned(), vec![line.to_owned()])),
        }
    }
    let tables: Vec<String> = order
        .iter()
        .map(|(h, body)| format!("{h}\n{}\n", body.join("\n")))
        .collect();
    tables.concat()
}

macro_rules! getter {
    ($($path:tt)+) => {
        |c: &Config| i64::try_from(c.$($path)+).unwrap_or(i64::MAX)
    };
}

const KEYS: [Key; 11] = [
    Key {
        section: "api",
        name: "max_downloads",
        min: 1,
        max: 32,
        default: 8,
        support: &[("api", "max_downloads_per_principal = 1")],
        read: getter!(live_limits().max_downloads()),
    },
    Key {
        section: "api",
        name: "max_downloads_per_principal",
        min: 1,
        max: 16,
        default: 4,
        support: &[("api", "max_downloads = 32")],
        read: getter!(live_limits().max_downloads_per_principal()),
    },
    Key {
        section: "api",
        name: "max_transfer_secs",
        min: 60,
        max: 3600,
        default: 3600,
        support: &[],
        read: getter!(live_limits().max_transfer_secs()),
    },
    Key {
        section: "clip",
        name: "max_concurrent",
        min: 1,
        max: 8,
        default: 4,
        support: &[("clip", "max_concurrent_per_principal = 1")],
        read: getter!(live_limits().clip_max_concurrent()),
    },
    Key {
        section: "clip",
        name: "max_concurrent_per_principal",
        min: 1,
        max: 4,
        default: 2,
        support: &[("clip", "max_concurrent = 8")],
        read: getter!(live_limits().clip_max_concurrent_per_principal()),
    },
    Key {
        section: "clip",
        name: "max_span_secs",
        min: 10,
        max: 900,
        default: 300,
        support: &[],
        read: getter!(clip_limits().max_span_secs()),
    },
    Key {
        section: "clip",
        name: "max_bytes",
        min: 16 * 1024 * 1024,
        max: 2048 * 1024 * 1024,
        default: 512 * 1024 * 1024,
        support: &[],
        read: getter!(clip_limits().max_bytes()),
    },
    Key {
        section: "clip",
        name: "max_fragments",
        min: 1000,
        max: 100_000,
        default: 20_000,
        support: &[],
        read: getter!(clip_limits().max_fragments()),
    },
    Key {
        section: "recap",
        name: "max_secs",
        min: 5,
        max: 120,
        default: 30,
        support: &[],
        read: getter!(clip_limits().recap_max_secs()),
    },
    Key {
        section: "recap",
        name: "window_secs",
        min: 60,
        max: 3600,
        default: 600,
        support: &[],
        read: getter!(clip_limits().recap_window_secs()),
    },
    Key {
        section: "live",
        name: "max_media_streams_per_connection",
        min: 3,
        max: 12,
        default: 12,
        support: &[],
        read: getter!(live_limits().max_media_streams_per_connection()),
    },
];

#[test]
fn the_table_covers_every_key_of_the_ticket() {
    let names: Vec<String> = KEYS.iter().map(Key::dotted).collect();
    for want in [
        "api.max_downloads",
        "api.max_downloads_per_principal",
        "api.max_transfer_secs",
        "clip.max_concurrent",
        "clip.max_concurrent_per_principal",
        "clip.max_span_secs",
        "clip.max_bytes",
        "clip.max_fragments",
        "recap.max_secs",
        "recap.window_secs",
        "live.max_media_streams_per_connection",
    ] {
        assert!(names.iter().any(|n| n == want), "{want}");
    }
}

#[test]
fn every_key_has_its_default() {
    let c = parse(MINIMAL).unwrap();
    for k in KEYS {
        assert_eq!((k.read)(&c), k.default, "{}", k.dotted());
    }
    // The defaults are the core types' own.
    assert_eq!(c.clip_limits(), ClipLimits::default());
    assert_eq!(
        c.live_limits(),
        LiveLimits::new(LiveLimitsInput::default()).unwrap()
    );
}

#[test]
fn every_key_takes_its_bounds_and_a_value_between() {
    for k in KEYS {
        let mid = k.min + (k.max - k.min) / 2;
        for v in [k.min, k.min + 1, mid, k.max - 1, k.max] {
            let c = k
                .load(&v.to_string())
                .unwrap_or_else(|e| panic!("{} = {v}: {e}", k.dotted()));
            assert_eq!((k.read)(&c), v, "{}", k.dotted());
        }
    }
}

#[test]
fn every_key_refuses_outside_its_range_naming_the_key() {
    for k in KEYS {
        for v in [
            k.min - 1,
            k.max + 1,
            0,
            -1,
            i64::from(i32::MIN),
            4_294_967_296,
        ] {
            if (k.min..=k.max).contains(&v) {
                continue;
            }
            let e = k
                .load(&v.to_string())
                .expect_err(&format!("{} = {v}", k.dotted()));
            assert_eq!(
                e,
                ConfigError::OutOfRange {
                    key: Box::leak(k.dotted().into_boxed_str()),
                    min: k.min,
                    max: k.max
                },
                "{} = {v}",
                k.dotted()
            );
            let msg = e.to_string();
            assert!(msg.contains(&k.dotted()), "{msg}");
        }
        let e = k.load("\"1\"").expect_err("a string");
        assert!(
            matches!(e, ConfigError::WrongType { key } if key == k.dotted()),
            "{} -> {e:?}",
            k.dotted()
        );
    }
}

fn above(a: &str, b: &str) -> ConfigError {
    parse(&format!("{MINIMAL}\n{a}\n{b}\n")).unwrap_err()
}

#[test]
fn a_per_principal_limit_above_its_total_is_refused_at_load() {
    let e = parse(&MINIMAL.replacen(
        "[api]\n",
        "[api]\nmax_downloads = 2\nmax_downloads_per_principal = 3\n",
        1,
    ))
    .unwrap_err();
    assert_eq!(
        e,
        ConfigError::AboveTotal {
            key: "api.max_downloads_per_principal",
            total_key: "api.max_downloads"
        }
    );
    assert!(e.to_string().contains("api.max_downloads_per_principal"));
    let e = above(
        "[clip]\nmax_concurrent = 1",
        "max_concurrent_per_principal = 2",
    );
    assert_eq!(
        e,
        ConfigError::AboveTotal {
            key: "clip.max_concurrent_per_principal",
            total_key: "clip.max_concurrent"
        }
    );
}

/// TEST-9: for every legal total, a per-principal value equal to it loads and one above it is
/// refused, and the default per-principal value always loads (it is capped by the total).
#[test]
fn per_principal_against_total_for_every_total() {
    for total in 1..=32_i64 {
        let cfg = |per: i64| {
            parse(&MINIMAL.replacen(
                "[api]\n",
                &format!("[api]\nmax_downloads = {total}\nmax_downloads_per_principal = {per}\n"),
                1,
            ))
        };
        if total <= 16 {
            assert!(cfg(total).is_ok(), "equal at {total}");
        }
        if total < 16 {
            assert!(
                matches!(cfg(total + 1), Err(ConfigError::AboveTotal { .. })),
                "above at {total}"
            );
        }
        let c =
            parse(&MINIMAL.replacen("[api]\n", &format!("[api]\nmax_downloads = {total}\n"), 1))
                .unwrap_or_else(|e| panic!("default per principal at {total}: {e}"));
        assert_eq!(
            i64::from(c.live_limits().max_downloads_per_principal()),
            total.min(4)
        );
    }
    for total in 1..=8_i64 {
        let text = format!("{MINIMAL}\n[clip]\nmax_concurrent = {total}\n");
        let c = parse(&text).unwrap_or_else(|e| panic!("clip default per principal {total}: {e}"));
        assert_eq!(
            i64::from(c.live_limits().clip_max_concurrent_per_principal()),
            total.min(2)
        );
    }
}

#[test]
fn the_cap_sum_is_checked_at_load() {
    // live 32 + event sockets 64 + clips 8 = 104: 24 downloads reach 128, 25 do not.
    let cfg = |downloads: i64| {
        let text = MINIMAL.replacen(
            "[api]\n",
            &format!("[api]\nevent_ws_max_connections = 64\nmax_downloads = {downloads}\n"),
            1,
        );
        parse(&format!("{text}\n[clip]\nmax_concurrent = 8\n"))
    };
    assert!(cfg(24).is_ok());
    assert_eq!(cfg(25), Err(ConfigError::CapSumTooLarge { max: 128 }));
    assert_eq!(cfg(32), Err(ConfigError::CapSumTooLarge { max: 128 }));
}

#[test]
fn the_other_keys_of_the_sections_are_still_refused() {
    for section in ["clip", "recap"] {
        let e = parse(&plus(&format!("[{section}]\nmax_everything = 1"))).unwrap_err();
        assert_eq!(e, ConfigError::UnknownKey { section }, "{section}");
    }
    assert_eq!(
        parse(&plus("[live]\nmax_streams = 1")).unwrap_err(),
        ConfigError::UnknownKey { section: "live" }
    );
}

#[test]
fn the_limits_only_tighten_the_defaults() {
    // The transfer limit's ceiling is the former constant, 1 h.
    let c = parse(&MINIMAL.replacen("[api]\n", "[api]\nmax_transfer_secs = 3600\n", 1)).unwrap();
    assert_eq!(c.live_limits().max_transfer_secs(), 3600);
    assert!(parse(&MINIMAL.replacen("[api]\n", "[api]\nmax_transfer_secs = 3601\n", 1)).is_err());
}
