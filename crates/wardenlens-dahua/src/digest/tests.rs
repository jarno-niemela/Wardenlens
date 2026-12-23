use proptest::prelude::*;
use secrecy::SecretString;

use super::*;
use crate::challenge::{Offer, select};

const URI: &str = "/dir/index.html";
const CNONCE: &[u8] = b"f2/wE4q74E6zIJEtWaHKaf5wv/H5QzzpXusqGemxURZJ";
const NONCE: &str = "7ypf/xlj9XXwfDPEoM4URrv/xwf94BcCAzFZH4GiTo0v";
const OPAQUE: &str = "FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS";

fn login(user: &str, password: &str) -> Credential {
    Credential::new(user, SecretString::from(password.to_owned()))
}

fn answer(challenges: &[&str], user: &str, password: &str) -> String {
    let fields = challenges.iter().map(|c| c.as_bytes());
    let Ok(Offer::Digest(c)) = select(fields, false) else {
        panic!("no digest")
    };
    let value = digest_authorization(&c, &login(user, password), "GET", URI, 1, CNONCE).unwrap();
    assert!(value.is_sensitive());
    String::from_utf8(value.as_bytes().to_vec()).unwrap()
}

fn rfc_challenge(algorithm: &str) -> String {
    format!(
        "Digest realm=\"http-auth@example.org\", qop=\"auth, auth-int\", algorithm={algorithm}, \
         nonce=\"{NONCE}\", opaque=\"{OPAQUE}\""
    )
}

fn rfc_answer(algorithm: &str, response: &str) -> String {
    format!(
        "Digest username=\"Mufasa\", realm=\"http-auth@example.org\", nonce=\"{NONCE}\", \
         uri=\"{URI}\", algorithm={algorithm}, qop=auth, nc=00000001, \
         cnonce=\"f2/wE4q74E6zIJEtWaHKaf5wv/H5QzzpXusqGemxURZJ\", response=\"{response}\", \
         opaque=\"{OPAQUE}\""
    )
}

/// The published example of RFC 7616 3.9.1.
#[test]
fn answers_the_rfc_7616_examples() {
    let md5 = rfc_answer("MD5", "8ca523f5e9506fed4657c9700eebdbec");
    let sha256 = rfc_answer(
        "SHA-256",
        "753927fa0e85d155564e2e272a28d1802ca10daf4496794697cf8db5856cb6c1",
    );
    let (a, b) = (rfc_challenge("MD5"), rfc_challenge("SHA-256"));
    let answer = |offered: &[&str]| answer(offered, "Mufasa", "Circle of Life");
    assert_eq!(answer(&[&a]), md5);
    assert_eq!(answer(&[&b]), sha256);
    // Both offered, in either order: SHA-256.
    assert_eq!(answer(&[&a, &b]), sha256);
    assert_eq!(answer(&[&b, &a]), sha256);
}

/// Without `algorithm` it is MD5 and the answer names none (note 10.1).
#[test]
fn a_challenge_without_an_algorithm_means_md5() {
    let bare = rfc_challenge("MD5").replace(" algorithm=MD5,", "");
    let want = rfc_answer("MD5", "8ca523f5e9506fed4657c9700eebdbec").replace(" algorithm=MD5,", "");
    assert_eq!(answer(&[&bare], "Mufasa", "Circle of Life"), want);
}

