use axum::http::{HeaderMap, HeaderValue};

use super::*;

/// Key bytes 0..32 and id bytes 32..64: the expected values were computed with Python's `hmac`
/// and `hashlib`, independently of this code.
fn key() -> CsrfKey {
    let b: [u8; 32] = std::array::from_fn(|i| u8::try_from(i).unwrap());
    CsrfKey::from_bytes(&b)
}

fn id() -> SessionId {
    SessionId::from_bytes(std::array::from_fn(|i| {
        u8::try_from(i).unwrap().saturating_add(32)
    }))
}

const ID_TEXT: &str = "ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8";
const CSRF_VECTOR: &str = "QTeghdmVfXxn0JVgMKNlAjtVeadg9cArd2_KuChfy_U";
const DIGEST_HEX: &str = "72dbb7336c76780023f83da4c355f2eeea85733b13d3477697917790c1229084";

fn hex(b: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for x in b {
        write!(out, "{x:02x}").unwrap();
    }
    out
}

#[test]
fn the_csrf_derivation_is_fixed_by_a_literal_vector() {
    assert_eq!(csrf_token(&key(), &id()), CSRF_VECTOR);
    assert_eq!(CSRF_VECTOR.len(), CSRF_TOKEN_CHARS);
    assert_eq!(id().expose_cookie_value(), ID_TEXT);
}

#[test]
fn the_digest_is_sha256_of_the_id_bytes() {
    assert_eq!(hex(digest(&id()).as_bytes()), DIGEST_HEX);
}

#[test]
fn csrf_check_accepts_only_the_exact_token_of_this_session_and_key() {
    assert!(csrf_matches(&key(), &id(), CSRF_VECTOR));
    // Another session, another key, a flipped character, wrong lengths, padding, empty.
    let other = SessionId::from_bytes([7; 32]);
    assert!(!csrf_matches(&key(), &other, CSRF_VECTOR));
    let other_key = CsrfKey::from_bytes(&[9; 32]);
    assert!(!csrf_matches(&other_key, &id(), CSRF_VECTOR));
    let mut flipped = CSRF_VECTOR.to_owned();
    flipped.replace_range(0..1, "R");
    assert!(!csrf_matches(&key(), &id(), &flipped));
    for bad in [
        "",
        &CSRF_VECTOR[..42],
        &format!("{CSRF_VECTOR}A"),
        &format!("{}=", &CSRF_VECTOR[..42]),
        &CSRF_VECTOR.replace('_', "/"),
    ] {
        assert!(!csrf_matches(&key(), &id(), bad), "{bad:?}");
    }
}

#[test]
fn generated_ids_are_43_characters_and_differ_and_round_trip() {
    let a = new_session_id().unwrap();
    let b = new_session_id().unwrap();
    assert_eq!(a.expose_cookie_value().len(), 43);
    assert_ne!(a.expose_cookie_value(), b.expose_cookie_value());
    assert!(
        SessionId::parse(&a.expose_cookie_value())
            .unwrap()
            .ct_eq(&a)
    );
}

#[test]
fn csrf_key_debug_is_redacted() {
    assert_eq!(format!("{:?}", key()), "CsrfKey(<redacted>)");
}

#[test]
fn cookie_names_follow_secure_and_environment() {
    assert_eq!(cookie_name(true, false), "__Host-wl_session");
    assert_eq!(cookie_name(true, true), "__Host-wl_staging_session");
    assert_eq!(cookie_name(false, false), "wl_session");
    assert_eq!(cookie_name(false, true), "wl_staging_session");
}

#[test]
fn set_cookie_has_exactly_the_adr_attributes() {
    assert_eq!(
        set_cookie("__Host-wl_session", true, &id(), 604_800),
        format!(
            "__Host-wl_session={ID_TEXT}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=604800"
        )
    );
    assert_eq!(
        set_cookie("wl_session", false, &id(), 60),
        format!("wl_session={ID_TEXT}; Path=/; HttpOnly; SameSite=Strict; Max-Age=60")
    );
    assert_eq!(
        clearing_cookie("__Host-wl_session", true),
        "__Host-wl_session=; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=0"
    );
    assert_eq!(
        clearing_cookie("wl_session", false),
        "wl_session=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0"
    );
}

fn headers(fields: &[&str]) -> HeaderMap {
    let mut h = HeaderMap::new();
    for f in fields {
        h.append(COOKIE, HeaderValue::from_str(f).unwrap());
    }
    h
}

fn read(fields: &[&str]) -> Option<String> {
    read_session_cookie(&headers(fields), "wl_session").map(|i| i.expose_cookie_value())
}

#[test]
fn reading_the_cookie_table() {
    let good = format!("wl_session={ID_TEXT}");
    let dup = format!("wl_session={ID_TEXT}; a=b; wl_session={ID_TEXT}");
    let pairs65 = (0..64)
        .map(|i| format!("c{i}=v"))
        .chain([good.clone()])
        .collect::<Vec<_>>()
        .join("; ");
    let pairs64 = (0..63)
        .map(|i| format!("c{i}=v"))
        .chain([good.clone()])
        .collect::<Vec<_>>()
        .join("; ");
    let long = format!("pad={}; {good}", "x".repeat(4096));
    let cases: Vec<(&str, Vec<String>, Option<&str>)> = vec![
        ("one cookie", vec![good.clone()], Some(ID_TEXT)),
        (
            "among others",
            vec![format!("a=b; {good}; c=d")],
            Some(ID_TEXT),
        ),
        ("none", vec!["a=b".into()], None),
        ("no header", vec![], None),
        ("duplicate in one field", vec![dup], None),
        (
            "duplicate across two fields",
            vec![good.clone(), good.clone()],
            None,
        ),
        (
            "a good and a malformed duplicate",
            vec![good.clone(), "wl_session=short".into()],
            None,
        ),
        ("short value", vec!["wl_session=abc".into()], None),
        (
            "non-canonical tail",
            vec![format!("wl_session={}B", &ID_TEXT[..42])],
            None,
        ),
        ("malformed pair", vec![format!("junk; {good}")], None),
        ("65 pairs", vec![pairs65], None),
        ("64 pairs", vec![pairs64], Some(ID_TEXT)),
        ("over 4096 bytes", vec![long], None),
        (
            "name is case sensitive",
            vec![format!("WL_SESSION={ID_TEXT}")],
            None,
        ),
        (
            "other name is not ours",
            vec![format!("__Host-wl_session={ID_TEXT}")],
            None,
        ),
        (
            "crumbs in two fields",
            vec!["a=b".into(), good.clone()],
            Some(ID_TEXT),
        ),
    ];
    for (label, fields, want) in cases {
        let refs: Vec<&str> = fields.iter().map(String::as_str).collect();
        assert_eq!(read(&refs).as_deref(), want, "{label}");
    }
}
