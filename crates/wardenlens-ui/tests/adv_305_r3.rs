//! Adversary round 3 for #305: the pure live-video decisions, public API only. Synthetic values; no network, no clock.

//! Host only: proptest is a host-only dev-dependency of this crate.
#![cfg(not(target_arch = "wasm32"))]
#![expect(
    clippy::arithmetic_side_effects,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "test code over small synthetic constants; a failing helper must fail the test loudly"
)]

use proptest::prelude::*;
use wardenlens_ui::stream::boxes::{BoxReader, fragment_is_keyframe};
use wardenlens_ui::stream::plan::{
    Answer, Class, LIVE_STREAMS_PER_CONNECTION, Protocol, Transport, answer, pick_transport, ws_url,
};
use wardenlens_ui::stream::queue::{AppendQueue, MAX_QUEUE_BYTES, MAX_QUEUE_UNITS};
use wardenlens_ui::stream::{Unit, UnitKind};

// ---- transport (ADR 0008 section 8) ---------------------------------------------------------------------------------

/// Every protocol x class x open-HTTP count: HTTP only for a local client on a multiplexed page below the budget.
#[test]
fn the_transport_is_http_only_below_the_budget_on_h2_for_a_local_client() {
    let counts = [
        0,
        1,
        LIVE_STREAMS_PER_CONNECTION - 1,
        LIVE_STREAMS_PER_CONNECTION,
        LIVE_STREAMS_PER_CONNECTION + 1,
        usize::MAX,
    ];
    for protocol in [Protocol::Multiplexed, Protocol::Http1, Protocol::Unknown] {
        for class in [Class::Local, Class::Remote] {
            for open in counts {
                let want = if protocol == Protocol::Multiplexed
                    && class == Class::Local
                    && open < LIVE_STREAMS_PER_CONNECTION
                {
                    Transport::Http
                } else {
                    Transport::Ws
                };
                assert_eq!(
                    pick_transport(protocol, class, open),
                    want,
                    "{protocol:?} {class:?} {open}"
                );
            }
        }
    }
    assert_eq!(LIVE_STREAMS_PER_CONNECTION, 10);
}

/// Tiles that start one after another on an h2 page: exactly ten get HTTP, whatever the number of tiles.
#[test]
fn a_page_of_many_tiles_opens_exactly_ten_over_http() {
    for tiles in [0_usize, 1, 9, 10, 11, 64] {
        let mut open = 0_usize;
        for _ in 0..tiles {
            if pick_transport(Protocol::Multiplexed, Class::Local, open) == Transport::Http {
                open += 1;
            }
        }
        assert_eq!(open, tiles.min(LIVE_STREAMS_PER_CONNECTION), "{tiles}");
    }
}

/// Only the exact ALPN ids `h2` and `h3` are multiplexed; drafts, case variants, padding and HTTP/1 are not.
#[test]
fn only_exact_h2_and_h3_are_multiplexed() {
    for hop in ["h2", "h3"] {
        assert_eq!(Protocol::from_next_hop(hop), Protocol::Multiplexed, "{hop}");
    }
    // Round 2 of #570 split the rest: exactly the HTTP/1.x ids are a positive reading, everything else is unknown.
    for hop in ["http/1.1", "http/1.0"] {
        assert_eq!(Protocol::from_next_hop(hop), Protocol::Http1, "{hop:?}");
    }
    for hop in [
        "", "h2c", "H2", " h2", "h2 ", "h3-29", "hq", "http/2", "spdy/3",
    ] {
        assert_eq!(Protocol::from_next_hop(hop), Protocol::Unknown, "{hop:?}");
    }
}

// ---- the WebSocket URL ----------------------------------------------------------------------------------------------

/// The socket goes to the page's own origin, so any host the page was loaded from must give a URL. A LAN or docker
/// host name with an underscore (`nvr_1.lan`, `wardenlens_api:8080`) is a valid URL host that Chrome and Firefox load
/// pages from; refusing it makes `run_ws` return `Stop`, and on an HTTP/1.1 page (every tile over the socket) every tile
/// of the live page then shows `failed`.
#[test]
fn a_page_host_with_an_underscore_still_gets_its_socket() {
    for host in ["nvr_1.lan", "wardenlens_api:8080", "_nvr.local"] {
        assert_eq!(
            ws_url("http:", host, "/api/v1/cameras/a/live/ws").as_deref(),
            Some(format!("ws://{host}/api/v1/cameras/a/live/ws").as_str()),
            "{host}"
        );
    }
}

