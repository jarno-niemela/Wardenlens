//! The allowed-origin derivation, the key loader and its error codes (#447).

use std::path::Path;

use super::*;

/// A config with `listen`, optional TLS files and `allowed_origins` (a TOML array body).
fn config(listen: &str, tls: bool, origins: &str) -> Config {
    let tls = if tls {
        "tls_cert_file = \"/etc/wl/c.pem\"\ntls_key_file = \"/etc/wl/k.pem\"\n"
    } else {
        ""
    };
    Config::from_toml_str(&format!(
        "[api]\nlisten = \"{listen}\"\n{tls}allowed_origins = [{origins}]\n\
         [storage]\nhot_root = \"/srv/h\"\narchive_root = \"/srv/a\"\n\
         [database]\npath = \"/srv/s/index.db\"\n[secrets]\nkey_file = \"/srv/k/key\"\n"
    ))
    .unwrap()
}

fn origins(c: &Config, listener: &str, tls: bool) -> Vec<String> {
    allowed_origins(c, listener.parse().unwrap(), tls)
        .iter()
        .map(|o| {
            format!(
                "{}://{}:{}",
                if o.is_https() { "https" } else { "http" },
                o.host(),
                o.port()
            )
        })
        .collect()
}

#[test]
fn a_plain_loopback_listener_implies_the_three_http_loopback_origins_at_its_port() {
    let c = config("127.0.0.1:8080", false, "");
    assert_eq!(
        origins(&c, "127.0.0.1:8080", false),
        [
            "http://127.0.0.1:8080",
            "http://[::1]:8080",
            "http://localhost:8080"
        ]
    );
    // The port is the one the listener is bound to, not the configured one.
    assert_eq!(
        origins(&c, "127.0.0.1:41234", false),
        [
            "http://127.0.0.1:41234",
            "http://[::1]:41234",
            "http://localhost:41234"
        ]
    );
    assert_eq!(origins(&c, "[::1]:9", false)[0], "http://127.0.0.1:9");
}

#[test]
fn a_loopback_tls_listener_implies_the_https_origins() {
    let c = config("127.0.0.1:8443", true, "");
    assert_eq!(
        origins(&c, "127.0.0.1:8443", true),
        [
            "https://127.0.0.1:8443",
            "https://[::1]:8443",
            "https://localhost:8443"
        ]
    );
}

#[test]
fn configured_origins_follow_the_implied_ones_and_duplicates_are_dropped() {
    let c = config(
        "127.0.0.1:8080",
        false,
        "\"https://nvr.example\", \"http://localhost:8080\"",
    );
    // `http://localhost:8080` is implied already, so it appears once, among the implied ones.
    assert_eq!(
        origins(&c, "127.0.0.1:8080", false),
        [
            "http://127.0.0.1:8080",
            "http://[::1]:8080",
            "http://localhost:8080",
            "https://nvr.example:443"
        ]
    );
}

#[test]
fn a_non_loopback_tls_listener_implies_its_own_literal_only() {
    // The listener argument is what the socket is bound to; the config only has to load.
    let c = config("127.0.0.1:8443", true, "\"https://nvr.example\"");
    assert_eq!(
        origins(&c, "192.0.2.10:8443", true),
        ["https://192.0.2.10:8443", "https://nvr.example:443"]
    );
    let v6 = config("127.0.0.1:8443", true, "");
    assert_eq!(
        origins(&v6, "[2001:db8::1]:8443", true),
        ["https://[2001:db8::1]:8443"]
    );
}

#[test]
fn a_wildcard_tls_listener_implies_nothing_so_only_configured_origins_remain() {
    for listen in ["0.0.0.0:8443", "[::]:8443"] {
        let c = config("127.0.0.1:8443", true, "\"https://nvr.example\"");
        assert_eq!(
            origins(&c, listen, true),
            ["https://nvr.example:443"],
            "{listen}"
        );
    }
}

