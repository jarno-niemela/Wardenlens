//! Adversary round 2 for #702: the one-key rule (ADR 0009 section 8.3) now counts what the PEM
//! parser yields, but stops counting at the first section that does not parse. The parse that
//! follows takes the first key and never reaches that section, so it does not "report it".
//! Synthetic certificates only.

use super::*;

/// Every `(text, what)` as the key file must not load: each holds two keys (ADR 0009 section
/// 8.3, exactly one). Reports every case that loaded.
fn all_refused(files: &TlsFiles, cases: &[(String, &str)]) {
    let mut loaded = Vec::new();
    for (text, what) in cases {
        write_file(&files.key, text.as_bytes(), 0o600);
        if load(files).is_ok() {
            loaded.push(*what);
        }
    }
    assert!(
        loaded.is_empty(),
        "key files holding two private keys were accepted (exactly one is allowed): {loaded:?}"
    );
}

/// A malformed section between two good keys: the counter breaks at it with a count of 1, the
/// parser takes the first key, and the second key in the file is ignored.
#[test]
fn a_malformed_section_between_two_keys_does_not_hide_the_second_key() {
    let (pki, d) = (Pki::new(), dir());
    let (a, b) = (pki.leaf(), pki.leaf());
    let files = write_pair(d.path(), &a);
    // Control: the first key alone loads.
    write_file(&files.key, a.key_pem.as_bytes(), 0o600);
    load(&files).unwrap();
    let bad_cert = a.cert_pem.replacen("\nMII", "\nM!I", 1);
    assert_ne!(bad_cert, a.cert_pem, "the corruption must apply");
    let cases = [
        (
            format!("{}-----BEGIN CERTIFICATE----\n{}", a.key_pem, b.key_pem),
            "a BEGIN line with four dashes",
        ),
        (
            format!("{}{bad_cert}{}", a.key_pem, b.key_pem),
            "a certificate with a non-base64 byte",
        ),
        (
            format!("{}-----BEGIN PRIVATE KEY----\n{}", a.key_pem, b.key_pem),
            "a stray private-key BEGIN line with four dashes",
        ),
    ];
    all_refused(&files, &cases);
}

/// ADR 0009 section 8.3: "exactly one key" and "an encrypted key is a typed error". A plain key
/// beside an encrypted one (PKCS#8 `ENCRYPTED PRIVATE KEY`, either order, or a legacy
/// `Proc-Type: 4,ENCRYPTED` PKCS#1 block after it) is two keys; the loader takes the plain one.
/// Round 1's line counter refused these; round 2's counter skips the encrypted kinds.
#[test]
fn a_plain_key_beside_an_encrypted_key_is_refused() {
    let (pki, d) = (Pki::new(), dir());
    let (a, b) = (pki.leaf(), pki.leaf());
    let files = write_pair(d.path(), &a);
    let encrypted = b.key_pem.replace("PRIVATE KEY", "ENCRYPTED PRIVATE KEY");
    let mut body = String::new();
    for l in b.key_pem.lines().filter(|l| !l.starts_with("-----")) {
        body.push_str(l);
        body.push('\n');
    }
    let legacy = format!(
        "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\n\
         DEK-Info: AES-128-CBC,00112233445566778899AABBCCDDEEFF\n\n{body}-----END RSA PRIVATE KEY-----\n"
    );
    // Control: an encrypted key alone is the typed error.
    write_file(&files.key, encrypted.as_bytes(), 0o600);
    assert!(
        matches!(
            load(&files),
            Err(TlsFileError::Identity {
                source: TlsPolicyError::EncryptedPrivateKey,
                ..
            })
        ),
        "control: an encrypted key alone is refused as encrypted"
    );
    let cases = [
        (
            format!("{}{encrypted}", a.key_pem),
            "plain then PKCS#8 encrypted",
        ),
        (
            format!("{encrypted}{}", a.key_pem),
            "PKCS#8 encrypted then plain",
        ),
        (
            format!("{}{legacy}", a.key_pem),
            "plain then legacy encrypted",
        ),
    ];
    all_refused(&files, &cases);
}
