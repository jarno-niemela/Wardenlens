//! Adversary round 5 for #702: `private_key_section_count` against an independent line oracle, over every
//! arrangement of a small fragment alphabet (BEGIN and END lines of key and non-key labels, malformed
//! dash counts, two key bodies) and three line-end styles. A key file must hold exactly one key
//! (ADR 0009 section 8.3); whatever the count accepts, the oracle must agree it is exactly that many keys.
#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    clippy::as_conversions,
    clippy::many_single_char_names,
    clippy::single_match_else,
    clippy::too_many_lines,
    dead_code,
    reason = "test code: a fragment enumerator and a deterministic generator; the shared fixtures have more than this file uses"
)]

mod common;

use common::{NAME, Pki};
use wardenlens_tls::{ServerIdentity, private_key_section_count};

/// One line (or block of lines) of a generated file, and what the oracle knows about it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Frag {
    /// A section start the parser accepts, with the given label (`key`: one of the three key kinds).
    Begin { label: &'static str, key: bool },
    /// A line the parser treats as the END of `label` and nothing else.
    End(&'static str),
    /// Base64 body lines of key 0 or key 1.
    Body(usize),
    /// A line that starts `-----BEGIN ` with a dash count the parser refuses.
    BadBegin,
    /// A line that looks like an END but is not one by the parser's rule (it is data).
    NotEnd,
    /// A BEGIN line whose label names a private key the parser skips and the count must refuse.
    RefusedLabel,
}

const ALPHABET: [(&str, Frag); 15] = [
    (
        "-----BEGIN PRIVATE KEY-----",
        Frag::Begin {
            label: "PRIVATE KEY",
            key: true,
        },
    ),
    ("-----END PRIVATE KEY-----", Frag::End("PRIVATE KEY")),
    ("", Frag::Body(0)),
    ("", Frag::Body(1)),
    (
        "-----BEGIN X-----",
        Frag::Begin {
            label: "X",
            key: false,
        },
    ),
    ("-----END X-----", Frag::End("X")),
    (
        "-----BEGIN PRIVATE KEY--- --",
        Frag::Begin {
            label: "PRIVATE KEY",
            key: true,
        },
    ),
    (
        "-----END PRIVATE KEY----- trailing",
        Frag::End("PRIVATE KEY"),
    ),
    ("-----END PRIVATE KEY----", Frag::NotEnd),
    (
        "-----BEGIN CERTIFICATE-----",
        Frag::Begin {
            label: "CERTIFICATE",
            key: false,
        },
    ),
    ("-----END CERTIFICATE-----", Frag::End("CERTIFICATE")),
    ("-----BEGIN PRIVATE KEY----", Frag::BadBegin),
    ("-----BEGIN private  key-----", Frag::RefusedLabel),
    (
        "-----BEGIN EC PRIVATE KEY-----",
        Frag::Begin {
            label: "EC PRIVATE KEY",
            key: true,
        },
    ),
    ("-----END PRIVATE KEYS-----", Frag::NotEnd),
];

/// What a strict reader would say. `Refuse`: the arrangement is ambiguous about keys (a section opened
/// inside another, a bad start line, a refused label, a key section without exactly one body, an
/// unterminated section, stray lines inside a key section). `Keys(n, lenient)`: n well-formed key
/// sections; `lenient` when a non-key section holds data the parser may refuse (then refusing is fine,
/// but accepting must still count n).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Refuse,
    Keys(usize, bool),
}

fn oracle(frags: &[usize]) -> Verdict {
    let mut open: Option<(&str, bool, usize)> = None;
    let (mut keys, mut lenient) = (0, false);
    for &i in frags {
        match ALPHABET[i].1 {
            Frag::Begin { label, key } => {
                if open.is_some() {
                    return Verdict::Refuse;
                }
                open = Some((label, key, 0));
            }
            Frag::End(label) => match open {
                Some((open_label, key, bodies)) if open_label == label => {
                    if key {
                        if bodies != 1 {
                            return Verdict::Refuse;
                        }
                        keys += 1;
                    }
                    open = None;
                }
                Some((_, true, _)) => return Verdict::Refuse,
                Some((_, false, _)) => lenient = true,
                None => {}
            },
            Frag::Body(_) => {
                if let Some((_, key, bodies)) = open.as_mut() {
                    *bodies += 1;
                    if !*key {
                        lenient = true;
                    }
                }
            }
            Frag::BadBegin | Frag::RefusedLabel => return Verdict::Refuse,
            Frag::NotEnd => match open {
                Some((_, true, _)) => return Verdict::Refuse,
                Some((_, false, _)) => lenient = true,
                None => {}
            },
        }
    }
    if open.is_some() {
        return Verdict::Refuse;
    }
    Verdict::Keys(keys, lenient)
}