#[test]
fn a_plain_listener_that_is_not_loopback_implies_nothing() {
    // The config refuses to load one; the derivation is still fail-closed on its own.
    let c = config("127.0.0.1:8080", false, "");
    for listener in ["192.0.2.10:8080", "0.0.0.0:8080"] {
        assert_eq!(origins(&c, listener, false), Vec::<String>::new());
    }
}

#[test]
fn every_failure_has_its_own_fixed_code() {
    let all = [
        (KeyError::RandomUnavailable, "random_unavailable"),
        (KeyError::Corrupt, "auth_keys_corrupt"),
        (KeyError::Busy, "auth_keys_busy"),
        (KeyError::Store, "auth_keys_unreadable"),
        (KeyError::Missing, "auth_keys_missing"),
        (KeyError::Limits, "session_limits_invalid"),
        (KeyError::HasherUnavailable, "hasher_unavailable"),
    ];
    for (e, code) in all {
        assert_eq!(e.code(), code);
    }
    let codes: std::collections::HashSet<_> = all.iter().map(|(e, _)| e.code()).collect();
    assert_eq!(codes.len(), all.len());
}

#[test]
fn index_errors_map_to_the_cause_not_to_a_catch_all() {
    use wardenlens_core::auth_store::CorruptRow;
    assert_eq!(
        KeyError::from(&IndexError::RandomUnavailable),
        KeyError::RandomUnavailable
    );
    assert_eq!(
        KeyError::from(&IndexError::CorruptAuthRow {
            cause: CorruptRow::InvalidField
        }),
        KeyError::Corrupt
    );
    assert_eq!(
        KeyError::from(&IndexError::Busy { op: "x" }),
        KeyError::Busy
    );
    assert_eq!(KeyError::from(&IndexError::PendingJournal), KeyError::Store);
}

fn open(dir: &Path) -> Index {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    Index::open(&dir.join("index.db")).unwrap()
}

#[test]
fn the_key_is_created_on_the_first_start_and_is_the_same_on_the_next() {
    let dir = tempfile::tempdir().unwrap();
    let first = {
        let mut index = open(dir.path());
        *load_csrf_key(&mut index).unwrap().as_bytes()
    };
    assert_ne!(first, [0u8; 32], "a random key, not zeroes");
    let mut index = open(dir.path());
    assert_eq!(*load_csrf_key(&mut index).unwrap().as_bytes(), first);
}

#[test]
fn a_corrupt_row_is_corrupt_and_is_not_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let mut index = open(dir.path());
    index.plant_malformed_csrf_key().unwrap();
    assert_eq!(load_csrf_key(&mut index).unwrap_err(), KeyError::Corrupt);
    // Not repaired by a second try either: the operator rotates it (`auth rotate-csrf-key`).
    assert_eq!(load_csrf_key(&mut index).unwrap_err(), KeyError::Corrupt);
}

#[test]
fn a_failed_key_makes_the_sessions_unavailable_and_logs_one_fixed_line() {
    let c = config("127.0.0.1:8080", false, "");
    let log = super::super::ui::tests::Capture::default();
    let state = tracing::subscriber::with_default(log.subscriber(), || {
        prepare(
            &c,
            "127.0.0.1:8080".parse().unwrap(),
            false,
            Err(KeyError::Corrupt),
        )
    });
    assert!(matches!(state, Sessions::Unavailable));
    let text = log.text();
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(
        text.contains("ERROR") && text.contains("auth_keys_corrupt"),
        "{text}"
    );
}

#[test]
fn a_loaded_key_makes_the_sessions_ready_with_the_configured_flags() {
    let dir = tempfile::tempdir().unwrap();
    let mut index = open(dir.path());
    let key = load_csrf_key(&mut index).unwrap();
    let c = config("127.0.0.1:8080", false, "\"https://nvr.example\"");
    let Sessions::Ready(s) = prepare(&c, "127.0.0.1:8080".parse().unwrap(), false, Ok(key)) else {
        panic!("not ready");
    };
    let cfg = s.into_config(Some("0123456789abcdef".to_owned()));
    // `secure_origin` comes from the config (an https entry), `tls` from the listener.
    assert!(cfg.secure_origin);
    assert!(!cfg.tls);
    assert_eq!(cfg.environment, Environment::Production);
    assert_eq!(cfg.ui_bundle.as_deref(), Some("0123456789abcdef"));
    assert_eq!(cfg.allowed_origins.len(), 4);
    assert_eq!(cfg.limits, SessionLimits::DEFAULT);
}

