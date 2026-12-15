//! Adversary round 4 for #702: a key that lost its END line still hides beside another key when
//! any other section follows it. Synthetic certificates only.

use super::*;

/// The base64 body of a key PEM, under a BEGIN line and with no END line.
fn open_section(key: &str) -> String {
    key.lines()
        .filter(|l| !l.starts_with("-----END "))
        .fold(String::new(), |mut acc, l| {
            acc.push_str(l);
            acc.push('\n');
            acc
        })
}

/// ADR 0009 section 8.3, exactly one key: the second key lost its END line and an empty section
/// follows. The parser moves the open buffer into that section (cleared for an unknown label), so
/// the count is 1 and the first key loads although the file has two `BEGIN PRIVATE KEY` lines.
#[test]
fn a_second_key_missing_its_end_line_before_another_section_is_refused() {
    let (pki, d) = (Pki::new(), dir());
    let (a, b) = (pki.leaf(), pki.leaf());
    let files = write_pair(d.path(), &a);
    write_file(
        &files.key,
        format!(
            "{}{}-----BEGIN X-----\n-----END X-----\n",
            a.key_pem,
            open_section(&b.key_pem)
        )
        .as_bytes(),
        0o600,
    );
    assert!(
        load(&files).is_err(),
        "two keys in the file, the first loaded"
    );
}

/// Section 8.6: the same shape on reload (here the first key is the open one, the second loads)
/// keeps the old pair.
#[test]
fn a_reload_to_a_key_file_with_a_dropped_open_key_keeps_the_old_pair() {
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
        format!(
            "{}-----BEGIN X-----\n-----END X-----\n{}",
            open_section(&other.key_pem),
            next.key_pem
        )
        .as_bytes(),
        0o600,
    );
    assert_eq!(r.check(false), Reload::Failed);
    assert_eq!(served(&pki, &config), first);
}
