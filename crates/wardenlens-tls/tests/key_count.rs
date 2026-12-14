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
