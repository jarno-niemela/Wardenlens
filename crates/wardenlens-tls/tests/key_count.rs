//! `private_key_section_count` counts what the PEM parser itself yields (#702): line ends it splits on, spaced closing
//! dashes it skips, and only private-key kinds.
#![expect(
    clippy::unwrap_used,
    dead_code,
    reason = "test code: generated fixtures, a failure is the test failing; the shared fixtures have more than this file uses"
)]

mod common;

use common::{NAME, Pki};
use wardenlens_tls::{ServerIdentity, TlsPolicyError, private_key_section_count};

#[test]
fn the_count_is_the_parsers_whatever_the_line_ends_or_dashes() {
    let pki = Pki::new();
    let (a, b) = (pki.leaf(&[NAME]), pki.leaf(&[NAME]));
    let (one, two) = (a.key_pem.as_str(), b.key_pem.as_str());
    let spaced = |k: &str| k.replacen("PRIVATE KEY-----", "PRIVATE KEY--- --", 1);
    let cases: Vec<(String, usize)> = vec![
        (String::new(), 0),
        ("junk\n".to_owned(), 0),
        (a.cert_pem.clone(), 0),
        (one.to_owned(), 1),
        (format!("{}{one}", a.cert_pem), 1),
        (format!("{one}{two}"), 2),
        (format!("{one}{two}").replace('\n', "\r"), 2),
        (format!("{one}{two}").replace('\n', "\r\n"), 2),
        (format!("{one}{}", two.replace('\n', "\r")), 2),
        (format!("{}{two}", one.replace('\n', "\r")), 2),
        (format!("{one}{}", spaced(two)), 2),
        (format!("{}{two}", spaced(one)), 2),
        (format!("{one}{two}{one}"), 3),
        (
            format!("{one}-----BEGIN JUNK-----\nAAAA\n-----END JUNK-----\n{two}"),
            2,
        ),
        (format!("{one}{}{two}", a.cert_pem), 2),
    ];
    for (text, want) in cases {
        assert_eq!(private_key_section_count(text.as_bytes()).unwrap(), want);
    }
}

#[test]
fn a_key_the_parser_would_load_is_counted_and_an_oversized_input_is_refused() {
    let pki = Pki::new();
    let leaf = pki.leaf(&[NAME]);
    let crlf = leaf.key_pem.replace('\n', "\r\n");
    ServerIdentity::from_pem(leaf.cert_pem.as_bytes(), crlf.as_bytes()).unwrap();
    assert_eq!(private_key_section_count(crlf.as_bytes()).unwrap(), 1);
    let big = vec![b'a'; 64 * 1024 + 1];
    assert!(matches!(
        private_key_section_count(&big),
        Err(TlsPolicyError::PemTooLarge { .. })
    ));
}

