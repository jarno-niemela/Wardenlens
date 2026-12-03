//! Tests of `api.allowed_origins` (ADR 0009 section 8.2, #287).

use super::web_tests::{api, parse};
use super::*;

// --- allowed origins -------------------------------------------------------------------------

fn origins(list: &[&str]) -> Result<Config, ConfigError> {
    let items: Vec<String> = list.iter().map(|s| format!("{s:?}")).collect();
    parse(&api(
        "127.0.0.1:8080",
        &format!("allowed_origins = [{}]", items.join(", ")),
    ))
}

#[test]
fn allowed_origins_are_normalised() {
    // (entry, https, host, effective port)
    let rows: &[(&str, bool, &str, u16)] = &[
        ("https://nvr.example", true, "nvr.example", 443),
        ("https://NVR.Example", true, "nvr.example", 443),
        ("HTTPS://nvr.example", true, "nvr.example", 443),
        ("https://nvr.example:443", true, "nvr.example", 443),
        ("https://nvr.example:8443", true, "nvr.example", 8443),
        ("https://nvr.example:0443", true, "nvr.example", 443),
        (
            "https://xn--nvr-7qa.example",
            true,
            "xn--nvr-7qa.example",
            443,
        ),
        ("https://192.0.2.10:65535", true, "192.0.2.10", 65535),
        ("https://[2001:DB8::1]", true, "[2001:db8::1]", 443),
        (
            "https://[2001:0db8:0:0:0:0:0:1]:8443",
            true,
            "[2001:db8::1]",
            8443,
        ),
        ("http://localhost", false, "localhost", 80),
        ("http://LOCALHOST:8080", false, "localhost", 8080),
        ("http://127.0.0.1:8080", false, "127.0.0.1", 8080),
        ("http://[::1]:8080", false, "[::1]", 8080),
        ("http://[0:0:0:0:0:0:0:1]", false, "[::1]", 80),
        ("https://localhost", true, "localhost", 443),
    ];
    for (entry, https, host, port) in rows {
        let c = origins(&[entry]).unwrap_or_else(|e| panic!("{entry}: {e}"));
        let [o] = c.allowed_origins() else {
            panic!("{entry}: one entry expected")
        };
        assert_eq!(
            (o.is_https(), o.host(), o.port()),
            (*https, *host, *port),
            "{entry}"
        );
    }
}

#[test]
fn allowed_origins_refuse_each_bad_form() {
    use OriginProblem::*;
    let long_host = format!("https://{}.example", "a".repeat(64));
    let long_entry = format!("https://{}", "a".repeat(250));
    let rows: Vec<(String, OriginProblem)> = vec![
        (long_entry, TooLong),
        ("nvr.example".into(), NoScheme),
        ("//nvr.example".into(), NoScheme),
        ("ftp://nvr.example".into(), BadScheme),
        ("wss://nvr.example".into(), BadScheme),
        ("://nvr.example".into(), BadScheme),
        ("https://user@nvr.example".into(), Userinfo),
        ("https://user:pw@nvr.example".into(), Userinfo),
        ("https://nvr.example/".into(), PathQueryOrFragment),
        ("https://nvr.example/x".into(), PathQueryOrFragment),
        ("https://nvr.example?x=1".into(), PathQueryOrFragment),
        ("https://nvr.example#x".into(), PathQueryOrFragment),
        ("https://nvr.example\\x".into(), PathQueryOrFragment),
        ("https://*.example".into(), Wildcard),
        ("https://*".into(), Wildcard),
        ("*".into(), NoScheme),
        ("https://n\u{f6}r.example".into(), NonAsciiHost),
        ("https://\u{ff4e}vr.example".into(), NonAsciiHost),
        ("https://".into(), BadHost),
        ("https://:8443".into(), BadHost),
        ("https://nvr.example.".into(), BadHost),
        ("https://nvr..example".into(), BadHost),
        ("https://nvr_x.example".into(), BadHost),
        ("https://nvr example".into(), BadHost),
        ("https://nvr.example:1:2".into(), BadHost),
        ("https://[::1".into(), BadHost),
        ("https://[nope]".into(), BadHost),
        ("https://[::1]x".into(), BadHost),
        ("https://[::1]8080".into(), BadHost),
        (long_host, BadHost),
        ("https://nvr.example:".into(), BadPort),
        ("https://nvr.example:0".into(), BadPort),
        ("https://nvr.example:65536".into(), BadPort),
        ("https://nvr.example:+80".into(), BadPort),
        ("https://nvr.example:8x".into(), BadPort),
        ("https://nvr.example:123456".into(), BadPort),
        ("https://nvr.example:000443".into(), BadPort),
        ("http://nvr.example".into(), HttpNotLoopback),
        ("http://192.0.2.10".into(), HttpNotLoopback),
        ("http://127.0.0.2".into(), HttpNotLoopback),
        ("http://[::2]".into(), HttpNotLoopback),
        ("http://localhost.example".into(), HttpNotLoopback),
    ];
    // A label of 63 bytes is the longest accepted (the 64-byte label above is refused).
    let ok63 = format!("https://{}.example", "a".repeat(63));
    assert!(origins(&[&ok63]).is_ok());
    for (entry, want) in rows {
        assert_eq!(
            origins(&[&entry]),
            Err(ConfigError::Origin {
                entry: 1,
                reason: want
            }),
            "{entry}"
        );
    }
}

