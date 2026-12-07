//! Adversary round 4 for #534: `routes::same_address` must compare in the encoding JavaScript's `decodeURI`
//! produces (ECMA-262 `Decode`, reserved set `;/?:@&=+$,#`), as its doc claims. An independent oracle of
//! `decodeURI` is written here from the specification and compared against the crate, by table and by proptest.
//!
//! Host only: proptest is a host-only dev-dependency of this crate.
#![cfg(not(target_arch = "wasm32"))]
#![expect(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "the oracle walks a byte slice by index, bounds checked by the loop condition"
)]

use proptest::prelude::*;
use wardenlens_ui::routes::same_address;

/// ECMA-262 `decodeURI`: `None` where JavaScript throws `URIError`.
fn js_decode_uri(text: &str) -> Option<String> {
    const RESERVED: &[u8] = b";/?:@&=+$,#";
    let b = text.as_bytes();
    let hex = |i: usize| -> Option<u8> {
        if i + 2 >= b.len() {
            return None;
        }
        let (h, l) = (b[i + 1], b[i + 2]);
        // isHexDigit: exactly 0-9, A-F, a-f; no sign.
        let d = |c: u8| char::from(c).to_digit(16).filter(|_| c.is_ascii_hexdigit());
        u8::try_from(d(h)? * 16 + d(l)?).ok()
    };
    let mut out: Vec<u8> = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'%' {
            out.push(b[i]);
            i += 1;
            continue;
        }
        if i + 2 >= b.len() {
            return None;
        }
        let first = hex(i)?;
        if first < 0x80 {
            if RESERVED.contains(&first) {
                out.extend_from_slice(&b[i..i + 3]);
            } else {
                out.push(first);
            }
            i += 3;
            continue;
        }
        let n = usize::try_from(first.leading_ones()).ok()?;
        if n == 1 || n > 4 {
            return None;
        }
        let mut seq = vec![first];
        i += 3;
        for _ in 1..n {
            if i + 2 >= b.len() || b[i] != b'%' {
                return None;
            }
            let c = hex(i)?;
            if c & 0xC0 != 0x80 {
                return None;
            }
            seq.push(c);
            i += 3;
        }
        out.extend_from_slice(std::str::from_utf8(&seq).ok()?.as_bytes());
    }
    String::from_utf8(out).ok()
}

/// The router keeps the text when `decodeURI` throws (`leptos_router` `Url::unescape_minimal`).
fn oracle_same(a: &str, b: &str) -> bool {
    let d = |s: &str| js_decode_uri(s).unwrap_or_else(|| s.to_owned());
    a == b || d(a) == d(b)
}

#[test]
fn oracle_agrees_with_known_decode_uri_results() {
    assert_eq!(js_decode_uri("/a%25b").as_deref(), Some("/a%b"));
    assert_eq!(js_decode_uri("/a%2Fb").as_deref(), Some("/a%2Fb"));
    assert_eq!(js_decode_uri("/caf%C3%A9").as_deref(), Some("/caf\u{e9}"));
    assert_eq!(js_decode_uri("/a%zz"), None);
    assert_eq!(js_decode_uri("/%C3"), None);
    assert_eq!(js_decode_uri("/%+1"), None);
    assert_eq!(js_decode_uri("/%"), None);
}

/// `decodeURI('%+1')` throws (a sign is not a hex digit), so `/a%+1` names only itself. Rust's
/// `u8::from_str_radix("+1", 16)` accepts the sign and yields 1.
#[test]
#[ignore = "fails until #571"]
fn same_address_rejects_a_signed_escape_as_decode_uri_does() {
    let table: [(&str, &str, bool); 4] = [
        ("/a%+1", "/a\u{1}", false),
        ("/a%+F", "/a\u{f}", false),
        ("/live%+0", "/live\u{0}", false),
        ("/a%+1", "/a%+1", true),
    ];
    for (a, b, want) in table {
        assert_eq!(same_address(a, b), want, "{a:?} vs {b:?}");
        assert_eq!(same_address(b, a), want, "{b:?} vs {a:?}");
    }
}

/// Lower-case hex in a reserved escape stays as written, so `%2f` and `%2F` are different addresses for
/// `decodeURI`; unreserved escapes of either case decode alike.
#[test]
fn same_address_hex_case_follows_decode_uri() {
    let table: [(&str, &str, bool); 5] = [
        ("/a%2f", "/a%2F", false),
        ("/a%41", "/a%41", true),
        ("/a%41", "/aA", true),
        ("/a%4a", "/a%4A", true),
        ("/a%23b", "/a#b", false),
    ];
    for (a, b, want) in table {
        assert_eq!(same_address(a, b), want, "{a:?} vs {b:?}");
        assert_eq!(oracle_same(a, b), want, "oracle: {a:?} vs {b:?}");
    }
}

fn piece() -> impl Strategy<Value = &'static str> {
    prop::sample::select(vec![
        "%", "+", "-", "2", "5", "F", "f", "3", "C", "A", "9", "0", "1", "/", "a", "\u{e9}", "#",
        "?", "%25", "%2F", "%C3", "%A9", "%E2", "%82", "%AC", "%F0", "%9F", "%80",
    ])
}

fn path() -> impl Strategy<Value = String> {
    prop::collection::vec(piece(), 0..8).prop_map(|v| format!("/{}", v.concat()))
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 4096, ..ProptestConfig::default() })]

    #[test]
    fn same_address_equals_the_decode_uri_oracle(a in path(), b in path()) {
        prop_assert_eq!(same_address(&a, &b), oracle_same(&a, &b), "{:?} vs {:?}", a, b);
    }

    #[test]
    fn same_address_is_reflexive_and_symmetric(a in path(), b in path()) {
        prop_assert!(same_address(&a, &a));
        prop_assert_eq!(same_address(&a, &b), same_address(&b, &a));
    }
}
