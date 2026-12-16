//! Adversary round 2 for #570: the precedence of the server's advice over the page's own reading, public API only.
//! Synthetic values; no network, no clock.
#![cfg(not(target_arch = "wasm32"))]

use serde_json::json;
use wardenlens_ui::stream::capabilities::Capabilities;
use wardenlens_ui::stream::plan::{
    Class, LIVE_STREAMS_PER_CONNECTION, Protocol, Transport, pick_transport, pick_transport_with,
};

/// `nextHopProtocol` strings a browser (or a hostile page script) could report.
const HOPS: &[&str] = &[
    "",
    "h2",
    "h3",
    "http/1.1",
    "http/1.0",
    "HTTP/1.1",
    "Http/1.1",
    "http/1.1 ",
    " http/1.1",
    "http/1.1\0",
    "http/1",
    "http/0.9",
    "http/2",
    "http/3",
    "h2c",
    "h3-29",
    "hq",
    "quic",
    "spdy/3.1",
    "H2",
    "h2\u{200b}",
    "ｈ２",
    "\u{202e}2h",
    "unknown",
];

/// The pre-#570 oracle, spelled out: only an exact `h2` or `h3` reading opens HTTP, for a page not refused, within 10.
fn before_570(hop: &str, class: Class, open: usize) -> Transport {
    if (hop == "h2" || hop == "h3") && class == Class::Local && open < 10 {
        Transport::Http
    } else {
        Transport::Ws
    }
}

/// With no advice (a failed fetch, a timeout, an invalid body), the transport is exactly what it was before #570, for
/// every hop string, both classes and every open count around the budget.
#[test]
fn without_advice_every_hop_string_picks_what_it_picked_before_570() {
    for hop in HOPS {
        let protocol = Protocol::from_next_hop(hop);
        for class in [Class::Local, Class::Remote] {
            for open in [0, 1, 9, 10, 11, usize::MAX] {
                let want = before_570(hop, class, open);
                assert_eq!(
                    pick_transport_with(protocol, class, open, Capabilities::NONE),
                    want,
                    "{hop:?} {class:?} {open}"
                );
                assert_eq!(
                    pick_transport(protocol, class, open),
                    want,
                    "{hop:?} {class:?} {open}"
                );
            }
        }
    }
}

/// The full precedence table, 3 protocols x 3 advice values x 2 classes, through the document parser as the player
/// reads it (a real document body, not a hand-built `Capabilities`).
#[test]
fn the_precedence_table_through_a_real_document() {
    use Transport::{Http, Ws};
    let doc = |recommended: Option<&str>| {
        let mut d = json!({
            "client_class": "local",
            "tls": true,
            "http_version": "h2",
            "transports": ["http", "ws"],
            "limits": { "live_streams_per_connection": 10 }
        });
        if let Some(r) = recommended {
            d["recommended"] = json!(r);
        }
        Capabilities::from_body(d.to_string().as_bytes())
    };
    // (hop, advice, want for Local); Remote is always Ws.
    let table = [
        ("h2", None, Http),
        ("h2", Some("http"), Http),
        ("h2", Some("ws"), Ws),
        ("http/1.1", None, Ws),
        ("http/1.1", Some("http"), Ws),
        ("http/1.1", Some("ws"), Ws),
        ("http/1.0", Some("http"), Ws),
        ("", None, Ws),
        ("", Some("http"), Http),
        ("", Some("ws"), Ws),
        ("h3", Some("ws"), Ws),
    ];
    for (hop, advice, want) in table {
        let known = doc(advice);
        let protocol = Protocol::from_next_hop(hop);
        assert_eq!(
            pick_transport_with(protocol, Class::Local, 0, known),
            want,
            "{hop:?} advised {advice:?}"
        );
        assert_eq!(
            pick_transport_with(protocol, Class::Remote, 0, known),
            Ws,
            "remote {hop:?} advised {advice:?}"
        );
    }
}

/// Minimality of the advice: following it may only ever *remove* HTTP tiles from a page that read HTTP/1.x or read
/// multiplexed and was told `ws`; it may add HTTP only for a page that could not tell. Checked against detection alone
/// for every hop, advice, budget and open count.
#[test]
fn http_advice_adds_http_tiles_only_to_a_page_that_could_not_tell() {
    for hop in HOPS {
        let protocol = Protocol::from_next_hop(hop);
        for recommended in [None, Some(Transport::Http), Some(Transport::Ws)] {
            for budget in [None, Some(1_usize), Some(5), Some(10)] {
                let known = Capabilities {
                    recommended,
                    live_streams_per_connection: budget,
                    recap_window_secs: None,
                };
                for open in 0..=LIVE_STREAMS_PER_CONNECTION + 1 {
                    let advised = pick_transport_with(protocol, Class::Local, open, known);
                    let detected = pick_transport_with(
                        protocol,
                        Class::Local,
                        open,
                        Capabilities {
                            recommended: None,
                            live_streams_per_connection: budget,
                            recap_window_secs: None,
                        },
                    );
                    if advised == Transport::Http && detected == Transport::Ws {
                        assert_eq!(
                            protocol,
                            Protocol::Unknown,
                            "{hop:?} {recommended:?} {budget:?} {open}"
                        );
                        assert_eq!(recommended, Some(Transport::Http));
                    }
                    // A positive HTTP/1.x reading never opens HTTP, whatever the document says.
                    if *hop == "http/1.1" || *hop == "http/1.0" {
                        assert_eq!(advised, Transport::Ws, "{hop:?} {recommended:?}");
                    }
                }
            }
        }
    }
}

/// The budget is never exceeded, whatever the advice: with `open` at or past the budget every pick is the WebSocket.
#[test]
fn no_advice_opens_an_http_tile_at_or_past_the_budget() {
    for protocol in [Protocol::Multiplexed, Protocol::Http1, Protocol::Unknown] {
        for recommended in [None, Some(Transport::Http), Some(Transport::Ws)] {
            for budget in 1..=10_usize {
                let known = Capabilities {
                    recommended,
                    live_streams_per_connection: Some(budget),
                    recap_window_secs: None,
                };
                for open in budget..=budget + 2 {
                    assert_eq!(
                        pick_transport_with(protocol, Class::Local, open, known),
                        Transport::Ws,
                        "{protocol:?} {recommended:?} budget {budget} open {open}"
                    );
                }
                assert_eq!(
                    pick_transport_with(protocol, Class::Local, usize::MAX, known),
                    Transport::Ws
                );
            }
        }
    }
}

/// A `remote` document that says `http` contradicts its own `transports` and is ignored, so an unknown page detects
/// (WebSocket) instead of being moved to HTTP by it.
#[test]
fn a_remote_document_advising_http_does_not_move_an_unknown_page() {
    let body = json!({
        "client_class": "remote",
        "transports": ["ws"],
        "recommended": "http",
        "limits": { "live_streams_per_connection": 10 }
    })
    .to_string();
    let known = Capabilities::from_body(body.as_bytes());
    assert_eq!(known.recommended, None);
    assert_eq!(
        pick_transport_with(Protocol::Unknown, Class::Local, 0, known),
        Transport::Ws
    );
}
