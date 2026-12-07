//! Adversary round 4 for #305: the pure live-video decisions, public API only. Synthetic values; no network, no clock.
#![cfg(not(target_arch = "wasm32"))]

use wardenlens_ui::stream::plan::{
    Answer, Backoff, DEFAULT_RETRY_SECS, answer, retry_wait_ms, ws_url,
};

// ---- retry wait (ADR 0008 sections 1 and 4) --------------------------------------------------------------------------

/// Tiles refused together (a `503` with `Retry-After: 5` from a global cap, or `source_unavailable`) must not come back
/// together: section 1's backoff is jittered so that they spread. Two tiles that drew different jitter must wait
/// different times on each of their first retries.
#[test]
#[ignore = "fails until #573: jitter the wait when Retry-After dominates"]
fn tiles_told_retry_after_together_do_not_retry_in_lockstep() {
    let Answer::Retry { after_secs } = answer(503, None, Some(5)) else {
        panic!("503 is a retry");
    };
    let mut low = Backoff::new();
    let mut high = Backoff::new();
    let mut lockstep = Vec::new();
    for attempt in 0..4 {
        let a = retry_wait_ms(after_secs, low.next_delay_ms(0));
        let b = retry_wait_ms(after_secs, high.next_delay_ms(1000));
        if a == b {
            lockstep.push((attempt, a));
        }
    }
    assert!(
        lockstep.is_empty(),
        "tiles with jitter 0 and 1000 retried at the same instant on attempts {lockstep:?}"
    );
}

/// The default (no `Retry-After`) has the same problem: a bare `503` makes every tile wait exactly 5 s.
#[test]
#[ignore = "fails until #573: jitter the wait when Retry-After dominates"]
fn a_bare_retry_is_jittered_too() {
    let Answer::Retry { after_secs } = answer(503, None, None) else {
        panic!("503 is a retry");
    };
    assert_eq!(after_secs, DEFAULT_RETRY_SECS);
    let a = retry_wait_ms(after_secs, Backoff::new().next_delay_ms(0));
    let b = retry_wait_ms(after_secs, Backoff::new().next_delay_ms(1000));
    assert_ne!(a, b, "both tiles wait {a} ms");
}

// ---- ws_url ---------------------------------------------------------------------------------------------------------

/// A page loaded from an IPv6 literal (with or without a port) gets its socket on the same origin.
#[test]
fn an_ipv6_page_host_gets_its_socket() {
    for host in ["[::1]", "[::1]:8443", "[fd7a:115c:a1e0::1]:443"] {
        assert_eq!(
            ws_url("https:", host, "/api/v1/cameras/a/live/ws").as_deref(),
            Some(format!("wss://{host}/api/v1/cameras/a/live/ws").as_str()),
            "{host}"
        );
    }
}

/// A path that would add an authority (`//other`) or a fragment cannot move the socket off the page's host.
#[test]
fn a_path_never_moves_the_socket_off_the_page_host() {
    for path in ["//evil.example/x", "/x?y=//evil.example", "/@evil.example"] {
        let url = ws_url("http:", "nvr.lan:8443", path).unwrap();
        assert!(url.starts_with("ws://nvr.lan:8443/"), "{url}");
    }
    for protocol in ["", "ws:", "wss:", "file:", "HTTP:", "javascript:"] {
        assert_eq!(ws_url(protocol, "nvr.lan", "/x"), None, "{protocol}");
    }
}

// ---- socket text (live-ws.schema.json) ------------------------------------------------------------------------------

/// The 408 row and its neighbours: transient statuses retry, a wrong request is final.
#[test]
fn the_status_table_around_408() {
    for status in [408_u16, 429, 500, 502, 503, 504] {
        assert!(
            matches!(answer(status, None, None), Answer::Retry { .. }),
            "{status}"
        );
    }
    for status in [400_u16, 405, 409, 410, 413, 414, 431] {
        assert!(
            matches!(answer(status, None, None), Answer::Refused(_)),
            "{status}"
        );
    }
}
