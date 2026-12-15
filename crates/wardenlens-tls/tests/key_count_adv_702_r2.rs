//! Adversary round 2 for #702: `private_key_section_count` against the parser it mirrors. Its doc
//! says counting stops at the first section that does not parse because "the parse itself reports
//! it"; but the parse (`ServerIdentity::from_pem`) takes the first key and never reaches a broken
//! section after it, so a second key behind one is neither counted nor reported.
#![expect(
    clippy::unwrap_used,
    dead_code,
    reason = "test code: generated fixtures; the shared fixtures have more than this file uses"
)]

mod common;

use common::{NAME, Pki};
use wardenlens_tls::{ServerIdentity, private_key_section_count};

#[test]
fn a_broken_section_after_the_first_key_does_not_hide_a_second_key() {
    let pki = Pki::new();
    let (a, b) = (pki.leaf(&[NAME]), pki.leaf(&[NAME]));
    let (one, two) = (a.key_pem.as_str(), b.key_pem.as_str());
    let mut missed = Vec::new();
    for sep in [
        "-----BEGIN CERTIFICATE----\n",
        "-----BEGIN PRIVATE KEY----\n",
        "-----BEGIN CERTIFICATE-----\nM!I\n-----END CERTIFICATE-----\n",
    ] {
        let text = format!("{one}{sep}{two}");
        // The parse succeeds on the first key: nothing reports the broken section.
        ServerIdentity::from_pem(a.cert_pem.as_bytes(), text.as_bytes()).unwrap();
        // So the count must see the second key (or refuse the input).
        if let Ok(n) = private_key_section_count(text.as_bytes())
            && n < 2
        {
            missed.push((sep, n));
        }
    }
    assert!(missed.is_empty(), "two-key files counted short: {missed:?}");
}
