//! Adversary round 1 for #702: the loader's one-key rule (ADR 0009 section 8.3) against the PEM
//! parser it guards, and the rule on reload (section 8.6). Synthetic certificates only.

use super::*;

/// Asserts `text` as the key file is refused with `KeyCount`, after checking that the parser
/// alone takes `alone` (the first key, in the same spelling) as a key: the counter must see every
/// block the parser would.
fn refused_as_two_keys(files: &TlsFiles, alone: &str, text: &str) {
    write_file(&files.key, alone.as_bytes(), 0o600);
    load(files).expect("control: the parser takes this spelling of the key");
    write_file(&files.key, text.as_bytes(), 0o600);
    match load(files) {
        Err(TlsFileError::KeyCount { found, .. }) => assert!(found >= 2, "{found}"),
        Ok(_) => panic!(
            "a key file holding two private keys was accepted (ADR 0009 section 8.3: exactly one)"
        ),
        Err(other) => panic!("expected KeyCount, got {other}"),
    }
}

/// The PEM parser splits lines on `\r` as well as `\n` (the parser's slice iterator): a key
/// file whose lines end in a bare CR (classic Mac line ends, or a tool that wrote them) holds two
/// keys for the parser, which takes the first. The counter uses the parser's own line splitting
/// and must still see two.
#[test]
fn a_two_key_file_with_bare_cr_line_ends_is_refused() {
    let (pki, d) = (Pki::new(), dir());
    let (a, b) = (pki.leaf(), pki.leaf());
    let files = write_pair(d.path(), &a);
    let cr = |s: &str| s.replace('\n', "\r");
    refused_as_two_keys(
        &files,
        &cr(&a.key_pem),
        &format!("{}{}", cr(&a.key_pem), cr(&b.key_pem)),
    );
}

/// The parser accepts a BEGIN line whose trailing five dashes are interrupted by spaces (it counts
/// dashes from the end, skipping blanks): `-----BEGIN PRIVATE KEY--- --` is a private-key block
/// to it. A second key spelled that way must be counted.
#[test]
fn a_second_key_whose_begin_line_has_spaced_dashes_is_refused() {
    let (pki, d) = (Pki::new(), dir());
    let (a, b) = (pki.leaf(), pki.leaf());
    let files = write_pair(d.path(), &a);
    let odd = |s: &str| {
        s.replace(
            "-----BEGIN PRIVATE KEY-----",
            "-----BEGIN PRIVATE KEY--- --",
        )
    };
    // The odd spelling first (the parser takes it), the normal one second.
    refused_as_two_keys(
        &files,
        &odd(&a.key_pem),
        &format!("{}{}", odd(&a.key_pem), b.key_pem),
    );
}

/// Section 8.6 with 8.3: a reload to a key file that holds two keys is refused and the old pair
/// stays served, whether the first key matches the certificate on disk (only the key file
/// changed) or a whole new pair arrives with a second key after its own.
#[test]
fn a_reload_to_a_key_file_with_two_keys_keeps_the_old_pair() {
    let _serial = SERIAL.blocking_lock();
    let (pki, d) = (Pki::new(), dir());
    let a = pki.leaf();
    let files = write_pair(d.path(), &a);
    let (mut r, config) = reloader(&files);
    let first = served(&pki, &config);
    let other = pki.leaf();
    // Same certificate; a second key appended to the key file.
    replace(
        &files.key,
        format!("{}{}", a.key_pem, other.key_pem).as_bytes(),
        0o600,
    );
    assert_eq!(r.check(false), Reload::Failed);
    assert_eq!(r.check(true), Reload::Failed);
    assert_eq!(served(&pki, &config), first);
    // A new pair whose key file carries the old key after the new one.
    let next = pki.leaf();
    replace(&files.cert, next.cert_pem.as_bytes(), 0o644);
    replace(
        &files.key,
        format!("{}{}", next.key_pem, a.key_pem).as_bytes(),
        0o600,
    );
    assert_eq!(r.check(false), Reload::Failed);
    assert_eq!(served(&pki, &config), first);
    // Made one key: the next poll takes it.
    replace(&files.key, next.key_pem.as_bytes(), 0o600);
    assert_eq!(r.check(false), Reload::Reloaded);
    assert_ne!(served(&pki, &config), first);
}

/// The refusal's text names the path and the count and carries no byte of either key, also for
/// the bare-CR spelling (where a line-based check could echo a whole "line").
#[test]
fn the_key_count_error_carries_no_key_material() {
    let (pki, d) = (Pki::new(), dir());
    let (a, b) = (pki.leaf(), pki.leaf());
    let files = write_pair(d.path(), &a);
    for text in [
        format!("{}{}", a.key_pem, b.key_pem),
        format!("{}\r\n{}", a.key_pem.replace('\n', "\r\n"), b.key_pem),
    ] {
        write_file(&files.key, text.as_bytes(), 0o600);
        let Err(e) = load(&files) else {
            panic!("two keys accepted");
        };
        let said = format!("{e} {e:?} {}", chain(&e));
        for key in [&a.key_pem, &b.key_pem] {
            for line in key.lines().filter(|l| !l.starts_with("-----")) {
                assert!(!said.contains(line), "key material in the error: {said}");
            }
        }
    }
}