/// The hash takes the unescaped value, the header the escaped one.
#[test]
fn quotes_and_backslashes_are_escaped_in_the_header_and_not_in_the_hash() {
    let got = answer(
        &[r#"Digest realm="a\"b\\c", qop="auth", nonce="n""#],
        r#"u"\"#,
        "p",
    );
    assert!(
        got.starts_with(r#"Digest username="u\"\\", realm="a\"b\\c", nonce="n""#),
        "{got}"
    );
    let a1 = hash(Algorithm::Md5, &[br#"u"\:a"b\c:p"#]);
    let a2 = hash(Algorithm::Md5, &[b"GET:/dir/index.html"]);
    let joined = [&a1[..], b":n:00000001:", CNONCE, b":auth:", &a2[..]].concat();
    let response = String::from_utf8(hash(Algorithm::Md5, &[&joined]).to_vec()).unwrap();
    assert!(got.ends_with(&format!("response=\"{response}\"")), "{got}");
}

/// The text never grows past what was reserved: growing would leave a copy behind that is not
/// wiped.
#[test]
fn the_answer_text_is_never_reallocated() {
    for algorithm in [None, Some(Algorithm::Md5), Some(Algorithm::Sha256)] {
        for text in ["", "a", "\"", &"\"\\".repeat(500), &"\"".repeat(1_000)] {
            for opaque in [None, Some(text.into())] {
                let c = DigestChallenge {
                    realm: text.into(),
                    nonce: text.into(),
                    opaque,
                    algorithm,
                    stale: false,
                };
                let out = digest_text(
                    &c,
                    &login(text, "p"),
                    "GET",
                    text,
                    u32::MAX,
                    text.as_bytes(),
                );
                let reserved = answer_bound(&c, text.as_bytes(), text, text.as_bytes());
                assert_eq!(out.capacity(), reserved);
                assert!(out.len() <= reserved);
            }
        }
    }
}

#[test]
fn the_nonce_count_is_eight_hex_digits() {
    let Ok(Offer::Digest(c)) = select([rfc_challenge("MD5").as_bytes()].into_iter(), false) else {
        panic!("no digest")
    };
    for (count, text) in [
        (1, "nc=00000001,"),
        (171, "nc=000000ab,"),
        (u32::MAX, "nc=ffffffff,"),
    ] {
        let v = digest_authorization(&c, &login("u", "p"), "GET", URI, count, CNONCE).unwrap();
        assert!(v.to_str().unwrap().contains(text), "{v:?}");
    }
}

#[test]
fn a_user_name_the_header_cannot_carry_is_an_error_and_is_not_sent() {
    let field = rfc_challenge("MD5");
    let Ok(Offer::Digest(c)) = select([field.as_bytes()].into_iter(), false) else {
        panic!("no digest")
    };
    for user in ["a\r\nX: y", "a\u{7f}", "\u{1}"] {
        assert_eq!(
            digest_authorization(&c, &login(user, "p"), "GET", URI, 1, CNONCE),
            Err(SessionError::CredentialNotSendable)
        );
    }
    assert!(digest_authorization(&c, &login("k\u{e4}y", "p"), "GET", URI, 1, CNONCE).is_ok());
    assert_eq!(
        basic_authorization(&login("a:b", "p")),
        Err(SessionError::CredentialNotSendable)
    );
}

/// RFC 7617 section 2, and the padding forms of RFC 4648 section 10.
#[test]
fn basic_is_the_base64_of_user_and_password() {
    let value = basic_authorization(&login("Aladdin", "open sesame")).unwrap();
    assert_eq!(value.as_bytes(), b"Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ==");
    assert!(value.is_sensitive());
    for (plain, want) in [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg=="),
        ("fooba", "Zm9vYmE="),
        ("foobar", "Zm9vYmFy"),
        ("\u{3ff}\u{fff}", "z7/gv78="),
    ] {
        assert_eq!(
            &base64(b"", plain.as_bytes())[..],
            want.as_bytes(),
            "{plain}"
        );
    }
}

#[test]
fn client_nonces_are_32_hex_digits_and_differ() {
    let (a, b) = (client_nonce().unwrap(), client_nonce().unwrap());
    assert_ne!(a, b);
    for n in [a, b] {
        assert_eq!(n.len(), 32);
        assert!(n.iter().all(|b| HEX.contains(b)));
    }
}

proptest! {
    /// What the source writes, its own reader reads back: escaping loses and adds nothing.
    #[test]
    fn a_quoted_value_survives_a_round_trip(
        realm in "[ -~\u{e4}\u{20ac}]{0,40}", nonce in "[ -~]{1,40}"
    ) {
        let mut field = Zeroizing::new(b"Digest qop=auth".to_vec());
        quoted(&mut field, ", realm", realm.as_bytes());
        quoted(&mut field, ", nonce", nonce.as_bytes());
        let Ok(Offer::Digest(c)) = select([&field[..]].into_iter(), false) else {
            panic!("no digest")
        };
        prop_assert_eq!(c.realm, realm.as_bytes());
        prop_assert_eq!(c.nonce, nonce.as_bytes());
    }
}