/// The longest DNS name (253 characters) with a five-digit port is a valid page host.
#[test]
fn the_longest_dns_name_with_a_port_still_gets_its_socket() {
    let label = "a".repeat(63);
    let name = format!("{label}.{label}.{label}.{}", "a".repeat(61));
    assert_eq!(name.len(), 253);
    let host = format!("{name}:65535");
    assert!(ws_url("https:", &host, "/p").is_some(), "{}", host.len());
}

// ---- HTTP answers ---------------------------------------------------------------------------------------------------

/// `408` is the API's own answer when a handler outlives the request timeout (`TimeoutLayer`, wardenlens-api lib.rs):
/// a transient server state, not a wrong request. Read as `Refused(Rejected)` it fails the tile for good.
#[test]
fn a_request_timeout_is_retried_not_final() {
    assert!(
        matches!(answer(408, None, None), Answer::Retry { .. }),
        "{:?}",
        answer(408, Some("request_timeout"), None)
    );
    assert!(matches!(
        answer(408, Some("request_timeout"), None),
        Answer::Retry { .. }
    ));
}

// ---- the queue: decodability over a long run ------------------------------------------------------------------------

fn frag(keyframe: bool, len: usize, seq: u64) -> Unit {
    let mut bytes = vec![0_u8; len.max(8)];
    bytes[..8].copy_from_slice(&seq.to_be_bytes());
    Unit {
        kind: UnitKind::Fragment { keyframe },
        bytes,
    }
}

fn seq_of(u: &Unit) -> u64 {
    u64::from_be_bytes(u.bytes[..8].try_into().unwrap())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// A decoder fed what the queue pops never sees a gap: each delta popped directly follows (in server order) the
    /// fragment popped before it, and the first fragment after an init is a keyframe. Fragments never pop out of order,
    /// and the bounds hold after every step.
    #[test]
    fn what_the_queue_pops_is_always_decodable(
        ops in prop::collection::vec((0_u8..10, 0_u8..8, 1_usize..300_000), 1..4000),
    ) {
        let mut q = AppendQueue::new();
        let mut seq = 0_u64;
        let mut last: Option<u64> = None;
        let mut need_key = true;
        // the server starts every stream with an init and a keyframe
        let _ = q.push(Unit { kind: UnitKind::Init, bytes: vec![1; 16] });
        seq += 1;
        let _ = q.push(frag(true, 100, seq));
        for (op, k, len) in ops {
            match op {
                0..=5 => {
                    seq += 1;
                    let len = if k == 7 && op == 0 { 2 * 1024 * 1024 } else { len };
                    let _ = q.push(frag(k == 0, len, seq));
                }
                _ => {
                    if let Some(u) = q.pop() {
                        match u.kind {
                            UnitKind::Init => need_key = true,
                            UnitKind::Fragment { keyframe } => {
                                let s = seq_of(&u);
                                if let Some(prev) = last {
                                    prop_assert!(s > prev, "out of order: {s} after {prev}");
                                }
                                if keyframe {
                                    need_key = false;
                                } else {
                                    prop_assert!(!need_key, "a delta {s} before any keyframe");
                                    prop_assert_eq!(Some(s - 1), last, "a delta after a gap");
                                }
                                last = Some(s);
                            }
                        }
                    }
                }
            }
            prop_assert!(q.bytes() <= MAX_QUEUE_BYTES);
            prop_assert!(q.len() <= MAX_QUEUE_UNITS);
        }
    }

    /// The reader never panics on arbitrary bytes in arbitrary chunks, and never hands out a unit after it ended.
    #[test]
    fn the_box_reader_survives_arbitrary_bytes(
        bytes in prop::collection::vec(any::<u8>(), 0..512),
        cuts in prop::collection::vec(0_usize..512, 0..6),
    ) {
        let mut r = BoxReader::new();
        let mut cuts = cuts;
        cuts.push(bytes.len());
        cuts.sort_unstable();
        let mut at = 0;
        let mut ended = false;
        for c in cuts {
            let c = c.min(bytes.len());
            if c < at { continue; }
            let p = r.push(&bytes[at..c]);
            if ended {
                prop_assert!(p.units.is_empty());
            }
            ended |= p.ended.is_some();
            at = c;
        }
        let _ = r.finish();
        let _ = fragment_is_keyframe(&bytes);
    }
}