#[test]
fn allowed_origins_refuse_duplicates_after_normalisation() {
    for (a, b) in [
        ("https://nvr.example", "https://nvr.example"),
        ("https://nvr.example", "https://NVR.example:443"),
        ("https://[2001:db8::1]", "https://[2001:DB8:0::1]:443"),
        ("http://localhost", "http://localhost:80"),
    ] {
        assert_eq!(
            origins(&[a, b]),
            Err(ConfigError::Origin {
                entry: 2,
                reason: OriginProblem::Duplicate
            }),
            "{a} {b}"
        );
    }
    // Same host, another scheme or port is another origin.
    assert!(origins(&["https://nvr.example", "https://nvr.example:8443"]).is_ok());
    assert!(origins(&["http://localhost:8080", "https://localhost:8080"]).is_ok());
}

#[test]
fn allowed_origins_are_bounded_and_typed() {
    let sixteen: Vec<String> = (0..16).map(|i| format!("https://h{i}.example")).collect();
    let refs: Vec<&str> = sixteen.iter().map(String::as_str).collect();
    assert_eq!(origins(&refs).unwrap().allowed_origins().len(), 16);
    let mut seventeen = refs.clone();
    seventeen.push("https://h16.example");
    assert_eq!(
        origins(&seventeen),
        Err(ConfigError::TooMany {
            key: "api.allowed_origins",
            max: 16
        })
    );
    // 255 bytes pass the length check (and then fail on the host), 256 fail on length.
    let pad = |n: usize| format!("https://{}", "a".repeat(n));
    assert_eq!(
        origins(&[&pad(255 - 8)]),
        Err(ConfigError::Origin {
            entry: 1,
            reason: OriginProblem::BadHost
        })
    );
    assert_eq!(
        origins(&[&pad(255 - 7)]),
        Err(ConfigError::Origin {
            entry: 1,
            reason: OriginProblem::TooLong
        })
    );
    let wrong = ConfigError::WrongType {
        key: "api.allowed_origins",
    };
    assert_eq!(
        parse(&api(
            "127.0.0.1:8080",
            "allowed_origins = \"https://a.example\""
        )),
        Err(wrong.clone())
    );
    assert_eq!(
        parse(&api("127.0.0.1:8080", "allowed_origins = [1]")),
        Err(wrong)
    );
}

#[test]
fn a_later_bad_origin_is_reported_with_its_position() {
    assert_eq!(
        origins(&["https://a.example", "https://b.example", "ftp://c.example"]),
        Err(ConfigError::Origin {
            entry: 3,
            reason: OriginProblem::BadScheme
        })
    );
}

// --- the request `Origin` header ---------------------------------------------------------------

/// A request `Origin` normalises like a configured entry, so spelling does not matter, and a
/// value that cannot be an origin is an error (the API answers `403 origin_not_allowed`).
#[test]
fn a_request_origin_compares_after_normalisation_and_junk_is_refused() {
    let want = AllowedOrigin::parse_header("https://nvr.example").unwrap();
    for same in [
        "https://NVR.example",
        "https://nvr.example:443",
        "HTTPS://nvr.example",
    ] {
        assert_eq!(AllowedOrigin::parse_header(same).unwrap(), want, "{same}");
    }
    for other in [
        "https://nvr.example:444",
        "https://evil.example",
        "http://127.0.0.1",
    ] {
        assert_ne!(AllowedOrigin::parse_header(other).unwrap(), want, "{other}");
    }
    for junk in [
        "null",
        "",
        "https://nvr.example/",
        "https://nvr.example/x",
        "https://nvr.example@evil.example",
        "https://*.example",
        "http://evil.example",
        "ftp://nvr.example",
        "https://nvr.example:0",
    ] {
        assert!(AllowedOrigin::parse_header(junk).is_err(), "{junk:?}");
    }
}

/// #428: the entry is written in dotted form, a browser sends the hex form; both go through the
/// same parser, so they are one origin, and a different mapped address is not.
#[test]
fn a_v4_mapped_ipv6_origin_is_one_origin_in_dotted_and_hex_spelling() {
    let dotted = AllowedOrigin::parse_header("https://[::ffff:127.0.0.1]").unwrap();
    for same in [
        "https://[::ffff:7f00:1]",
        "https://[::FFFF:7F00:1]",
        "https://[0:0:0:0:0:ffff:7f00:1]:443",
        "HTTPS://[::ffff:127.0.0.1]",
    ] {
        assert_eq!(AllowedOrigin::parse_header(same).unwrap(), dotted, "{same}");
    }
    for other in [
        "https://[::ffff:7f00:2]",
        "https://[::ffff:7f00:1]:8443",
        "https://127.0.0.1",
    ] {
        assert_ne!(
            AllowedOrigin::parse_header(other).unwrap(),
            dotted,
            "{other}"
        );
    }
}
