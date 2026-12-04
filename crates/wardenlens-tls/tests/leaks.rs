//! SEC-6: a malformed PEM never puts input bytes into an error (round 2 of PR #510). rustls-pki-types' `Display` of a
//! PEM error carries the offending line or the end marker; with newlines flattened that is the whole base64 key. The
//! crate maps each parser error to fixed text, so neither `to_string()` nor `{:?}` of any error shows input.
#![expect(clippy::unwrap_used, reason = "test code")]

mod common;

use common::{NAME, Pki};
use wardenlens_tls::testing::TestClient;
use wardenlens_tls::{ExpectedLeaf, ServerIdentity};

/// The base64 body of the first PEM block, without line breaks, and the same bytes decoded is not needed: the decoded
/// DER is checked through the decimal list of the base64 text's bytes and of every 16-byte window of the PEM text.
fn body(pem: &str) -> String {
    pem.lines()
        .filter(|l| !l.starts_with("-----"))
        .collect::<Vec<_>>()
        .concat()
}

/// Whether `text` shows the input: the base64 body, a 16-character window of it, or the decimal list of a 16-byte
/// window of the input (the `Debug` of a `Vec<u8>`).
fn leaks(text: &str, pem: &str) -> Option<String> {
    let b64 = body(pem);
    if text.contains(&b64) {
        return Some("the whole base64 body".to_owned());
    }
    for w in b64.as_bytes().windows(16) {
        let w = std::str::from_utf8(w).unwrap();
        if text.contains(w) {
            return Some(format!("the base64 window {w}"));
        }
    }
    let bytes = pem.as_bytes();
    for w in bytes.windows(16) {
        let list = w.iter().map(u8::to_string).collect::<Vec<_>>().join(", ");
        if text.contains(&list) {
            return Some(format!("the decimal list {list}"));
        }
    }
    None
}

/// The three malformed shapes of the adversary: all on one line, spaces for newlines, no newline before END.
fn shapes(pem: &str) -> Vec<(&'static str, String)> {
    let b64 = body(pem);
    let label = pem
        .lines()
        .next()
        .unwrap()
        .trim_start_matches("-----BEGIN ")
        .trim_end_matches("-----")
        .to_owned();
    vec![
        (
            "one line",
            format!("-----BEGIN {label}-----{b64}-----END {label}-----"),
        ),
        (
            "spaces",
            format!("-----BEGIN {label}----- {b64} -----END {label}-----\n"),
        ),
        (
            "no newline before END",
            format!("-----BEGIN {label}-----\n{b64}-----END {label}-----\n"),
        ),
        ("no END at all", format!("-----BEGIN {label}-----\n{b64}\n")),
        (
            "garbage line after BEGIN",
            format!("-----BEGIN {label}-----\n{b64}!\n-----END {label}-----\n"),
        ),
    ]
}

#[test]
fn a_malformed_key_pem_never_puts_key_bytes_in_the_error() {
    let leaf = Pki::new().leaf(&[NAME]);
    for (shape, key) in shapes(&leaf.key_pem) {
        let err = ServerIdentity::from_pem(leaf.cert_pem.as_bytes(), key.as_bytes()).unwrap_err();
        for text in [err.to_string(), format!("{err:?}")] {
            assert_eq!(leaks(&text, &leaf.key_pem), None, "{shape}: {text}");
        }
    }
}

#[test]
fn a_malformed_certificate_pem_never_puts_certificate_bytes_in_the_error() {
    let pki = Pki::new();
    let leaf = pki.leaf(&[NAME]);
    // A malformed trust anchor goes through the same parser.
    for (shape, anchor) in shapes(&pki.ca_pem) {
        let err = TestClient::hybrid_first(anchor.as_bytes(), NAME).unwrap_err();
        for text in [err.to_string(), format!("{err:?}")] {
            assert_eq!(leaks(&text, &pki.ca_pem), None, "{shape}: {text}");
        }
    }
    for (shape, cert) in shapes(&leaf.cert_pem) {
        let errors = [
            ServerIdentity::from_pem(cert.as_bytes(), leaf.key_pem.as_bytes())
                .unwrap_err()
                .to_string(),
            format!(
                "{:?}",
                ServerIdentity::from_pem(cert.as_bytes(), leaf.key_pem.as_bytes()).unwrap_err()
            ),
            ExpectedLeaf::from_pem(cert.as_bytes())
                .unwrap_err()
                .to_string(),
            format!("{:?}", ExpectedLeaf::from_pem(cert.as_bytes()).unwrap_err()),
            TestClient::hybrid_first(cert.as_bytes(), NAME)
                .unwrap_err()
                .to_string(),
        ];
        for text in errors {
            assert_eq!(leaks(&text, &leaf.cert_pem), None, "{shape}: {text}");
        }
    }
}

#[test]
fn the_leak_check_itself_can_fail() {
    let leaf = Pki::new().leaf(&[NAME]);
    let b64 = body(&leaf.key_pem);
    assert!(leaks(&format!("bad: {b64}"), &leaf.key_pem).is_some());
    assert!(leaks(&format!("bad: {}", &b64[10..30]), &leaf.key_pem).is_some());
    let list = leaf.key_pem.as_bytes()[..16]
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    assert!(leaks(&format!("bad: [{list}]"), &leaf.key_pem).is_some());
    assert!(leaks("the key pem is malformed", &leaf.key_pem).is_none());
}
