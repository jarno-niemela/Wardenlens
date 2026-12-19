//! Adversary round 1 for #570: what the player takes from the live capabilities document, public API only. Synthetic
//! values; no network, no clock.
#![cfg(not(target_arch = "wasm32"))]

use serde_json::json;
use wardenlens_ui::stream::capabilities::Capabilities;
use wardenlens_ui::stream::plan::{
    Class, LIVE_STREAMS_PER_CONNECTION, Protocol, Transport, pick_transport_with,
};

/// ADR 0008 section 8: `ws` for every plain HTTP/1.1 connection, because an h1 page with several HTTP tiles hits the
/// browser's limit of about six connections per host. The browser's own hop is the connection whose pool runs out; the
/// server only sees its own peer, which behind a trusted proxy (a re-encrypting proxy whose TLS upstream negotiates `h2`, `api.trusted_proxies`; the plain listener has no h2c) is not the
/// browser's hop. A page that *read* `http/1.1` as its negotiated protocol must therefore never open HTTP live tiles,
/// whatever the server advises.
#[test]
fn a_page_that_read_http1_never_opens_http_live_whatever_the_advice() {
    let advice = Capabilities {
        recommended: Some(Transport::Http),
        live_streams_per_connection: Some(10),
        recap_window_secs: None,
    };
    for hop in ["http/1.1", "http/1.0"] {
        let protocol = Protocol::from_next_hop(hop);
        for open in 0..LIVE_STREAMS_PER_CONNECTION {
            assert_eq!(
                pick_transport_with(protocol, Class::Local, open, advice),
                Transport::Ws,
                "hop {hop}, {open} HTTP tiles open"
            );
        }
    }
}

/// A hostile body cannot overflow the stack or panic: deeply nested arrays and objects, in every field, read as nothing.
#[test]
fn deeply_nested_bodies_read_as_nothing() {
    for depth in [127_usize, 128, 129, 10_000, 200_000] {
        let arrays = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        assert_eq!(
            Capabilities::from_body(arrays.as_bytes()),
            Capabilities::NONE,
            "{depth}"
        );
        let in_field = format!(
            r#"{{"recommended":"ws","transports":["ws"],"limits":{{"live_streams_per_connection":{arrays}}}}}"#
        );
        let got = Capabilities::from_body(in_field.as_bytes());
        assert_eq!(got.live_streams_per_connection, None, "{depth}");
    }
}

/// Duplicate members, a BOM, NUL, unicode look-alikes and trailing garbage never produce advice the document did not
/// plainly give.
#[test]
fn odd_encodings_never_produce_advice() {
    let bodies: &[&[u8]] = &[
        // A BOM in front of JSON is not JSON.
        b"\xef\xbb\xbf{\"recommended\":\"http\",\"transports\":[\"http\"]}",
        // Trailing garbage.
        b"{\"recommended\":\"http\",\"transports\":[\"http\"]} x",
        // Full-width and look-alike names.
        "{\"recommended\":\"\u{ff48}ttp\",\"transports\":[\"\u{ff48}ttp\"]}".as_bytes(),
        "{\"recommended\":\"htt\u{0440}\",\"transports\":[\"htt\u{0440}\"]}".as_bytes(),
        // A combining mark after the name.
        "{\"recommended\":\"http\u{0301}\",\"transports\":[\"http\u{0301}\"]}".as_bytes(),
        // Escaped NUL inside the name.
        b"{\"recommended\":\"http\\u0000\",\"transports\":[\"http\\u0000\"]}",
        // The key spelled with a different case.
        b"{\"Recommended\":\"http\",\"transports\":[\"http\"]}",
    ];
    for body in bodies {
        assert_eq!(
            Capabilities::from_body(body).recommended,
            None,
            "{:?}",
            String::from_utf8_lossy(body)
        );
    }
    // Duplicate members: whichever wins, it is one of the two plain values, both offered.
    let dup = br#"{"recommended":"http","recommended":"ws","transports":["http","ws"]}"#;
    assert!(matches!(
        Capabilities::from_body(dup).recommended,
        Some(Transport::Http | Transport::Ws)
    ));
}

/// A sub-cap given as an escaped-number string, a huge exponent or a negative zero is not a number in range.
#[test]
fn numeric_look_alikes_are_not_a_sub_cap() {
    for value in [
        json!("10"),
        json!(1e1),
        json!(-0.0),
        json!(1e300),
        json!(f64::MIN_POSITIVE),
    ] {
        let doc = json!({"limits": {"live_streams_per_connection": value}});
        assert_eq!(
            Capabilities::from_value(&doc).live_streams_per_connection,
            None,
            "{value}"
        );
    }
    // A raw `10.0` and `1E1` are floats in JSON text too.
    for body in [
        br#"{"limits":{"live_streams_per_connection":10.0}}"#.as_slice(),
        br#"{"limits":{"live_streams_per_connection":1E1}}"#.as_slice(),
        br#"{"limits":{"live_streams_per_connection":-0}}"#.as_slice(),
    ] {
        assert_eq!(
            Capabilities::from_body(body).live_streams_per_connection,
            None,
            "{:?}",
            String::from_utf8_lossy(body)
        );
    }
}

/// The server's sub-cap bounds the HTTP tiles over a long run of opens and closes: never more than the cap at once, and
/// a smaller cap than the page's default is honoured.
#[test]
fn the_sub_cap_bounds_http_tiles_over_many_ticks() {
    for cap in 1..=10_usize {
        let known = Capabilities {
            recommended: Some(Transport::Http),
            live_streams_per_connection: Some(cap),
            recap_window_secs: None,
        };
        let mut open = 0_usize;
        let mut state = 0x2545_f491_u32;
        for _ in 0..10_000 {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            if state.is_multiple_of(3) && open > 0 {
                open -= 1;
            } else if pick_transport_with(Protocol::Multiplexed, Class::Local, open, known)
                == Transport::Http
            {
                open += 1;
            }
            assert!(open <= cap, "cap {cap}: {open} open");
        }
    }
}
