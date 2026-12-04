//! The live route's per-connection media budget, live sub-cap, client class and the pump's stop and
//! subscribe-wait bounds (#500; ADR 0008 sections 4, 6 rule 4, 7 and 8), over the public API.
//! A refusal holds nothing: the hub's own subscription count, the caps and the connection's budget
//! are observed through what the next requests get.

use std::time::Duration;

use axum::http::{StatusCode, header};
use wardenlens_api::{ShutdownSignal, connection_control, shutdown_channel};
use wardenlens_core::live::{
    ClassifierConfig, ClientClassifier, IpNet, LiveEndReason, LiveItem, LiveLimits,
};

use super::support::*;

/// The body of a plain `503`.
const UNAVAILABLE: &str = r#"{"error":"unavailable"}"#;
const WT: Duration = Duration::from_secs(5);

fn net(s: &str) -> IpNet {
    s.parse().unwrap()
}

fn trusting_loopback() -> ClientClassifier {
    ClientClassifier::new(ClassifierConfig {
        trusted_proxies: vec![net("127.0.0.1/32")],
        ..ClassifierConfig::default()
    })
}

/// `(budget, sub_cap)` pairs of the ADR's range: budget 3-12, sub-cap 1 to min(10, budget - 2).
const BUDGETS: &[(u32, u32)] = &[(12, 10), (12, 1), (3, 1), (5, 3), (7, 5), (10, 8), (11, 9)];

fn budget_limits(budget: u32, sub_cap: u32) -> LiveLimits {
    limits(|l| {
        l.max_media_streams_per_connection = budget;
        l.max_live_streams_per_connection = Some(sub_cap);
        l.max_streams = 64;
        l.max_streams_per_principal = 32;
    })
}

fn bound_for(sub_cap: u32) -> usize {
    usize::try_from(sub_cap).unwrap()
}

// ---- per-connection budget and live sub-cap --------------------------------------------------

