//! The allowed-origin derivation, the key loader and its error codes (#447).

use std::path::Path;

use super::*;
use wardenlens_core::auth_store::NewUser;
use wardenlens_core::session::{LoginInsert, SessionDigest, SessionRecord};
use wardenlens_core::user::{PasswordHash, Role, Username};
use wardenlens_core::user_change::{Actor, LastAdmin, PasswordOrigin};
use wardenlens_index::WriteLockHolder;

/// The command line without `--force`.
const HOST: Actor = Actor::CommandLine(LastAdmin::Keep);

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
        (KeyError::SessionsBusy, "sessions_busy"),
        (KeyError::SessionsStore, "sessions_not_updated"),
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
    let state = crate::test_support::with_default(log.subscriber(), || {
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
        crate::test_support::with_default(log.subscriber(), || log_disabled(KeyError::from(e)));
        let text = log.text();
        assert_eq!(text.lines().count(), 1, "{text}");
        assert!(text.contains("ERROR") && text.contains(code), "{text}");
        assert!(!text.contains(&e.to_string()), "{text}");
        assert!(text.contains("until the service is restarted"), "{text}");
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

// ---- the limits on the stored sessions (#877, ADR 0020 section 1) ----

const T0: i64 = 1_700_000_000_000;
const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;

/// A loopback config with these `[auth]` lines.
fn auth_config(auth: &str) -> Config {
    Config::from_toml_str(&format!(
        "[api]\nlisten = \"127.0.0.1:8080\"\n[auth]\n{auth}\n\
         [storage]\nhot_root = \"/srv/h\"\narchive_root = \"/srv/a\"\n\
         [database]\npath = \"/srv/s/index.db\"\n[secrets]\nkey_file = \"/srv/k/key\"\n"
    ))
    .unwrap()
}

fn at(since_t0: i64) -> UnixMs {
    UnixMs::new(T0.checked_add(since_t0).unwrap()).unwrap()
}

/// An index with one session that the version before #877 wrote under its defaults: a login at
/// `T0`, last used at `last_seen`, ending 7 days after the login.
fn with_old_session(dir: &Path, last_seen: i64) -> (Index, SessionDigest) {
    let mut index = open(dir);
    let user_id = index
        .add_user(
            &HOST,
            &NewUser {
                name: Username::parse("alice").unwrap(),
                role: Role::Viewer,
                password_hash: PasswordHash::new("$argon2id$synthetic").unwrap(),
                now: at(0),
                password_origin: PasswordOrigin::Chosen,
            },
        )
        .unwrap();
    let digest = SessionDigest::from_bytes([7; 32]);
    let login = LoginInsert {
        session: SessionRecord {
            digest: digest.clone(),
            user_id,
            created_at: at(0),
            last_seen: at(last_seen),
            expires_at: at(7 * DAY),
        },
        expected_password_changed_at: at(0),
        revoke: None,
    };
    index.insert_session_for_login(&login, at(0)).unwrap();
    (index, digest)
}

/// ACCEPTANCE: what a start with each kind of config does to a session from before the update,
/// used 13 h before the start or 11 h before it. The end afterwards, `None` for a deleted one.
#[test]
fn a_start_applies_the_config_to_a_session_from_before_the_update() {
    let now = DAY;
    let (h13, h11) = (now - 13 * HOUR, now - 11 * HOUR);
    for (auth, last_seen, want) in [
        ("", h11, Some(7 * DAY)),
        ("", h13, None),
        ("session_idle_secs = 43200", h13, None),
        ("session_idle_secs = 43200", h11, Some(h11 + 12 * HOUR)),
        ("session_idle_secs = 34560000", h13, Some(7 * DAY)),
        ("session_absolute_secs = 604800", h13, Some(7 * DAY)),
        ("session_absolute_secs = 172800", h13, Some(2 * DAY)),
        ("session_absolute_secs = 0", h13, Some(7 * DAY)),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (mut index, digest) = with_old_session(dir.path(), last_seen);
        start(&mut index, &auth_config(auth), at(now).into()).unwrap();
        let end = index.find_session(&digest).unwrap().map(|r| r.expires_at);
        assert_eq!(end, want.map(at), "{auth} {last_seen}");
    }
}

#[test]
fn a_start_logs_both_limits_and_a_clock_out_of_range_removes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (mut index, digest) = with_old_session(dir.path(), 0);
    let c = auth_config("session_idle_secs = 1200\nsession_absolute_secs = 7200");
    let log = super::super::ui::tests::Capture::default();
    crate::test_support::with_default(log.subscriber(), || {
        start(&mut index, &c, Timestamp::from_unix_millis(0)).unwrap();
    });
    let text = log.text();
    assert!(
        text.contains("idle_secs=1200") && text.contains("absolute_secs=7200"),
        "{text}"
    );
    assert!(text.contains("before the year 2000"), "{text}");
    let row = index.find_session(&digest).unwrap().unwrap();
    assert_eq!(row.expires_at, at(1_200_000), "lowered, not deleted");
}

/// The stored ends decide alone, so a start that could not lower them must not serve sessions.
/// The only real time is SQLite's own busy timeout (5 s).
#[test]
fn a_start_that_cannot_apply_the_limits_fails_with_its_own_cause() {
    let dir = tempfile::tempdir().unwrap();
    let (mut index, _) = with_old_session(dir.path(), 0);
    let c = auth_config("");
    start(&mut index, &c, at(1).into()).unwrap();
    let holder = WriteLockHolder::acquire(&dir.path().join("index.db")).unwrap();
    assert_eq!(
        start(&mut index, &c, at(1).into()).unwrap_err(),
        KeyError::SessionsBusy
    );
    drop(holder);
    assert_eq!(
        limits_error(&IndexError::Busy { op: "x" }),
        KeyError::SessionsBusy
    );
    assert_eq!(
        limits_error(&IndexError::PendingJournal),
        KeyError::SessionsStore
    );
}
