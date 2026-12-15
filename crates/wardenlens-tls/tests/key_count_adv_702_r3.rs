//! Adversary round 3 for #702: the fail-closed `private_key_section_count`. A key file must
//! hold exactly one key, and an encrypted key anywhere refuses it (ADR 0009 section 8.3).
#![expect(
    clippy::unwrap_used,
    clippy::format_collect,
    clippy::match_same_arms,
    dead_code,
    reason = "test code: generated fixtures; the shared fixtures have more than this file uses; kept adversary test, lint-only edit"
)]

mod common;

use common::{NAME, Pki};
use wardenlens_tls::{ServerIdentity, TlsPolicyError, private_key_section_count};

/// The key file minus its END line, so the next BEGIN line opens inside the open section.
fn without_end(key: &str) -> String {
    key.lines()
        .filter(|l| !l.starts_with("-----END "))
        .fold(String::new(), |mut acc, l| {
            acc.push_str(l);
            acc.push('\n');
            acc
        })
}

/// A file whose first key has lost its END line: the parser's BEGIN line resets the label but not
/// the base64 buffer, so both bodies decode into one "section" (counted 1). If the provider takes
/// the first DER and ignores the trailing bytes, the file holds two keys and loads one.
#[test]
fn a_key_without_an_end_line_does_not_swallow_a_second_key_into_a_load() {
    let pki = Pki::new();
    let (a, b) = (pki.leaf(&[NAME]), pki.leaf(&[NAME]));
    let text = format!("{}{}", without_end(&a.key_pem), b.key_pem);
    let count = private_key_section_count(text.as_bytes());
    let loaded = ServerIdentity::from_pem(a.cert_pem.as_bytes(), text.as_bytes());
    assert!(
        !(matches!(count, Ok(1)) && loaded.is_ok()),
        "two keys, counted {count:?}, and the first loads"
    );
}

/// The encrypted check is a substring search for the exact OpenSSL line; the parser also accepts
/// a BEGIN line with spaced closing dashes (it skips the section as an unknown label). A plain key
/// beside such an encrypted key must still be refused.
#[test]
fn an_encrypted_key_with_spaced_dashes_beside_a_plain_key_is_refused() {
    let pki = Pki::new();
    let (a, b) = (pki.leaf(&[NAME]), pki.leaf(&[NAME]));
    let encrypted = b
        .key_pem
        .replace("PRIVATE KEY", "ENCRYPTED PRIVATE KEY")
        .replacen(
            "ENCRYPTED PRIVATE KEY-----",
            "ENCRYPTED PRIVATE KEY--- --",
            1,
        );
    let mut accepted = Vec::new();
    for (what, text) in [
        ("plain then encrypted", format!("{}{encrypted}", a.key_pem)),
        ("encrypted then plain", format!("{encrypted}{}", a.key_pem)),
    ] {
        let count = private_key_section_count(text.as_bytes());
        let loaded = ServerIdentity::from_pem(a.cert_pem.as_bytes(), text.as_bytes());
        if !matches!(count, Err(TlsPolicyError::EncryptedPrivateKey)) && loaded.is_ok() {
            accepted.push((what, count));
        }
    }
    assert!(
        accepted.is_empty(),
        "loaded beside an encrypted key: {accepted:?}"
    );
}

/// Legacy `Proc-Type` headers with other spacing are refused one way or another (the header line
/// is not base64): never counted as a loadable single key.
#[test]
fn legacy_encrypted_header_variants_are_refused() {
    let pki = Pki::new();
    let (a, b) = (pki.leaf(&[NAME]), pki.leaf(&[NAME]));
    let body: String = b
        .key_pem
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .map(|l| format!("{l}\n"))
        .collect();
    let mut accepted = Vec::new();
    for header in [
        "Proc-Type: 4,ENCRYPTED",
        "Proc-Type:4,ENCRYPTED",
        "Proc-Type: 4, ENCRYPTED",
        "proc-type: 4,encrypted",
        "Proc-Type:\t4,ENCRYPTED",
    ] {
        let legacy = format!(
            "-----BEGIN RSA PRIVATE KEY-----\n{header}\n\
             DEK-Info: AES-128-CBC,00112233445566778899AABBCCDDEEFF\n\n{body}-----END RSA PRIVATE KEY-----\n"
        );
        for text in [
            format!("{}{legacy}", a.key_pem),
            format!("{legacy}{}", a.key_pem),
            format!("{}{legacy}", a.key_pem).replace('\n', "\r"),
        ] {
            if let Ok(n) = private_key_section_count(text.as_bytes()) {
                accepted.push((header, n));
            }
        }
    }
    assert!(accepted.is_empty(), "counted, not refused: {accepted:?}");
}

/// Whenever the count says exactly one, the key that loads is the one in the file's only
/// counted section: a key-free prefix (comments, unknown labels, certificates) cannot hide a key.
#[test]
fn unknown_labels_and_comments_never_hide_a_second_key() {
    let pki = Pki::new();
    let (a, b) = (pki.leaf(&[NAME]), pki.leaf(&[NAME]));
    let one = a.key_pem.as_str();
    let two = b.key_pem.as_str();
    let two_body: String = two
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .map(|l| format!("{l}\n"))
        .collect();
    let mut wrong = Vec::new();
    for (what, text) in [
        (
            "key inside an unknown label",
            format!("{one}-----BEGIN JUNK-----\n{two}-----END JUNK-----\n"),
        ),
        (
            "key body under an unknown label",
            format!(
                "{one}-----BEGIN OPENSSH PRIVATE KEY-----\n{two_body}-----END OPENSSH PRIVATE KEY-----\n"
            ),
        ),
        (
            "lowercase label",
            format!("{one}{}", two.replace("PRIVATE KEY", "private key")),
        ),
        ("comment lines", format!("# {two}{one}")),
        (
            "end with trailing text",
            format!(
                "{one}{}",
                two.replace("-----END PRIVATE KEY-----", "-----END PRIVATE KEY-----junk")
            ),
        ),
    ] {
        match private_key_section_count(text.as_bytes()) {
            Ok(1) => {
                // Must be key a that loads, and the second key must not be a key the parser saw.
                if ServerIdentity::from_pem(b.cert_pem.as_bytes(), text.as_bytes()).is_ok() {
                    wrong.push((what, "second key loads"));
                }
            }
            Ok(n) if n != 1 => {}
            Err(_) => {}
            Ok(_) => {}
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// Errors from the count never carry key bytes, whatever the malformed input.
#[test]
fn count_errors_carry_no_key_material() {
    let pki = Pki::new();
    let a = pki.leaf(&[NAME]);
    let flat = a.key_pem.replace('\n', "");
    let body_line = a.key_pem.lines().nth(1).unwrap().to_owned();
    for text in [
        flat.clone(),
        format!("{}-----BEGIN PRIVATE KEY----\n", a.key_pem),
        format!("-----BEGIN PRIVATE KEY-----\n{body_line}\n"),
        format!("-----BEGIN PRIVATE KEY-----\n{body_line}!\n-----END PRIVATE KEY-----\n"),
    ] {
        if let Err(e) = private_key_section_count(text.as_bytes()) {
            let shown = format!("{e} {e:?}");
            assert!(!shown.contains(&body_line[..16]), "leak: {shown}");
        }
    }
}