/// The live sub-cap: exactly `sub_cap` streams on one connection, the next is `503 use_ws` with
/// `Retry-After: 5` and the fixed code, and it subscribed to nothing.
#[tokio::test(start_paused = true)]
async fn the_live_sub_cap_refuses_use_ws_at_every_budget() {
    for &(budget, sub_cap) in BUDGETS {
        let rig = rig_full(
            budget_limits(budget, sub_cap),
            ShutdownSignal::never(),
            Duration::ZERO,
            1,
        );
        let (control, _end) = connection_control(Duration::from_secs(120));
        let mut held = Vec::new();
        for n in 0..sub_cap {
            let resp = rig.get_via(&control, 0, LIVE).await;
            assert_eq!(
                resp.status(),
                StatusCode::OK,
                "{budget}/{sub_cap}: stream {n}"
            );
            held.push(resp);
        }
        assert_eq!(rig.hub.calls(), bound_for(sub_cap));
        let refused = rig.get_via(&control, 0, LIVE).await;
        assert_eq!(
            refused.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "{budget}/{sub_cap}"
        );
        assert_eq!(refused.headers()[header::RETRY_AFTER], "5");
        assert_eq!(text(refused).await, r#"{"error":"use_ws"}"#);
        assert_eq!(rig.hub.calls(), bound_for(sub_cap), "a refusal subscribed");
        assert_eq!(rig.hub.open(), bound_for(sub_cap));
    }
}

/// The budget is per connection: another connection is not counted, and a stream that went away
/// gives its place back when its body is dropped.
#[tokio::test(start_paused = true)]
async fn the_budget_is_per_connection_and_released_when_the_body_drops() {
    let rig = rig_full(
        budget_limits(5, 3),
        ShutdownSignal::never(),
        Duration::ZERO,
        1,
    );
    let (a, _ea) = connection_control(Duration::from_secs(120));
    let (b, _eb) = connection_control(Duration::from_secs(120));
    let mut on_a = Vec::new();
    for _ in 0..3 {
        on_a.push(rig.get_via(&a, 0, LIVE).await);
    }
    assert_eq!(
        rig.get_via(&a, 0, LIVE).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    // Another connection has its own budget.
    let mut on_b = Vec::new();
    for _ in 0..3 {
        let resp = rig.get_via(&b, 0, LIVE).await;
        assert_eq!(resp.status(), StatusCode::OK);
        on_b.push(resp);
    }
    // The handler has long returned; the guard is still held by the body. Dropping one body
    // frees exactly one place.
    drop(on_a.pop());
    let again = rig.get_via(&a, 0, LIVE).await;
    assert_eq!(again.status(), StatusCode::OK);
    assert_eq!(
        rig.get_via(&a, 0, LIVE).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    drop((on_a, on_b, again));
}

/// A request that carries no connection handle (no accept loop) has no connection to count.
#[tokio::test(start_paused = true)]
async fn a_request_with_no_connection_handle_is_not_budgeted() {
    let rig = rig_full(
        budget_limits(3, 1),
        ShutdownSignal::never(),
        Duration::ZERO,
        1,
    );
    let mut held = Vec::new();
    for _ in 0..4 {
        let resp = rig.get(LIVE).await;
        assert_eq!(resp.status(), StatusCode::OK);
        held.push(resp);
    }
}

// Every refusal after the budget guard was taken gives it back: the per-principal `429`, the
// global `503`, a subscribe that timed out and a client that left during the subscribe wait.

#[tokio::test(start_paused = true)]
async fn a_per_principal_refusal_holds_no_budget() {
    // Per-principal cap: principal 0 is refused `429`; principal 1 must still find a free place.
    let rig = rig_full(
        limits(|l| {
            l.max_live_streams_per_connection = Some(2);
            l.max_streams_per_principal = 1;
            l.remote_streams_per_principal = 1;
        }),
        ShutdownSignal::never(),
        Duration::ZERO,
        2,
    );
    let (c, _e) = connection_control(Duration::from_secs(120));
    let first = rig.get_via(&c, 0, LIVE).await;
    assert_eq!(first.status(), StatusCode::OK);
    let over = rig.get_via(&c, 0, LIVE).await;
    assert_eq!(over.status(), StatusCode::TOO_MANY_REQUESTS);
    let second = rig.get_via(&c, 1, LIVE).await;
    assert_eq!(
        second.status(),
        StatusCode::OK,
        "the 429 kept a budget place"
    );
    drop((first, over, second));
}

#[tokio::test(start_paused = true)]
async fn a_global_refusal_holds_no_budget() {
    // Global cap: after the refusal the connection still has room once the first stream ends.
    let rig = rig_full(
        limits(|l| {
            l.max_live_streams_per_connection = Some(2);
            l.max_streams = 1;
            l.max_streams_per_principal = 1;
            l.remote_streams = 1;
            l.remote_streams_per_principal = 1;
        }),
        ShutdownSignal::never(),
        Duration::ZERO,
        2,
    );
    let (c, _e) = connection_control(Duration::from_secs(120));
    let first = rig.get_via(&c, 0, LIVE).await;
    let refused = rig.get_via(&c, 1, LIVE).await;
    assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        text(refused).await,
        UNAVAILABLE,
        "the global cap is a plain 503, not use_ws"
    );
    drop(first);
    until("slot back", || rig.hub.open() == 0).await;
    settle().await;
    let again = rig.get_via(&c, 0, LIVE).await;
    assert_eq!(again.status(), StatusCode::OK);
    // With the leak the connection would now count 2 and answer `use_ws` instead of the global 503.
    let refused = rig.get_via(&c, 1, LIVE).await;
    assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(text(refused).await, UNAVAILABLE);
    drop(again);
}

#[tokio::test(start_paused = true)]
async fn a_subscribe_that_timed_out_holds_no_budget() {
    // A subscribe that did not answer in time.
    let rig = rig_full(
        budget_limits(3, 1),
        ShutdownSignal::never(),
        Duration::ZERO,
        1,
    );
    let (c, _e) = connection_control(Duration::from_secs(120));
    rig.hub.hang(true);
    let timed_out = rig.get_via(&c, 0, LIVE).await;
    assert_eq!(timed_out.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(text(timed_out).await, UNAVAILABLE);
    rig.hub.hang(false);
    let ok = rig.get_via(&c, 0, LIVE).await;
    assert_eq!(
        ok.status(),
        StatusCode::OK,
        "a failed subscribe kept a budget place"
    );
    drop(ok);
}

#[tokio::test(start_paused = true)]
async fn a_client_that_left_during_the_subscribe_holds_no_budget() {
    // A client that left while the subscribe was pending.
    let rig = rig_full(
        budget_limits(3, 1),
        ShutdownSignal::never(),
        Duration::ZERO,
        1,
    );
    let (c, _e) = connection_control(Duration::from_secs(120));
    rig.hub.hang(true);
    let app = rig.app.clone();
    let auth = rig.auth[0].clone();
    let ctl = c.clone();
    let call = tokio::spawn(async move {
        use tower::ServiceExt as _;
        let mut req = request(axum::http::Method::GET, LIVE, Some(&auth));
        req.extensions_mut().insert(ctl);
        app.oneshot(req).await.unwrap()
    });
    until("subscribe called", || rig.hub.calls() == 1).await;
    call.abort();
    let _ = call.await;
    rig.hub.hang(false);
    let ok = rig.get_via(&c, 0, LIVE).await;
    assert_eq!(
        ok.status(),
        StatusCode::OK,
        "an abandoned request kept a budget place"
    );
    drop(ok);
}

/// The check order of ADR 0008 section 6 rule 4: the per-connection budget answers before the
/// per-principal and the global cap, and the class before the budget.
#[tokio::test(start_paused = true)]
async fn the_budget_answers_before_the_per_principal_and_global_caps() {
    let rig = rig_full(
        limits(|l| {
            l.max_live_streams_per_connection = Some(1);
            l.max_streams_per_principal = 1;
            l.remote_streams_per_principal = 1;
            l.max_streams = 1;
            l.remote_streams = 1;
            l.remote_streams_per_principal = 1;
        }),
        ShutdownSignal::never(),
        Duration::ZERO,
        1,
    );
    let (c, _e) = connection_control(Duration::from_secs(120));
    let first = rig.get_via(&c, 0, LIVE).await;
    assert_eq!(first.status(), StatusCode::OK);
    // Over the sub-cap, the per-principal cap and the global cap at once: the budget speaks.
    let refused = rig.get_via(&c, 0, LIVE).await;
    assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(text(refused).await, r#"{"error":"use_ws"}"#);
    // On another connection the same principal gets the per-principal `429`.
    let (d, _e2) = connection_control(Duration::from_secs(120));
    assert_eq!(
        rig.get_via(&d, 0, LIVE).await.status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    drop(first);
}

// ---- the client class ------------------------------------------------------------------------

/// One row: the TCP peer (`None`: no `ConnectInfo`), the extra header lines, whether the default
/// classifier admits it.
type Row = (
    Option<&'static str>,
    &'static [(&'static str, &'static [u8])],
    bool,
);

const CLASS_TABLE: &[Row] = &[
    // Local: loopback, RFC 1918, link-local, ULA outside the tailnet prefix, IPv4-mapped.
    (Some("127.0.0.1:1"), &[], true),
    (Some("10.1.2.3:1"), &[], true),
    (Some("172.16.0.9:1"), &[], true),
    (Some("192.168.1.5:1"), &[], true),
    (Some("169.254.1.1:1"), &[], true),
    (Some("[::1]:1"), &[], true),
    (Some("[fe80::1]:1"), &[], true),
    (Some("[fd00::1]:1"), &[], true),
    (Some("[::ffff:192.168.1.5]:1"), &[], true),
    // Remote: public, CGNAT, tailnet (inside the ULA range), mapped public, global IPv6, no peer.
    (Some("203.0.113.9:1"), &[], false),
    (Some("100.64.0.1:1"), &[], false),
    (Some("[fd7a:115c:a1e0::1]:1"), &[], false),
    (Some("[::ffff:203.0.113.9]:1"), &[], false),
    (Some("[2001:db8::1]:1"), &[], false),
    (None, &[], false),
    // Forwarding headers from a peer that is not a trusted proxy make it Remote.
    (
        Some("127.0.0.1:1"),
        &[("x-forwarded-for", b"192.168.1.5")],
        false,
    ),
    (
        Some("127.0.0.1:1"),
        &[("forwarded", b"for=192.168.1.5")],
        false,
    ),
    (Some("127.0.0.1:1"), &[("x-real-ip", b"192.168.1.5")], false),
    (
        Some("192.168.1.5:1"),
        &[("x-forwarded-for", b"192.168.1.6")],
        false,
    ),
    // A header that is not UTF-8 is a malformed entry: Remote.
    (
        Some("127.0.0.1:1"),
        &[("x-forwarded-for", b"\xff\xfe")],
        false,
    ),
];

#[tokio::test(start_paused = true)]
async fn a_remote_client_is_403_transport_not_allowed_and_holds_nothing() {
    for (n, &(peer, headers, local)) in CLASS_TABLE.iter().enumerate() {
        let rig = rig_with(one_per_principal());
        let resp = rig.get_raw(LIVE, peer, headers).await;
        if local {
            assert_eq!(
                resp.status(),
                StatusCode::OK,
                "row {n}: {peer:?} {headers:?}"
            );
            continue;
        }
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "row {n}: {peer:?} {headers:?}"
        );
        assert_eq!(
            text(resp).await,
            r#"{"error":"transport_not_allowed"}"#,
            "row {n}"
        );
        assert_eq!(rig.hub.calls(), 0, "row {n}: a refused class subscribed");
        // No slot of any kind: the principal's one place is still free.
        assert_eq!(second_status(&rig).await, StatusCode::OK, "row {n}");
    }
}

/// With a trusted proxy the address comes from `X-Forwarded-For` alone (ADR 0008 section 8).
#[tokio::test(start_paused = true)]
async fn the_trusted_proxy_rules_are_applied_to_the_forwarded_client() {
    // (peer, header lines, local)
    let table: &[Row] = &[
        (
            Some("127.0.0.1:1"),
            &[("x-forwarded-for", b"192.168.1.5")],
            true,
        ),
        (
            Some("127.0.0.1:1"),
            &[("x-forwarded-for", b"203.0.113.9")],
            false,
        ),
        // Scanned from the right: the first entry that is not a trusted proxy is the client.
        (
            Some("127.0.0.1:1"),
            &[("x-forwarded-for", b"203.0.113.9, 192.168.1.5")],
            true,
        ),
        (
            Some("127.0.0.1:1"),
            &[("x-forwarded-for", b"192.168.1.5, 203.0.113.9")],
            false,
        ),
        // Malformed entries, `Forwarded` and `X-Real-IP` make it Remote.
        (
            Some("127.0.0.1:1"),
            &[("x-forwarded-for", b"not-an-ip")],
            false,
        ),
        (Some("127.0.0.1:1"), &[("x-forwarded-for", b"")], false),
        (Some("127.0.0.1:1"), &[("x-real-ip", b"192.168.1.5")], false),
        (
            Some("127.0.0.1:1"),
            &[
                ("x-forwarded-for", b"192.168.1.5"),
                ("forwarded", b"for=192.168.1.5"),
            ],
            false,
        ),
        // No header at all from the trusted peer: the peer itself.
        (Some("127.0.0.1:1"), &[], true),
    ];
    for (n, &(peer, headers, local)) in table.iter().enumerate() {
        let rig = rig_classified(
            one_per_principal(),
            ShutdownSignal::never(),
            Duration::ZERO,
            1,
            Some(trusting_loopback()),
        );
        let status = rig.get_raw(LIVE, peer, headers).await.status();
        let want = if local {
            StatusCode::OK
        } else {
            StatusCode::FORBIDDEN
        };
        assert_eq!(status, want, "row {n}: {headers:?}");
    }
}

/// The configured lists decide: an operator who lists a prefix as local gets it local, and a
/// classifier with no local network at all makes everyone remote.
#[tokio::test(start_paused = true)]
async fn the_configured_lists_decide_the_class() {
    let only_documentation = ClassifierConfig {
        local_networks: vec![net("203.0.113.0/24")],
        ..ClassifierConfig::default()
    };
    let nobody = ClassifierConfig {
        local_networks: Vec::new(),
        ..ClassifierConfig::default()
    };
    let table = [
        (only_documentation.clone(), REMOTE, true),
        (only_documentation, LOCAL, false),
        (nobody, LOCAL, false),
    ];
    for (n, (config, peer, local)) in table.into_iter().enumerate() {
        let rig = rig_classified(
            one_per_principal(),
            ShutdownSignal::never(),
            Duration::ZERO,
            1,
            Some(ClientClassifier::new(config)),
        );
        let status = rig.get_as(0, peer, LIVE).await.status();
        let want = if local {
            StatusCode::OK
        } else {
            StatusCode::FORBIDDEN
        };
        assert_eq!(status, want, "row {n}");
    }
}

/// The class is decided before every other refusal of the handler (400, 404, budget), but after
/// authentication.
#[tokio::test(start_paused = true)]
async fn the_class_comes_after_authentication_and_before_the_other_refusals() {
    let rig = rig_full(
        budget_limits(3, 1),
        ShutdownSignal::never(),
        Duration::ZERO,
        1,
    );
    // A remote client with a malformed id, an unknown camera, a bad query: the class speaks.
    for uri in [
        "/api/v1/cameras/CAM_A/live",
        "/api/v1/cameras/nope/live",
        "/api/v1/cameras/cam-a/live?stream=bad",
    ] {
        let resp = rig.get_as(0, REMOTE, uri).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{uri}");
    }
    // Without a credential the answer is still 401.
    let mut req = request_from(axum::http::Method::GET, LIVE, None, REMOTE);
    req.extensions_mut().insert(1u8);
    let resp = {
        use tower::ServiceExt as _;
        rig.app.clone().oneshot(req).await.unwrap()
    };
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    // A local client keeps its 400 and 404.
    assert_eq!(
        rig.get("/api/v1/cameras/cam-a/live?stream=bad")
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        rig.get("/api/v1/cameras/nope/live").await.status(),
        StatusCode::NOT_FOUND
    );
    // A remote client with the budget full: 403, not `use_ws`.
    let (c, _e) = connection_control(Duration::from_secs(120));
    let first = rig.get_via(&c, 0, LIVE).await;
    assert_eq!(first.status(), StatusCode::OK);
    let mut req = request_from(axum::http::Method::GET, LIVE, Some(&rig.auth[0]), REMOTE);
    req.extensions_mut().insert(c.clone());
    let resp = {
        use tower::ServiceExt as _;
        rig.app.clone().oneshot(req).await.unwrap()
    };
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    drop(first);
}

// ---- the subscribe wait is measured from the request start ------------------------------------

/// `(directory delay, sub_start_secs, seconds after which the 503 arrives)`: the wait is
/// `min(sub_start, 25 s - time already spent)`, never below zero.
const WAITS: &[(u64, u32, u64)] = &[
    (0, 30, 25),
    (10, 30, 25),
    (20, 30, 25),
    (24, 30, 25),
    (25, 30, 25),
    (29, 30, 29),
    (20, 2, 22),
    (0, 8, 8),
];

#[tokio::test(start_paused = true)]
async fn the_subscribe_wait_never_outlasts_the_request_timeout_whatever_came_before() {
    for &(delay, sub_start, at) in WAITS {
        let rig = rig_full(
            limits(|l| l.sub_start_secs = sub_start),
            ShutdownSignal::never(),
            Duration::from_secs(delay),
            1,
        );
        rig.hub.hang(true);
        let started = tokio::time::Instant::now();
        let (app, auth) = (rig.app.clone(), rig.auth[0].clone());
        let call = tokio::spawn(async move {
            use tower::ServiceExt as _;
            app.oneshot(request(axum::http::Method::GET, LIVE, Some(&auth)))
                .await
                .unwrap()
        });
        tokio::time::sleep(Duration::from_secs(at).saturating_sub(MS)).await;
        settle().await;
        assert!(
            !call.is_finished(),
            "{delay}/{sub_start}: answered before {at} s"
        );
        tokio::time::sleep(2 * MS).await;
        settle().await;
        let resp = call.await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "{delay}/{sub_start}"
        );
        assert_eq!(resp.headers()[header::RETRY_AFTER], "5");
        assert!(started.elapsed() < Duration::from_secs(30));
    }
}

/// Time spent before the handler is entered (here a slow credential lookup, as a wait for a
/// concurrency slot would be) counts against the subscribe wait too: the request timeout started
/// with the request, not with the handler.
#[tokio::test(start_paused = true)]
async fn time_spent_in_authentication_shortens_the_subscribe_wait() {
    // (authentication delay, directory delay, sub_start_secs, seconds until the 503)
    let table: &[(u64, u64, u32, u64)] = &[
        (20, 0, 30, 25),
        (10, 10, 30, 25),
        (20, 0, 2, 22),
        (5, 0, 8, 8),
    ];
    for &(auth, dir, sub_start, at) in table {
        let rig = rig_built(
            limits(|l| l.sub_start_secs = sub_start),
            ShutdownSignal::never(),
            Duration::from_secs(dir),
            Duration::from_secs(auth),
            1,
            None,
        );
        rig.hub.hang(true);
        let (app, token) = (rig.app.clone(), rig.auth[0].clone());
        let call = tokio::spawn(async move {
            use tower::ServiceExt as _;
            app.oneshot(request(axum::http::Method::GET, LIVE, Some(&token)))
                .await
                .unwrap()
        });
        tokio::time::sleep(Duration::from_secs(at).saturating_sub(MS)).await;
        settle().await;
        assert!(
            !call.is_finished(),
            "{auth}/{dir}/{sub_start}: answered before {at} s"
        );
        tokio::time::sleep(2 * MS).await;
        settle().await;
        let resp = call.await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "{auth}/{dir}/{sub_start}"
        );
        assert_eq!(resp.headers()[header::RETRY_AFTER], "5");
    }
}

// ---- stop while the pump waits for the peer ----------------------------------------------------

/// The stop fires while fragment 2 waits for room behind an untaken fragment 1: fragment 2 is
/// abandoned and the hub cursor goes at once, not at the deadline; the reader that resumes gets
/// fragment 1 and then `wlnd` 5, and is not cut.
#[tokio::test(start_paused = true)]
async fn a_stop_during_the_send_wait_drops_the_chunk_and_the_cursor_at_once() {
    let (trigger, signal) = shutdown_channel();
    let rig = rig_full(one_per_principal(), signal, Duration::ZERO, 1);
    let (mut body, mut end) = opened(&rig).await;
    rig.hub.fragment(0, 1);
    rig.hub.fragment(0, 2);
    settle().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(rig.hub.open(), 1);
    trigger.fire();
    settle().await;
    assert_eq!(
        rig.hub.open(),
        0,
        "the cursor outlived the stop while the pump waited"
    );
    assert!(
        !aborted_now(&mut end),
        "cut at the stop, not at the deadline"
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(chunk(&mut body).await.unwrap(), fragment(1).bytes);
    assert_eq!(
        chunk(&mut body).await.unwrap(),
        wlnd(5),
        "fragment 2 was delivered after the stop"
    );
    assert!(chunk(&mut body).await.is_none());
    assert!(!aborted_now(&mut end));
    settle().await;
    assert_eq!(second_status(&rig).await, StatusCode::OK);
}

/// The same with a non-shutdown end waiting for room: the stop's own end takes its place.
#[tokio::test(start_paused = true)]
async fn a_stop_during_the_send_wait_of_an_end_answers_wlnd_5() {
    let (trigger, signal) = shutdown_channel();
    let rig = rig_full(one_per_principal(), signal, Duration::ZERO, 1);
    let (mut body, mut end) = opened(&rig).await;
    rig.hub.fragment(0, 1);
    rig.hub.push(0, LiveItem::End(LiveEndReason::Lagged));
    settle().await;
    trigger.fire();
    settle().await;
    assert_eq!(chunk(&mut body).await.unwrap(), fragment(1).bytes);
    assert_eq!(chunk(&mut body).await.unwrap(), wlnd(5));
    assert!(chunk(&mut body).await.is_none());
    assert!(!aborted_now(&mut end));
}

/// The stalled reader at the stop is still cut at the deadline of the chunk it did not take, and
/// the slot comes back when the connection ends.
#[tokio::test(start_paused = true)]
async fn a_stop_during_the_send_wait_of_a_stalled_reader_is_still_bounded_by_the_deadline() {
    let (trigger, signal) = shutdown_channel();
    let rig = rig_full(one_per_principal(), signal, Duration::ZERO, 1);
    let (body, mut end) = opened(&rig).await;
    rig.hub.fragment(0, 1);
    rig.hub.fragment(0, 2);
    settle().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    trigger.fire();
    settle().await;
    tokio::time::sleep(Duration::from_secs(4).saturating_sub(MS)).await;
    settle().await;
    assert!(
        !aborted_now(&mut end),
        "cut before the deadline of fragment 1"
    );
    tokio::time::sleep(2 * MS).await;
    settle().await;
    assert!(
        aborted_now(&mut end),
        "a stalled reader outlived the deadline"
    );
    drop(end);
    settle().await;
    assert_eq!(second_status(&rig).await, StatusCode::OK);
    drop(body);
}

/// The stop fires while the pump waits for the reader to take a final `wlnd` that is not the
/// stop's own: the connection is cut at once, the cursor is long gone.
#[tokio::test(start_paused = true)]
async fn a_stop_during_the_reserve_wait_of_a_non_shutdown_end_cuts_at_once() {
    let (trigger, signal) = shutdown_channel();
    let rig = rig_full(one_per_principal(), signal, Duration::ZERO, 1);
    let (body, mut end) = opened(&rig).await;
    rig.hub.push(0, LiveItem::End(LiveEndReason::Lagged));
    settle().await;
    assert!(!aborted_now(&mut end));
    tokio::time::sleep(Duration::from_secs(1)).await;
    trigger.fire();
    settle().await;
    assert!(
        aborted_now(&mut end),
        "the stop did not end the wait for the peer"
    );
    drop(end);
    settle().await;
    assert_eq!(second_status(&rig).await, StatusCode::OK);
    drop(body);
}

/// The stop's own `wlnd` 5 is not raced against the stop it answers: a reader that takes it just
/// before its deadline gets a clean end.
#[tokio::test(start_paused = true)]
async fn the_wlnd_5_that_answers_a_stop_gets_its_full_write_timeout() {
    let (trigger, signal) = shutdown_channel();
    let rig = rig_full(one_per_principal(), signal, Duration::ZERO, 1);
    let (mut body, mut end) = opened(&rig).await;
    // The init segment was taken, so the channel is free: wlnd 5 is queued at once.
    trigger.fire();
    settle().await;
    tokio::time::sleep(WT.saturating_sub(MS)).await;
    settle().await;
    assert!(!aborted_now(&mut end));
    assert_eq!(chunk(&mut body).await.unwrap(), wlnd(5));
    assert!(chunk(&mut body).await.is_none());
    assert!(!aborted_now(&mut end));
}

// ---- chunks absorbed by hyper, then a silent camera ---------------------------------------------

/// The pump cannot see a chunk that hyper absorbed into its own buffers, so a camera that goes
/// silent after it ends the stream by the hub's source stall (here pushed after 10 s), and the
/// connection is cut one write timeout after the end that nobody takes: bounded by the source
/// stall plus the write timeout, not by the 60 s idle bound plus the write timeout.
#[tokio::test(start_paused = true)]
async fn a_silent_camera_after_absorbed_chunks_is_cut_one_write_timeout_after_the_source_stall() {
    let rig = rig_with(one_per_principal());
    let (mut body, mut end) = opened(&rig).await;
    rig.hub.fragment(0, 1);
    // "Taken" by hyper (it left the channel) but never written to the peer.
    assert_eq!(chunk(&mut body).await.unwrap(), fragment(1).bytes);
    tokio::time::sleep(Duration::from_secs(10)).await;
    settle().await;
    assert!(
        !aborted_now(&mut end),
        "a quiet stream was cut before the hub ended it"
    );
    // The hub's source stall ends the epoch: the pump queues the final wlnd; nobody takes it.
    rig.hub.push(0, LiveItem::End(LiveEndReason::Restarted));
    settle().await;
    tokio::time::sleep(WT.saturating_sub(MS)).await;
    settle().await;
    assert!(!aborted_now(&mut end), "cut before the wlnd's own deadline");
    tokio::time::sleep(2 * MS).await;
    settle().await;
    assert!(
        aborted_now(&mut end),
        "an untaken end held the connection past the write timeout"
    );
    assert_eq!(rig.hub.open(), 0);
    drop((body, end));
}
