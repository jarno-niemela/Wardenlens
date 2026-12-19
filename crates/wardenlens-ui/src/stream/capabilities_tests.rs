//! The capabilities reading: present, absent and invalid, each field alone (#570).

use serde_json::{Value, json};

use super::*;

/// The ADR 0008 section 8 example, for a local client on h2.
fn document() -> Value {
    json!({
        "client_class": "local", "tls": true, "http_version": "h2",
        "transports": ["http", "ws"], "recommended": "http",
        "streams": ["main", "sub"], "modes": ["all", "keyframes"],
        "limits": {
            "live_streams": 32, "live_streams_per_principal": 16,
            "media_streams_per_connection": 12, "live_streams_per_connection": 10,
            "remote_streams": 8, "remote_streams_per_principal": 4,
            "h2_max_concurrent_streams": 16, "live_window_bytes": 25_165_824_u64,
            "clip_max_span_secs": 300, "clip_max_bytes": 536_870_912_u64,
            "recap_max_secs": 30, "recap_window_secs": 600
        }
    })
}

fn read(doc: &Value) -> Capabilities {
    Capabilities::from_body(doc.to_string().as_bytes())
}

fn with(path: &[&str], value: Value) -> Value {
    let mut doc = document();
    let mut at = &mut doc;
    for key in path {
        at = &mut at[*key];
    }
    *at = value;
    doc
}

fn without(key: &str) -> Value {
    let mut doc = document();
    doc.as_object_mut().unwrap().remove(key);
    doc
}

#[test]
fn a_present_document_gives_its_three_values() {
    assert_eq!(
        read(&document()),
        Capabilities {
            recommended: Some(Transport::Http),
            live_streams_per_connection: Some(10),
            recap_window_secs: Some(600),
        }
    );
    let ws = with(&["recommended"], json!("ws"));
    assert_eq!(read(&ws).recommended, Some(Transport::Ws));
    let small = with(&["limits", "live_streams_per_connection"], json!(4));
    assert_eq!(read(&small).live_streams_per_connection, Some(4));
}

/// An absent answer, and every shape of body that is not a document, know nothing.
#[test]
fn an_absent_or_unreadable_body_knows_nothing() {
    let bodies: &[&[u8]] = &[
        b"",
        b"null",
        b"[]",
        b"{}",
        b"7",
        b"\"ws\"",
        b"not json",
        b"\xff\xfe",
        // Advice needs the list it is checked against.
        br#"{"recommended":"ws"}"#,
        br#"{"limits":null,"transports":null,"recommended":null}"#,
    ];
    for body in bodies {
        assert_eq!(
            Capabilities::from_body(body),
            Capabilities::NONE,
            "{body:?}"
        );
    }
}

