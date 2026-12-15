//! Adversary round 1 for #295: the loader's one-key rule (ADR 0009 section 8.3) and reloads
//! refused by the loader's file rules (section 8.6). Synthetic certificates only.

use super::*;

/// ADR 0009 section 8.3: the key file holds **exactly one key**. A second key after the matching
/// one must be refused, not silently ignored.
#[test]
fn a_key_file_with_two_private_keys_is_refused() {
    let (pki, d) = (Pki::new(), dir());
    let (a, b) = (pki.leaf(), pki.leaf());
    let files = write_pair(d.path(), &a);
    let two = format!("{}{}", a.key_pem, b.key_pem);
    write_file(&files.key, two.as_bytes(), 0o600);
    let loaded = load(&files);
    assert!(
        loaded.is_err(),
        "a key file holding two private keys was accepted (ADR 0009 section 8.3: exactly one key)"
    );
}

/// A certificate replaced by a symlink to a valid new pair between two polls: the loader's
/// final-component symlink rule refuses the reload and the old certificate stays.
#[test]
fn a_certificate_swapped_for_a_symlink_between_polls_is_not_reloaded() {
    let _serial = SERIAL.blocking_lock();
    let (pki, d) = (Pki::new(), dir());
    let files = write_pair(d.path(), &pki.leaf());
    let (mut r, config) = reloader(&files);
    let first = served(&pki, &config);
    let next = pki.leaf();
    let real = d.path().join("real-cert.pem");
    write_file(&real, next.cert_pem.as_bytes(), 0o644);
    fs::remove_file(&files.cert).unwrap();
    symlink(&real, &files.cert).unwrap();
    replace(&files.key, next.key_pem.as_bytes(), 0o600);
    assert_eq!(r.check(false), Reload::Failed);
    assert_eq!(r.check(true), Reload::Failed);
    assert_eq!(served(&pki, &config), first);
    // The key as a symlink too (the certificate a real file again).
    replace(&files.cert, next.cert_pem.as_bytes(), 0o644);
    let real_key = d.path().join("real-key.pem");
    write_file(&real_key, next.key_pem.as_bytes(), 0o600);
    fs::remove_file(&files.key).unwrap();
    symlink(&real_key, &files.key).unwrap();
    assert_eq!(r.check(false), Reload::Failed);
    assert_eq!(served(&pki, &config), first);
    // Made real: the next poll takes it.
    fs::remove_file(&files.key).unwrap();
    write_file(&files.key, next.key_pem.as_bytes(), 0o600);
    assert_eq!(r.check(false), Reload::Reloaded);
    assert_ne!(served(&pki, &config), first);
}

/// A new, matching pair whose key is world-readable, and one whose certificate is over the cap:
/// both refused on reload; the old certificate stays.
#[test]
fn a_new_pair_with_an_open_key_or_an_oversized_chain_is_not_reloaded() {
    let _serial = SERIAL.blocking_lock();
    let (pki, d) = (Pki::new(), dir());
    let files = write_pair(d.path(), &pki.leaf());
    let (mut r, config) = reloader(&files);
    let first = served(&pki, &config);
    let next = pki.leaf();
    replace(&files.cert, next.cert_pem.as_bytes(), 0o644);
    replace(&files.key, next.key_pem.as_bytes(), 0o644);
    assert_eq!(r.check(false), Reload::Failed);
    assert_eq!(served(&pki, &config), first);
    let mut big = next.cert_pem.clone().into_bytes();
    big.resize(usize::try_from(MAX_CERT_BYTES).unwrap() + 1, b'\n');
    replace(&files.cert, &big, 0o644);
    replace(&files.key, next.key_pem.as_bytes(), 0o600);
    assert_eq!(r.check(false), Reload::Failed);
    assert_eq!(served(&pki, &config), first);
}

/// Rapid SIGHUPs with nothing changed: every one reloads the same identity, none fails, and the
/// next poll is quiet.
#[test]
fn rapid_hangups_are_idempotent() {
    let _serial = SERIAL.blocking_lock();
    let (pki, d) = (Pki::new(), dir());
    let files = write_pair(d.path(), &pki.leaf());
    let (mut r, config) = reloader(&files);
    let first = served(&pki, &config);
    for _ in 0..50 {
        assert_eq!(r.check(true), Reload::Reloaded);
    }
    assert_eq!(r.check(false), Reload::Unchanged);
    assert_eq!(served(&pki, &config), first);
}
