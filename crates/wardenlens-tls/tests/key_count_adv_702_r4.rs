//! Adversary round 4 for #702: the DER check and the label scan of `private_key_section_count`.
//! A key file must hold exactly one key (ADR 0009 section 8.3).
#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation,
    clippy::as_conversions,
    clippy::format_push_string,
    dead_code,
    reason = "test code: generated fixtures and a small base64 codec; the shared fixtures have more than this file uses"
)]

mod common;

use common::{NAME, Pki};
use wardenlens_tls::{ServerIdentity, TlsPolicyError, private_key_section_count};

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn b64_encode(data: &[u8]) -> String {
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(B64[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn b64_decode(text: &str) -> Vec<u8> {
    let vals: Vec<u32> = text
        .bytes()
        .filter(|c| *c != b'=' && !c.is_ascii_whitespace())
        .map(|c| B64.iter().position(|x| *x == c).unwrap() as u32)
        .collect();
    let mut out = Vec::new();
    for chunk in vals.chunks(4) {
        let mut n = 0_u32;
        for (i, v) in chunk.iter().enumerate() {
            n |= v << (18 - 6 * i);
        }
        for i in 0..chunk.len() - 1 {
            out.push((n >> (16 - 8 * i)) as u8);
        }
    }
    out
}

/// The base64 body lines of a PEM key, newline-terminated.
fn body(pem: &str) -> String {
    pem.lines()
        .filter(|l| !l.starts_with("-----"))
        .fold(String::new(), |mut acc, l| {
            acc.push_str(l);
            acc.push('\n');
            acc
        })
}

fn der(pem: &str) -> Vec<u8> {
    b64_decode(&body(pem).replace('\n', ""))
}

fn pem(label: &str, der: &[u8]) -> String {
    let text = b64_encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for line in text.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(line).unwrap());
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

/// A DER length encoding (short or long form).
fn der_len(len: usize) -> Vec<u8> {
    if len < 0x80 {
        vec![len as u8]
    } else {
        let bytes: Vec<u8> = len
            .to_be_bytes()
            .into_iter()
            .skip_while(|b| *b == 0)
            .collect();
        let mut v = vec![0x80 | bytes.len() as u8];
        v.extend(bytes);
        v
    }
}

/// `tag`, the DER length of `content`, `content`.
fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut v = vec![tag];
    v.extend(der_len(content.len()));
    v.extend_from_slice(content);
    v
}

/// The content of a SEQUENCE (header stripped).
fn seq_content(der: &[u8]) -> &[u8] {
    assert_eq!(der[0], 0x30);
    let first = der[1];
    if first < 0x80 {
        &der[2..]
    } else {
        &der[2 + usize::from(first & 0x7f)..]
    }
}

/// The key file loads only if it is accepted end to end: counted exactly one, then parsed and
/// matched to `cert`, as the cli's `load` does.
fn accepted(cert: &str, key: &str) -> Option<usize> {
    match private_key_section_count(key.as_bytes()) {
        Ok(1) => ServerIdentity::from_pem(cert.as_bytes(), key.as_bytes())
            .is_ok()
            .then_some(1),
        _ => None,
    }
}

/// A second key whose END line is missing, followed by any other section, is not counted: the next
/// BEGIN line takes the open buffer into that section (an unknown label clears it, a known non-key
/// label decodes it as that kind). The file has two BEGIN PRIVATE KEY lines and the first key loads.
#[test]
fn a_second_key_without_an_end_line_is_not_swallowed_by_the_next_section() {
    let pki = Pki::new();
    let (a, b) = (pki.leaf(&[NAME]), pki.leaf(&[NAME]));
    let b_open = format!("-----BEGIN PRIVATE KEY-----\n{}", body(&b.key_pem));
    let mut loaded = Vec::new();
    for (what, text) in [
        (
            "then an empty unknown section",
            format!("{}{b_open}-----BEGIN X-----\n-----END X-----\n", a.key_pem),
        ),
        (
            "then an empty PUBLIC KEY section",
            format!(
                "{}{b_open}-----BEGIN PUBLIC KEY-----\n-----END PUBLIC KEY-----\n",
                a.key_pem
            ),
        ),
        (
            "then the certificate",
            format!("{}{b_open}{}", a.key_pem, a.cert_pem),
        ),
    ] {
        if accepted(&a.cert_pem, &text).is_some() {
            loaded.push(what);
        }
    }
    assert!(
        loaded.is_empty(),
        "two private keys in the file, counted one, first loads: {loaded:?}"
    );
}

/// The same with the first key losing its END line: an unknown section after it clears the buffer,
/// and the second key is the one counted and loaded.
#[test]
fn a_first_key_without_an_end_line_is_not_dropped_before_a_second_key() {
    let pki = Pki::new();
    let (a, b) = (pki.leaf(&[NAME]), pki.leaf(&[NAME]));
    let a_open = format!("-----BEGIN PRIVATE KEY-----\n{}", body(&a.key_pem));
    let text = format!("{a_open}-----BEGIN X-----\n-----END X-----\n{}", b.key_pem);
    assert_eq!(
        accepted(&b.cert_pem, &text),
        None,
        "two private keys in the file, counted one, second loads"
    );
}

/// One SEQUENCE whose stated length covers key A's fields and then key B whole: one DER value, so
/// the DER check passes. Accepted by ruling (round 5): a PKCS#8 whose optional `[0]` attributes
/// field holds another key's DER is one key with opaque attributes; no reader can load the inner
/// key. The count is 1 and key A loads. The raw append (B as a bare trailing field, not an
/// attributes field) is kept as it was: it must not load.
#[test]
fn a_pkcs8_whose_attributes_hold_a_second_key_is_one_key_and_loads_a_by_ruling() {
    let pki = Pki::new();
    let (a, b) = (pki.leaf(&[NAME]), pki.leaf(&[NAME]));
    let (da, db) = (der(&a.key_pem), der(&b.key_pem));
    let mut loaded = Vec::new();
    // B appended raw inside A's SEQUENCE.
    let mut inner = seq_content(&da).to_vec();
    inner.extend_from_slice(&db);
    let raw = pem("PRIVATE KEY", &tlv(0x30, &inner));
    // B wrapped as the optional [0] attributes field.
    let mut inner = seq_content(&da).to_vec();
    inner.extend(tlv(0xa0, &db));
    let attrs = pem("PRIVATE KEY", &tlv(0x30, &inner));
    if accepted(&a.cert_pem, &raw).is_some() {
        loaded.push("raw");
    }
    assert!(
        loaded.is_empty(),
        "key A loads with key B inside: {loaded:?}"
    );
    assert_eq!(private_key_section_count(attrs.as_bytes()).unwrap(), 1);
    assert_eq!(accepted(&a.cert_pem, &attrs), Some(1));
}

/// The DER check is total: malformed length encodings in any of the three key kinds are refused
/// with the fixed cause, never counted and never a panic.
#[test]
fn malformed_der_lengths_in_every_key_kind_are_refused() {
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("indefinite", vec![0x30, 0x80, 0x02, 0x01, 0x00, 0x00, 0x00]),
        ("9 length bytes", {
            let mut v = vec![0x30, 0x89];
            v.extend([0xff; 9]);
            v
        }),
        ("8 length bytes max", {
            let mut v = vec![0x30, 0x88];
            v.extend([0xff; 8]);
            v
        }),
        ("length near usize max", {
            let mut v = vec![0x30, 0x88, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xf0];
            v.extend([0; 6]);
            v
        }),
        ("0xff length", vec![0x30, 0xff, 0x00]),
        ("tag only", vec![0x30]),
        ("long form, no bytes", vec![0x30, 0x82, 0x01]),
        ("not a sequence", vec![0x31, 0x00]),
        ("two empty sequences", vec![0x30, 0x00, 0x30, 0x00]),
    ];
    let mut wrong = Vec::new();
    for label in ["PRIVATE KEY", "EC PRIVATE KEY", "RSA PRIVATE KEY"] {
        for (what, d) in &cases {
            let text = pem(label, d);
            match private_key_section_count(text.as_bytes()) {
                Err(TlsPolicyError::BadPrivateKeyPem { cause })
                    if cause == "a private key section has data after the key" => {}
                other => wrong.push((label, *what, format!("{other:?}"))),
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// Files real tools write are not refused: `openssl ecparam -genkey` puts an EC PARAMETERS section
/// before the key, `openssl pkey -text` puts text after it, editors add trailing whitespace and CRLF.
#[test]
fn single_key_files_real_tools_write_are_counted_one() {
    let pki = Pki::new();
    let a = pki.leaf(&[NAME]);
    let k = a.key_pem.as_str();
    let mut wrong = Vec::new();
    for (what, text) in [
        (
            "ec parameters first",
            format!(
                "-----BEGIN EC PARAMETERS-----\nBggqhkjOPQMBBw==\n-----END EC PARAMETERS-----\n{k}"
            ),
        ),
        (
            "text after",
            format!("{k}Private-Key: (256 bit)\npriv:\n    00:11:22\nASN1 OID: prime256v1\n"),
        ),
        (
            "bag attributes before",
            format!(
                "Bag Attributes\n    localKeyID: 01 02 03\nKey Attributes: <No Attributes>\n{k}"
            ),
        ),
        ("crlf", k.replace('\n', "\r\n")),
        (
            "trailing spaces on markers",
            k.replace("KEY-----\n", "KEY----- \n"),
        ),
        ("certificate before key", format!("{}{k}", a.cert_pem)),
        ("no final newline", k.trim_end().to_owned()),
    ] {
        match private_key_section_count(text.as_bytes()) {
            Ok(1) => {}
            other => wrong.push((what, format!("{other:?}"))),
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}