/// The expected refusal of one row: the encrypted variant, or `BadPrivateKeyPem` with exactly this fixed text.
enum Want {
    Encrypted,
    Cause(&'static str),
}

const NO_END: &str = "a pem section has no end marker line";
const BAD_START: &str = "a pem section start line is malformed";
const BAD_B64: &str = "a pem section is not valid base64";
const AFTER_KEY: &str = "a private key section has data after the key";
const OPEN: &str = "a pem section starts before the previous one ends";
const UNKNOWN_LABEL: &str = "a pem section has an unsupported private key label";

/// The base64 lines of a PEM block, without the BEGIN and END lines.
fn body_of(pem: &str) -> String {
    pem.lines()
        .filter(|l| !l.starts_with("-----"))
        .fold(String::new(), |mut acc, l| {
            acc.push_str(l);
            acc.push('\n');
            acc
        })
}

/// A key PEM minus its END line, so the next BEGIN line opens inside the open section.
fn without_end_line(pem: &str) -> String {
    pem.lines()
        .filter(|l| !l.starts_with("-----END "))
        .fold(String::new(), |mut acc, l| {
            acc.push_str(l);
            acc.push('\n');
            acc
        })
}

/// The rows of the fail-closed table: input text, the expected refusal, and what the row is.
#[expect(
    clippy::too_many_lines,
    reason = "a fixture table, one short row per refusal"
)]
fn refusal_cases() -> Vec<(String, Want, &'static str)> {
    let pki = Pki::new();
    let (a, b) = (pki.leaf(&[NAME]), pki.leaf(&[NAME]));
    let (one, two) = (a.key_pem.as_str(), b.key_pem.as_str());
    let encrypted = two.replace("PRIVATE KEY", "ENCRYPTED PRIVATE KEY");
    let spaced_encrypted = encrypted.replacen(
        "ENCRYPTED PRIVATE KEY-----",
        "ENCRYPTED PRIVATE KEY--- --",
        1,
    );
    let relabel = |label: &str| {
        let upper = format!("{label} PRIVATE KEY");
        two.replace("PRIVATE KEY", &upper).replace("  ", " ")
    };
    let openssh = format!(
        "-----BEGIN OPENSSH PRIVATE KEY-----\n{}-----END OPENSSH PRIVATE KEY-----\n",
        body_of(two)
    );
    let dsa = relabel("DSA");
    let body = body_of(two);
    let legacy = format!(
        "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\n\
         DEK-Info: AES-128-CBC,00112233445566778899AABBCCDDEEFF\n\n{body}-----END RSA PRIVATE KEY-----\n"
    );
    let bad_cert = a.cert_pem.replacen("\nMII", "\nM!I", 1);
    assert_ne!(bad_cert, a.cert_pem);
    let lower_encrypted = two.replace("PRIVATE KEY", "encrypted private key");
    let lower_plain = two.replace("PRIVATE KEY", "private key");
    // Key A with its END line missing, then a complete key B: the parser keeps A's base64 and appends B's.
    let a_no_end = without_end_line(one);
    // One section whose base64 is A then B (a 138-byte P-256 key has no base64 padding to break the join).
    let single_glued = format!(
        "-----BEGIN PRIVATE KEY-----\n{}{}-----END PRIVATE KEY-----\n",
        body_of(one),
        body_of(two)
    );
    let (b_open, a_open) = (without_end_line(two), without_end_line(one));
    let followers = [
        (
            "an unknown label",
            "-----BEGIN X-----\n-----END X-----\n".to_owned(),
        ),
        (
            "PUBLIC KEY",
            "-----BEGIN PUBLIC KEY-----\n-----END PUBLIC KEY-----\n".to_owned(),
        ),
        ("CERTIFICATE", a.cert_pem.clone()),
    ];
    let mut rows: Vec<(String, Want, &'static str)> = Vec::new();
    for (name, next) in &followers {
        // Leaked names are fine in a test fixture table.
        let second_open: &'static str =
            Box::leak(format!("second key without END, then {name}").into_boxed_str());
        let first_open: &'static str =
            Box::leak(format!("first key without END, then {name}, then a key").into_boxed_str());
        rows.push((
            format!("{one}{b_open}{next}"),
            Want::Cause(OPEN),
            second_open,
        ));
        rows.push((
            format!("{a_open}{next}{two}"),
            Want::Cause(OPEN),
            first_open,
        ));
    }
    // The rule is for every label, not only key labels.
    rows.push((
        "-----BEGIN X-----\nAAAA\n-----BEGIN Y-----\n-----END Y-----\n".to_owned(),
        Want::Cause(OPEN),
        "open unknown section, then another section",
    ));
    // A space run or a case change in a private-key label is refused beside a plain key.
    for label in [
        "PRIVATE  KEY",
        "ENCRYPTED PRIVATE  KEY",
        "private  key",
        "EC  PRIVATE KEY",
    ] {
        let section = format!("-----BEGIN {label}-----\nAAAA\n-----END {label}-----\n");
        let want = if label.starts_with("ENCRYPTED") {
            Want::Encrypted
        } else {
            Want::Cause(UNKNOWN_LABEL)
        };
        let what: &'static str = Box::leak(format!("plain key beside {label:?}").into_boxed_str());
        rows.push((format!("{one}{section}"), want, what));
    }
    let mut table = vec![
        (
            format!("{one}-----BEGIN CERTIFICATE----\n{two}"),
            Want::Cause(BAD_START),
            "bad start line",
        ),
        (
            format!("{one}-----BEGIN PRIVATE KEY----\n{two}"),
            Want::Cause(BAD_START),
            "bad key start line",
        ),
        (
            format!("{one}{bad_cert}{two}"),
            Want::Cause(BAD_B64),
            "bad base64 certificate",
        ),
        (
            format!("{one}-----BEGIN PRIVATE KEY-----\n!!!!\n-----END PRIVATE KEY-----\n{two}"),
            Want::Cause(BAD_B64),
            "bad base64 key",
        ),
        (
            format!("{one}-----BEGIN PRIVATE KEY-----\nAAAA\n"),
            Want::Cause(NO_END),
            "unterminated section",
        ),
        (encrypted.clone(), Want::Encrypted, "encrypted alone"),
        (
            format!("{one}{encrypted}"),
            Want::Encrypted,
            "plain then encrypted",
        ),
        (
            format!("{encrypted}{one}"),
            Want::Encrypted,
            "encrypted then plain",
        ),
        (
            format!("{one}{spaced_encrypted}"),
            Want::Encrypted,
            "plain then spaced-dash encrypted",
        ),
        (
            format!("{spaced_encrypted}{one}"),
            Want::Encrypted,
            "spaced-dash encrypted then plain",
        ),
        (
            format!("{one}{lower_encrypted}"),
            Want::Encrypted,
            "plain then lowercase encrypted label (refused as encrypted: the search ignores case)",
        ),
        (
            format!("{one}{legacy}"),
            Want::Encrypted,
            "plain then legacy encrypted",
        ),
        (legacy.clone(), Want::Encrypted, "legacy encrypted alone"),
        (
            format!("{one}{openssh}"),
            Want::Cause(UNKNOWN_LABEL),
            "plain then OpenSSH",
        ),
        (
            format!("{openssh}{one}"),
            Want::Cause(UNKNOWN_LABEL),
            "OpenSSH then plain",
        ),
        (
            format!("{one}{dsa}"),
            Want::Cause(UNKNOWN_LABEL),
            "plain then DSA",
        ),
        (
            format!("{dsa}{one}"),
            Want::Cause(UNKNOWN_LABEL),
            "DSA then plain",
        ),
        (
            format!("{one}{lower_plain}"),
            Want::Cause(UNKNOWN_LABEL),
            "plain then lowercase private key label",
        ),
        (
            format!("{a_no_end}{two}"),
            Want::Cause(OPEN),
            "key without END line, then a second key",
        ),
        (
            single_glued,
            Want::Cause(AFTER_KEY),
            "one section holding two keys",
        ),
    ];
    table.append(&mut rows);
    table
}

/// Files real tools write stay one key: every section is closed before the next `BEGIN`, whatever the text between
/// sections or the end-line spelling (trailing spaces, CRLF, more than five closing dashes).
#[test]
fn closed_sections_and_text_between_them_are_not_an_open_section() {
    let pki = Pki::new();
    let a = pki.leaf(&[NAME]);
    let k = a.key_pem.as_str();
    for (what, text) in [
        (
            "ec parameters, key, pkey -text",
            format!(
                "-----BEGIN EC PARAMETERS-----\nBggqhkjOPQMBBw==\n-----END EC PARAMETERS-----\n{k}Private-Key: (256 bit)\n"
            ),
        ),
        ("cert, key", format!("{}{k}", a.cert_pem)),
        ("key, cert", format!("{k}{}", a.cert_pem)),
        (
            "end line with trailing spaces",
            k.replace("KEY-----\n", "KEY----- \n"),
        ),
        (
            "end line with extra dashes",
            k.replace("END PRIVATE KEY-----", "END PRIVATE KEY-------"),
        ),
        (
            "end line with trailing spaces, then a certificate",
            format!("{}{}", k.replace("KEY-----\n", "KEY----- \n"), a.cert_pem),
        ),
        (
            "end line with extra dashes, then a certificate",
            format!(
                "{}{}",
                k.replace("END PRIVATE KEY-----", "END PRIVATE KEY-------"),
                a.cert_pem
            ),
        ),
        (
            "crlf, then a certificate",
            format!("{}{}", k.replace('\n', "\r\n"), a.cert_pem),
        ),
        ("crlf", k.replace('\n', "\r\n")),
    ] {
        assert_eq!(
            private_key_section_count(text.as_bytes()).unwrap(),
            1,
            "{what}"
        );
    }
}

/// Fail closed (#702 rounds 3 and 4): a section the parser cannot read anywhere in the file, even after a good key,
/// an encrypted key anywhere (beside a plain key or not), a private-key label the parser skips, and a key section
/// with data after the key each refuse the file with a typed error. Every row pins the exact error kind and, for
/// `BadPrivateKeyPem`, the exact fixed text: that text is a constant of the crate, so it carries no key bytes.
#[test]
fn a_section_that_does_not_parse_or_an_encrypted_key_refuses_the_file() {
    for (text, want, what) in refusal_cases() {
        match (private_key_section_count(text.as_bytes()), want) {
            (Err(TlsPolicyError::EncryptedPrivateKey), Want::Encrypted) => {}
            (Err(TlsPolicyError::BadPrivateKeyPem { cause }), Want::Cause(expected)) => {
                assert_eq!(cause, expected, "{what}");
            }
            (other, _) => panic!("{what}: unexpected {other:?}"),
        }
    }
}

/// The glued shapes are not only counted wrong: the loader really would take the first key (the reason for the
/// check), so the file must never reach it as a one-key file.
#[test]
fn a_glued_second_key_would_load_unseen_without_the_check() {
    let pki = Pki::new();
    let (a, b) = (pki.leaf(&[NAME]), pki.leaf(&[NAME]));
    let glued = format!(
        "-----BEGIN PRIVATE KEY-----\n{}{}-----END PRIVATE KEY-----\n",
        body_of(&a.key_pem),
        body_of(&b.key_pem)
    );
    assert!(ServerIdentity::from_pem(a.cert_pem.as_bytes(), glued.as_bytes()).is_ok());
    assert!(matches!(
        private_key_section_count(glued.as_bytes()),
        Err(TlsPolicyError::BadPrivateKeyPem { .. })
    ));
}