fn render(frags: &[usize], bodies: [&str; 2], eol: &str) -> String {
    let mut out = String::new();
    for &i in frags {
        match ALPHABET[i].1 {
            Frag::Body(k) => {
                for line in bodies[k].lines() {
                    out.push_str(line);
                    out.push_str(eol);
                }
            }
            _ => {
                out.push_str(ALPHABET[i].0);
                out.push_str(eol);
            }
        }
    }
    out
}

fn body(pem: &str) -> String {
    pem.lines()
        .filter(|l| !l.starts_with("-----"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Checks one arrangement; returns a description of the disagreement, if any.
fn check(frags: &[usize], bodies: [&str; 2], eol: &str) -> Option<String> {
    let text = render(frags, bodies, eol);
    let got = private_key_section_count(text.as_bytes());
    let want = oracle(frags);
    match (&got, want) {
        (Ok(n), Verdict::Keys(w, _)) if *n == w => None,
        (Err(_), Verdict::Refuse | Verdict::Keys(_, true)) => None,
        _ => Some(format!(
            "frags {:?} eol {:?}: count {:?}, oracle {:?}",
            frags
                .iter()
                .map(|i| ALPHABET[*i].0.chars().take(30).collect::<String>())
                .collect::<Vec<_>>(),
            eol,
            got.map_err(|e| e.to_string()),
            want
        )),
    }
}

/// Every arrangement of up to four fragments, under LF, CR and CRLF: the count accepts exactly what a
/// strict reader accepts, and counts the same number of keys.
#[test]
fn the_count_agrees_with_a_strict_line_oracle_on_every_short_arrangement() {
    let pki = Pki::new();
    let (a, b) = (pki.leaf(&[NAME]), pki.leaf(&[NAME]));
    let (ba, bb) = (body(&a.key_pem), body(&b.key_pem));
    let n = ALPHABET.len();
    let mut bad = Vec::new();
    for len in 1..=4_u32 {
        for code in 0..n.pow(len) {
            let mut c = code;
            let frags: Vec<usize> = (0..len)
                .map(|_| {
                    let f = c % n;
                    c /= n;
                    f
                })
                .collect();
            for eol in ["\n", "\r", "\r\n"] {
                if let Some(d) = check(&frags, [&ba, &bb], eol) {
                    bad.push(d);
                }
            }
        }
    }
    assert!(
        bad.is_empty(),
        "{} disagreements, first: {:#?}",
        bad.len(),
        &bad[..bad.len().min(8)]
    );
}

/// Long random arrangements (deterministic generator, no clock): the same agreement.
#[test]
fn the_count_agrees_with_a_strict_line_oracle_on_long_random_arrangements() {
    let pki = Pki::new();
    let (a, b) = (pki.leaf(&[NAME]), pki.leaf(&[NAME]));
    let (ba, bb) = (body(&a.key_pem), body(&b.key_pem));
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut bad = Vec::new();
    for _ in 0..60_000 {
        let len = 5 + (next() % 8) as usize;
        let frags: Vec<usize> = (0..len)
            .map(|_| (next() % ALPHABET.len() as u64) as usize)
            .collect();
        let eol = ["\n", "\r", "\r\n"][(next() % 3) as usize];
        if let Some(d) = check(&frags, [&ba, &bb], eol) {
            bad.push(d);
        }
    }
    assert!(
        bad.is_empty(),
        "{} disagreements, first: {:#?}",
        bad.len(),
        &bad[..bad.len().min(8)]
    );
}

/// Whenever the count accepts one key, the identity that loads is the key the oracle saw inside the key
/// section, never the other body (which may sit outside or in an opaque section).
#[test]
fn an_accepted_file_loads_the_key_inside_the_key_section() {
    let pki = Pki::new();
    let (a, b) = (pki.leaf(&[NAME]), pki.leaf(&[NAME]));
    let (ba, bb) = (body(&a.key_pem), body(&b.key_pem));
    let n = ALPHABET.len();
    let mut bad = Vec::new();
    for len in 1..=4_u32 {
        for code in 0..n.pow(len) {
            let mut c = code;
            let frags: Vec<usize> = (0..len)
                .map(|_| {
                    let f = c % n;
                    c /= n;
                    f
                })
                .collect();
            // Only arrangements with both bodies present are interesting.
            if !(frags.contains(&2) && frags.contains(&3)) {
                continue;
            }
            let text = render(&frags, [&ba, &bb], "\n");
            if private_key_section_count(text.as_bytes()).ok() != Some(1) {
                continue;
            }
            // Which body is inside the key section (by the oracle's own walk)?
            let mut open_key = false;
            let mut inside = None;
            for &i in &frags {
                match ALPHABET[i].1 {
                    Frag::Begin { key, .. } => open_key = key,
                    Frag::End(_) => open_key = false,
                    Frag::Body(k) if open_key => inside = Some(k),
                    _ => {}
                }
            }
            let certs = [&a.cert_pem, &b.cert_pem];
            let loads: Vec<usize> = (0..2)
                .filter(|k| ServerIdentity::from_pem(certs[*k].as_bytes(), text.as_bytes()).is_ok())
                .collect();
            if loads != inside.into_iter().collect::<Vec<_>>() {
                bad.push(format!("{frags:?}: inside {inside:?}, loads {loads:?}"));
            }
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

/// Odd but harmless labels and sizes beside one key: an empty label, non-UTF-8 and NUL bytes in a
/// label that names no private key, thousands of empty sections, no final line end. The count is 1
/// and the key loads; nothing panics. Labels with NUL or high bytes that do contain `PRIVATE KEY` are
/// refused.
#[test]
fn odd_labels_and_many_sections_beside_one_key_count_one_and_do_not_panic() {
    let pki = Pki::new();
    let a = pki.leaf(&[NAME]);
    let key = a.key_pem.as_bytes();
    let with = |prefix: &[u8], suffix: &[u8]| -> Vec<u8> {
        let mut v = prefix.to_vec();
        v.extend_from_slice(key);
        v.extend_from_slice(suffix);
        v
    };
    let many: Vec<u8> = b"-----BEGIN X-----\n-----END X-----\n".repeat(1500);
    let accept: Vec<(&str, Vec<u8>)> = vec![
        (
            "empty label",
            with(b"-----BEGIN -----\n-----END -----\n", b""),
        ),
        (
            "high bytes",
            with(
                b"-----BEGIN \xff\xfe-----\n\xff\n-----END \xff\xfe-----\n",
                b"",
            ),
        ),
        (
            "nul label",
            with(b"-----BEGIN \0-----\n-----END \0-----\n", b""),
        ),
        ("1500 empty sections", with(&many, b"")),
        (
            "no final line end",
            a.key_pem.trim_end_matches('\n').as_bytes().to_vec(),
        ),
        (
            "text with dashes around",
            with(b"---- notes -----\n-----\n", b"-----END X-----\n"),
        ),
    ];
    for (what, text) in accept {
        assert_eq!(private_key_section_count(&text).ok(), Some(1), "{what}");
        assert!(
            ServerIdentity::from_pem(a.cert_pem.as_bytes(), &text).is_ok(),
            "{what}"
        );
    }
    let refuse: Vec<(&str, Vec<u8>)> = vec![
        (
            "nul inside a key label",
            with(
                b"-----BEGIN \0PRIVATE KEY-----\n-----END \0PRIVATE KEY-----\n",
                b"",
            ),
        ),
        (
            "tab-spaced key label",
            with(
                b"-----BEGIN PRIVATE\tKEY-----\n-----END PRIVATE\tKEY-----\n",
                b"",
            ),
        ),
        (
            "unknown section left open at the end",
            with(b"", b"-----BEGIN X-----\n"),
        ),
        (
            "key label with a trailing space",
            with(
                b"-----BEGIN PRIVATE KEY -----\n-----END PRIVATE KEY -----\n",
                b"",
            ),
        ),
        ("only a BEGIN line", b"-----BEGIN PRIVATE KEY-----".to_vec()),
    ];
    for (what, text) in refuse {
        assert!(private_key_section_count(&text).is_err(), "{what}");
    }
    for text in [
        &b""[..],
        b"\r",
        b"\n\r\n",
        b"-----BEGIN ",
        b"-----BEGIN -----",
        b"-----END PRIVATE KEY-----",
    ] {
        assert!(matches!(private_key_section_count(text), Ok(0) | Err(_)));
    }
}