/// A document with only the limit is read for the limit.
#[test]
fn a_limit_alone_is_read() {
    assert_eq!(
        Capabilities::from_body(br#"{"limits":{"live_streams_per_connection":4}}"#),
        Capabilities {
            recommended: None,
            live_streams_per_connection: Some(4),
            recap_window_secs: None,
        }
    );
}

/// A missing field leaves exactly what it carries unknown, and the rest of the document is still read.
#[test]
fn a_missing_field_loses_only_what_it_carries() {
    let full = read(&document());
    for (key, want) in [
        ("client_class", full),
        ("tls", full),
        ("http_version", full),
        ("streams", full),
        ("modes", full),
        // The advice needs the transport list, which is what it is checked against.
        (
            "transports",
            Capabilities {
                recommended: None,
                ..full
            },
        ),
        (
            "recommended",
            Capabilities {
                recommended: None,
                ..full
            },
        ),
        (
            "limits",
            Capabilities {
                live_streams_per_connection: None,
                recap_window_secs: None,
                ..full
            },
        ),
    ] {
        assert_eq!(read(&without(key)), want, "{key}");
    }
    let mut doc = document();
    doc["limits"]
        .as_object_mut()
        .unwrap()
        .remove("live_streams_per_connection");
    assert_eq!(
        read(&doc),
        Capabilities {
            live_streams_per_connection: None,
            ..full
        }
    );
}

/// `recommended` is checked alone: an invalid one leaves the limit, whatever its type.
#[test]
fn an_invalid_recommended_is_not_set_and_leaves_the_limit() {
    for bad in [
        json!("webrtc"),
        json!(""),
        json!("HTTP"),
        json!("http "),
        json!("ws\0"),
        json!(1),
        json!(null),
        json!(["http"]),
        json!({"http": true}),
    ] {
        let got = read(&with(&["recommended"], bad.clone()));
        assert_eq!(got.recommended, None, "{bad}");
        assert_eq!(got.live_streams_per_connection, Some(10), "{bad}");
    }
}

/// Advice that the document's own `transports` does not offer contradicts itself and is ignored.
#[test]
fn advice_the_document_does_not_offer_is_ignored() {
    // (transports, recommended, the advice that is read)
    let table: &[(Value, &str, Option<Transport>)] = &[
        (json!(["http", "ws"]), "http", Some(Transport::Http)),
        (json!(["http", "ws"]), "ws", Some(Transport::Ws)),
        (json!(["ws"]), "http", None),
        (json!(["ws"]), "ws", Some(Transport::Ws)),
        (json!(["http"]), "ws", None),
        (json!(["http"]), "http", Some(Transport::Http)),
        (json!([]), "http", None),
        (json!([]), "ws", None),
        // An open list may name transports the page does not know.
        (
            json!(["webrtc", "http", "ws"]),
            "http",
            Some(Transport::Http),
        ),
        (json!(["webrtc"]), "http", None),
    ];
    for (transports, recommended, want) in table {
        let mut doc = with(&["transports"], transports.clone());
        doc["recommended"] = json!(recommended);
        assert_eq!(read(&doc).recommended, *want, "{transports} {recommended}");
    }
}

/// The live sub-cap is bounded to 1..=10 (the configuration range): the edges and one past each, and every value of
/// another type; the advice is kept whatever the limit is.
#[test]
fn the_live_sub_cap_is_bounded_to_its_configuration_range() {
    let table: &[(Value, Option<usize>)] = &[
        (json!(0), None),
        (json!(1), Some(1)),
        (json!(2), Some(2)),
        (json!(9), Some(9)),
        (json!(10), Some(10)),
        (json!(11), None),
        (json!(4_294_967_295_u64), None),
        (json!(4_294_967_296_u64), None),
        (json!(18_446_744_073_709_551_615_u64), None),
        (json!(-1), None),
        (json!(4.5), None),
        (json!(4.0), None),
        (json!("4"), None),
        (json!(null), None),
        (json!(true), None),
        (json!([4]), None),
    ];
    for (value, want) in table {
        let doc = with(&["limits", "live_streams_per_connection"], value.clone());
        let got = read(&doc);
        assert_eq!(got.live_streams_per_connection, *want, "{value}");
        assert_eq!(got.recommended, Some(Transport::Http), "{value}");
    }
}

/// The list of transports is looked at only so far, so a hostile one costs nothing: an entry past the bound is not seen.
#[test]
fn the_transport_list_is_read_only_so_far() {
    let mut list: Vec<Value> = (0..MAX_TRANSPORTS).map(|_| json!("x")).collect();
    list.push(json!("http"));
    let late = with(&["transports"], Value::Array(list.clone()));
    assert_eq!(read(&late).recommended, None, "entry {}", list.len());
    list.pop();
    list.pop();
    list.push(json!("http"));
    let last_seen = with(&["transports"], Value::Array(list));
    assert_eq!(read(&last_seen).recommended, Some(Transport::Http));
}

/// Unknown extra members (a future server) do not matter.
#[test]
fn extra_members_are_ignored() {
    let mut doc = document();
    doc["future"] = json!({"a": 1});
    doc["limits"]["future_limit"] = json!(7);
    assert_eq!(read(&doc), read(&document()));
}

/// The server's recap window (#618): present, absent, and every invalid shape. A value that is not a whole number of seconds
/// from 60 to `MAX_RECAP_WINDOW_SECS` is not set (the page then uses its 600 s fallback); the other fields are untouched.
#[test]
fn the_recap_window_is_read_and_bounded() {
    let table: &[(Value, Option<u32>)] = &[
        (json!(600), Some(600)),
        (json!(60), Some(60)),
        (json!(120), Some(120)),
        (json!(3600), Some(3600)),
        // Out of range: below the server's 60 (#724), and above its 3600.
        (json!(0), None),
        (json!(1), None),
        (json!(59), None),
        (json!(3601), None),
        (json!(u32::MAX), None),
        (json!(u64::MAX), None),
        (json!(-1), None),
        (json!(-600), None),
        (json!(i64::MIN), None),
        // Not an integer.
        (json!(600.5), None),
        (json!(600.0), None),
        (json!(1e30), None),
        (json!("600"), None),
        (json!(true), None),
        (json!(null), None),
        (json!([600]), None),
        (json!({"secs": 600}), None),
    ];
    for (value, want) in table {
        let got = read(&with(&["limits", "recap_window_secs"], value.clone()));
        assert_eq!(got.recap_window_secs, *want, "{value}");
        // Alone: the other two fields are still read.
        assert_eq!(got.recommended, Some(Transport::Http), "{value}");
        assert_eq!(got.live_streams_per_connection, Some(10), "{value}");
    }
}

/// A missing `recap_window_secs`, a missing `limits` and a `limits` of another type each leave it unknown.
#[test]
fn a_missing_recap_window_is_not_set() {
    let mut doc = document();
    doc["limits"]
        .as_object_mut()
        .unwrap()
        .remove("recap_window_secs");
    let got = read(&doc);
    assert_eq!(got.recap_window_secs, None);
    assert_eq!(got.live_streams_per_connection, Some(10));
    assert_eq!(read(&without("limits")).recap_window_secs, None);
    assert_eq!(
        read(&with(&["limits"], json!([600]))).recap_window_secs,
        None
    );
    assert_eq!(
        Capabilities::from_body(br#"{"limits":{"recap_window_secs":900}}"#).recap_window_secs,
        Some(900)
    );
}
