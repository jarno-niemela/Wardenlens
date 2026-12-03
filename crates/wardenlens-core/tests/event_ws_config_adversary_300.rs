//! Adversary table for the event socket config keys (#300, ADR 0007 section 9 and 11):
//! `api.event_ws_max_connections` (1-64, default 16) and `api.event_ws_per_principal` (1-16,
//! default `min(4, max)`, never above the global cap), over the public loader.

use wardenlens_core::config::{Config, ConfigError};

const BASE: &str = r#"
[api]
listen = "127.0.0.1:8080"
EXTRA
[storage]
hot_root = "/srv/wardenlens/hot"
archive_root = "/srv/wardenlens/archive"
[recording]
[database]
path = "/srv/wardenlens/state/index.db"
[secrets]
key_file = "/srv/wardenlens/state/secrets.key"
"#;

fn load(extra: &str) -> Result<Config, ConfigError> {
    Config::from_toml_str(&BASE.replacen("EXTRA", extra, 1))
}

#[derive(Debug)]
enum Want {
    Ok(u32, u32),
    WrongType,
    OutOfRange,
    AboveMax,
}

#[test]
fn every_form_of_the_two_keys_is_accepted_or_refused_on_purpose() {
    let rows: &[(&str, Want)] = &[
        ("", Want::Ok(16, 4)),
        ("event_ws_max_connections = 1", Want::Ok(1, 1)),
        ("event_ws_max_connections = 3", Want::Ok(3, 3)),
        ("event_ws_max_connections = 4", Want::Ok(4, 4)),
        ("event_ws_max_connections = 5", Want::Ok(5, 4)),
        ("event_ws_max_connections = 64", Want::Ok(64, 4)),
        ("event_ws_max_connections = 65", Want::OutOfRange),
        ("event_ws_max_connections = 0", Want::OutOfRange),
        ("event_ws_max_connections = -1", Want::OutOfRange),
        (
            "event_ws_max_connections = 9223372036854775807",
            Want::OutOfRange,
        ),
        (
            "event_ws_max_connections = -9223372036854775808",
            Want::OutOfRange,
        ),
        ("event_ws_max_connections = 16.0", Want::WrongType),
        ("event_ws_max_connections = true", Want::WrongType),
        ("event_ws_max_connections = [16]", Want::WrongType),
        ("event_ws_max_connections = { n = 16 }", Want::WrongType),
        ("event_ws_max_connections = 1970-01-01", Want::WrongType),
        ("event_ws_max_connections = 0x10", Want::Ok(16, 4)),
        ("event_ws_max_connections = 1_6", Want::Ok(16, 4)),
        ("event_ws_per_principal = 1", Want::Ok(16, 1)),
        ("event_ws_per_principal = 16", Want::Ok(16, 16)),
        ("event_ws_per_principal = 17", Want::OutOfRange),
        ("event_ws_per_principal = 0", Want::OutOfRange),
        ("event_ws_per_principal = 4.0", Want::WrongType),
        ("event_ws_per_principal = \"4\"", Want::WrongType),
        (
            "event_ws_max_connections = 1\nevent_ws_per_principal = 2",
            Want::AboveMax,
        ),
        (
            "event_ws_max_connections = 64\nevent_ws_per_principal = 16",
            Want::Ok(64, 16),
        ),
        (
            "event_ws_max_connections = 2\nevent_ws_per_principal = 2",
            Want::Ok(2, 2),
        ),
        // Both wrong: the range error of the first key, never the cross-key rule.
        (
            "event_ws_max_connections = 0\nevent_ws_per_principal = 5",
            Want::OutOfRange,
        ),
    ];
    for (extra, want) in rows {
        let got = load(extra);
        match (want, &got) {
            (Want::Ok(max, per), Ok(c)) => {
                assert_eq!(
                    (c.event_ws_max_connections(), c.event_ws_per_principal()),
                    (*max, *per),
                    "{extra}"
                );
            }
            (Want::WrongType, Err(ConfigError::WrongType { .. }))
            | (Want::OutOfRange, Err(ConfigError::OutOfRange { .. }))
            | (Want::AboveMax, Err(ConfigError::EventWsPerPrincipalAboveMax)) => {}
            _ => panic!("{extra:?}: want {want:?}, got {got:?}"),
        }
    }
}