#[test]
fn staging_and_the_session_lifetimes_pass_through() {
    let dir = tempfile::tempdir().unwrap();
    let mut index = open(dir.path());
    let key = load_csrf_key(&mut index).unwrap();
    let c = Config::from_toml_str(
        "[api]\nlisten = \"127.0.0.1:8080\"\n[auth]\nsession_idle_secs = 1200\n\
         session_absolute_secs = 7200\n[service]\nenvironment = \"staging\"\n\
         [storage]\nhot_root = \"/srv/h\"\narchive_root = \"/srv/a\"\n\
         [database]\npath = \"/srv/s/index.db\"\n[secrets]\nkey_file = \"/srv/k/key\"\n",
    )
    .unwrap();
    let Sessions::Ready(s) = prepare(&c, "127.0.0.1:8080".parse().unwrap(), false, Ok(key)) else {
        panic!("not ready");
    };
    let cfg = s.into_config(None);
    assert_eq!(cfg.environment, Environment::Staging);
    assert_eq!(cfg.limits, SessionLimits::new(1200, 7200).unwrap());
    assert!(!cfg.secure_origin);
}

#[test]
fn setup_errors_map_to_fixed_codes_and_log_no_prose() {
    for (e, code) in [
        (SessionSetupError::Random, "random_unavailable"),
        (SessionSetupError::Hasher, "hasher_unavailable"),
    ] {
        assert_eq!(KeyError::from(e).code(), code);
        let log = super::super::ui::tests::Capture::default();
        tracing::subscriber::with_default(log.subscriber(), || log_disabled(KeyError::from(e)));
        let text = log.text();
        assert_eq!(text.lines().count(), 1, "{text}");
        assert!(text.contains("ERROR") && text.contains(code), "{text}");
        assert!(!text.contains(&e.to_string()), "{text}");
    }
}

#[test]
fn an_ipv4_mapped_address_is_judged_as_the_v4_address() {
    let tls = config("127.0.0.1:8443", true, "\"https://nvr.example\"");
    // Mapped wildcard implies nothing, as 0.0.0.0 does.
    assert_eq!(
        origins(&tls, "[::ffff:0.0.0.0]:8443", true),
        ["https://nvr.example:443"]
    );
    // A mapped TLS address implies the v4 literal.
    assert_eq!(
        origins(&tls, "[::ffff:192.0.2.10]:8443", true),
        ["https://192.0.2.10:8443", "https://nvr.example:443"]
    );
    // Mapped loopback implies the three loopback origins.
    let plain = config("127.0.0.1:8080", false, "");
    assert_eq!(
        origins(&plain, "[::ffff:127.0.0.1]:8080", false),
        [
            "http://127.0.0.1:8080",
            "http://[::1]:8080",
            "http://localhost:8080"
        ]
    );
}

#[test]
fn the_plain_listener_warning_is_logged_only_for_tls_files_on_a_plain_listener() {
    let with_tls = config("127.0.0.1:8443", true, "");
    let without = config("127.0.0.1:8080", false, "");
    for (c, listener_tls, warned) in [
        (&with_tls, false, true),
        (&with_tls, true, false),
        (&without, false, false),
        (&without, true, false),
    ] {
        let log = super::super::ui::tests::Capture::default();
        tracing::subscriber::with_default(log.subscriber(), || {
            warn_if_tls_unserved(c, listener_tls);
        });
        let text = log.text();
        assert_eq!(
            text.contains("WARN")
                && text.contains("tls_cert_file is set but this listener serves plain HTTP"),
            warned,
            "{text}"
        );
        assert_eq!(text.lines().count(), usize::from(warned), "{text}");
    }
}
