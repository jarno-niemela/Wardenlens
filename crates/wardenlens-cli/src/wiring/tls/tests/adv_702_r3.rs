//! Adversary round 3 for #702: key files that still hold two keys after the fail-closed count.
//! Synthetic certificates only.

use super::*;

/// The key PEM minus its END line.
fn without_end(key: &str) -> String {
    key.lines()
        .filter(|l| !l.starts_with("-----END "))
        .fold(String::new(), |mut acc, l| {
            acc.push_str(l);
            acc.push('\n');
            acc
        })
}

/// ADR 0009 section 8.3, exactly one key: a first key that lost its END line, then a second key.
/// The PEM parser does not clear its base64 buffer at the second BEGIN line, so both bodies decode
/// as one section (counted 1), and the provider loads the first DER and ignores the trailing one.
#[test]
fn a_key_missing_its_end_line_then_a_second_key_is_refused() {
    let (pki, d) = (Pki::new(), dir());
    let (a, b) = (pki.leaf(), pki.leaf());
    let files = write_pair(d.path(), &a);
    write_file(
        &files.key,
        format!("{}{}", without_end(&a.key_pem), b.key_pem).as_bytes(),
        0o600,
    );
    assert!(
        load(&files).is_err(),
        "two keys in the file, the first loaded"
    );
}

/// Section 8.6: the same file on reload keeps the old pair.
#[test]
fn a_reload_to_a_swallowed_second_key_keeps_the_old_pair() {
    let _serial = SERIAL.blocking_lock();
    let (pki, d) = (Pki::new(), dir());
    let a = pki.leaf();
    let files = write_pair(d.path(), &a);
    let (mut r, config) = reloader(&files);
    let first = served(&pki, &config);
    let next = pki.leaf();
    let other = pki.leaf();
    replace(&files.cert, next.cert_pem.as_bytes(), 0o644);
    replace(
        &files.key,
        format!("{}{}", without_end(&next.key_pem), other.key_pem).as_bytes(),
        0o600,
    );
    assert_eq!(r.check(false), Reload::Failed);
    assert_eq!(served(&pki, &config), first);
}

/// "An encrypted key is a typed error" also for a BEGIN line the parser accepts with spaced
/// closing dashes: the substring check misses it and the plain key beside it loads.
#[test]
fn a_plain_key_beside_a_spaced_dash_encrypted_key_is_refused() {
    let (pki, d) = (Pki::new(), dir());
    let (a, b) = (pki.leaf(), pki.leaf());
    let files = write_pair(d.path(), &a);
    let encrypted = b
        .key_pem
        .replace("PRIVATE KEY", "ENCRYPTED PRIVATE KEY")
        .replacen(
            "ENCRYPTED PRIVATE KEY-----",
            "ENCRYPTED PRIVATE KEY--- --",
            1,
        );
    write_file(
        &files.key,
        format!("{}{encrypted}", a.key_pem).as_bytes(),
        0o600,
    );
    assert!(
        load(&files).is_err(),
        "plain key beside an encrypted key loaded"
    );
}
