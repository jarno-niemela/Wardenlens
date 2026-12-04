//! Adversary round 1 of #500: the subscribe wait against the request timeout's real start, the
//! classifier through the route with mapped, IPv6 and trusted-proxy chains, the budget across
//! sequential (keep-alive) requests and the shutdown edges. Synthetic data, paused clock.

use std::time::Duration;

use axum::http::{Method, StatusCode, header};
use tower::ServiceExt as _;
use wardenlens_api::{ShutdownSignal, connection_control, shutdown_channel};
use wardenlens_core::live::{ClassifierConfig, ClientClassifier, IpNet, LiveEndReason, LiveItem};

use super::support::*;

fn net(s: &str) -> IpNet {
    s.parse().unwrap()
}

// ---- the subscribe wait and the concurrency queue ---------------------------------------------

/// The request timeout (`TimeoutLayer`) sits **inside** the in-flight limit
/// (`ConcurrencyLimitLayer`, 64), so a request that waited for an in-flight permit has not used
/// any of its 30 s yet. The subscribe wait is clamped only so that its `503` beats the `408`;
/// time spent queued for a permit must therefore not shorten it. Here 64 live requests hang in
/// their subscribe wait (`sub_start_secs` 20) and fill every in-flight permit; a 65th request is
/// queued until they are answered at t = 20 s, enters the handler then, and must be given its own
/// 20 s subscribe wait (answer at t = 40 s, well before its 408 at t = 50 s). Observed: it is
/// answered `503` at t = 25 s, after a 5 s wait, because the start was stamped outside the queue.
#[ignore = "#513: RequestStart is stamped outside the concurrency limit"]
#[tokio::test(start_paused = true)]
async fn time_queued_for_an_in_flight_permit_does_not_shorten_the_subscribe_wait() {
    let rig = rig_full(
        limits(|l| {
            l.sub_start_secs = 20;
            l.max_streams = 64;
            l.max_streams_per_principal = 32;
        }),
        ShutdownSignal::never(),
        Duration::ZERO,
        3,
    );
    rig.hub.hang(true);
    let mut fillers = Vec::new();
    for n in 0..64usize {
        let (app, auth) = (rig.app.clone(), rig.auth[n % 2].clone());
        fillers.push(tokio::spawn(async move {
            app.oneshot(request(Method::GET, LIVE, Some(&auth)))
                .await
                .unwrap()
        }));
    }
    until("64 subscribes pending", || rig.hub.calls() == 64).await;
    let (app, auth) = (rig.app.clone(), rig.auth[2].clone());
    let t0 = tokio::time::Instant::now();
    let queued = tokio::spawn(async move {
        let resp = app
            .oneshot(request(Method::GET, LIVE, Some(&auth)))
            .await
            .unwrap();
        (resp, t0.elapsed())
    });
    settle().await;
    assert_eq!(rig.hub.calls(), 64, "the 65th request was not queued");
    // The fillers are answered at t = 20 s and the queued request enters the handler.
    tokio::time::sleep(Duration::from_secs(20) + MS).await;
    settle().await;
    for f in fillers {
        assert_eq!(f.await.unwrap().status(), StatusCode::SERVICE_UNAVAILABLE);
    }
    until("the queued request subscribed", || rig.hub.calls() == 65).await;
    // At t = 26 s it has waited 6 s of its own 20 s subscribe wait.
    tokio::time::sleep(Duration::from_secs(6)).await;
    settle().await;
    if queued.is_finished() {
        let (resp, at) = queued.await.unwrap();
        panic!(
            "the queued request was answered {} at {at:?}: a subscribe wait of about 5 s, not 20 s",
            resp.status()
        );
    }
    tokio::time::sleep(Duration::from_secs(15)).await;
    settle().await;
    let (resp, at) = queued.await.unwrap();
    assert!(at >= Duration::from_secs(40), "{at:?}");
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(resp.headers()[header::RETRY_AFTER], "5");
}

/// A subscribe that answers at once still succeeds when authentication used up the whole ceiling:
/// a zero wait polls the subscription once instead of refusing it unseen.
#[tokio::test(start_paused = true)]
async fn a_ready_subscribe_succeeds_even_when_nothing_of_the_ceiling_is_left() {
    for auth_delay in [25u64, 27, 29] {
        let rig = rig_built(
            limits(|l| l.sub_start_secs = 30),
            ShutdownSignal::never(),
            Duration::ZERO,
            Duration::from_secs(auth_delay),
            1,
            None,
        );
        let resp = rig.get(LIVE).await;
        assert_eq!(resp.status(), StatusCode::OK, "auth took {auth_delay} s");
    }
}

/// With nothing of the ceiling left and a hanging subscribe, the answer is the `503`, never the
/// outer `408`.
#[tokio::test(start_paused = true)]
async fn a_hanging_subscribe_after_a_slow_auth_is_503_not_408() {
    let rig = rig_built(
        limits(|l| l.sub_start_secs = 30),
        ShutdownSignal::never(),
        Duration::ZERO,
        Duration::from_millis(29_900),
        1,
        None,
    );
    rig.hub.hang(true);
    let resp = rig.get(LIVE).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(resp.headers()[header::RETRY_AFTER], "5");
    assert_eq!(text(resp).await, r#"{"error":"unavailable"}"#);
}

// ---- the class through the route --------------------------------------------------------------

type Row = (&'static str, &'static [(&'static str, &'static [u8])], bool);

const CHAIN_TABLE: &[Row] = &[
    // A v4-mapped loopback peer is the trusted proxy (stored in IPv4 form).
    (
        "[::ffff:127.0.0.1]:1",
        &[("x-forwarded-for", b"192.168.1.5")],
        true,
    ),
    (
        "[::ffff:127.0.0.1]:1",
        &[("x-forwarded-for", b"203.0.113.9")],
        false,
    ),
    ("127.0.0.1:1", &[("x-forwarded-for", b"192.168.1.5")], true),
    // IPv6 proxy, IPv6 clients.
    ("[::1]:1", &[("x-forwarded-for", b"fd00::5")], true),
    ("[::1]:1", &[("x-forwarded-for", b"fe80::5")], true),
    ("[::1]:1", &[("x-forwarded-for", b"2001:db8::5")], false),
    (
        "[::1]:1",
        &[("x-forwarded-for", b"fd7a:115c:a1e0::5")],
        false,
    ),
    (
        "[::1]:1",
        &[("x-forwarded-for", b"::ffff:100.64.0.1")],
        false,
    ),
    (
        "[::1]:1",
        &[("x-forwarded-for", b"::ffff:192.168.1.5")],
        true,
    ),
    // A chain through two trusted proxies: the first untrusted entry from the right.
    (
        "[::1]:1",
        &[(
            "x-forwarded-for",
            b"203.0.113.9, 192.168.1.5, ::1, 127.0.0.1",
        )],
        true,
    ),
    (
        "[::1]:1",
        &[(
            "x-forwarded-for",
            b"192.168.1.5, 203.0.113.9, ::1, 127.0.0.1",
        )],
        false,
    ),
    // A client spoofing a local entry: the proxy appends the real address on the right.
    (
        "[::1]:1",
        &[
            ("x-forwarded-for", b"192.168.1.5"),
            ("x-forwarded-for", b"203.0.113.9"),
        ],
        false,
    ),
    // An all-trusted chain: the leftmost entry (a loopback proxy) is Local.
    ("[::1]:1", &[("x-forwarded-for", b"127.0.0.1, ::1")], true),
    // Malformed entries fail closed: port, brackets, zone id, empty entry, trailing comma.
    ("[::1]:1", &[("x-forwarded-for", b"192.168.1.5:443")], false),
    ("[::1]:1", &[("x-forwarded-for", b"[fd00::5]")], false),
    ("[::1]:1", &[("x-forwarded-for", b"fe80::5%eth0")], false),
    (
        "[::1]:1",
        &[("x-forwarded-for", b"192.168.1.5,,127.0.0.1")],
        false,
    ),
    ("[::1]:1", &[("x-forwarded-for", b"192.168.1.5,")], false),
    ("[::1]:1", &[("x-forwarded-for", b" ")], false),
    // A spoofed header through an untrusted local peer: Remote whatever it says.
    ("192.168.1.7:1", &[("x-forwarded-for", b"127.0.0.1")], false),
    ("[fd00::7]:1", &[("x-forwarded-for", b"::1")], false),
    (
        "[::ffff:192.168.1.7]:1",
        &[("x-real-ip", b"127.0.0.1")],
        false,
    ),
    // A trusted peer with only `Forwarded` or only `X-Real-IP`.
    ("[::1]:1", &[("forwarded", b"for=\"[fd00::5]\"")], false),
    ("[::1]:1", &[("x-real-ip", b"fd00::5")], false),
    // IPv4-compatible (deprecated) and NAT64 forms are not loopback/private: Remote.
    ("[::127.0.0.1]:1", &[], false),
    ("[64:ff9b::c0a8:105]:1", &[], false),
];

/// Mapped, IPv6 and proxy-chain edges with a classifier trusting the loopback proxies (both
/// families, one of them written in mapped form).
#[tokio::test(start_paused = true)]
async fn mapped_ipv6_and_proxy_chains_are_classed_as_the_adr_says() {
    let classifier = || {
        ClientClassifier::new(ClassifierConfig {
            trusted_proxies: vec![net("::ffff:127.0.0.1/128"), net("::1/128")],
            ..ClassifierConfig::default()
        })
    };
    let table = CHAIN_TABLE;
    for (n, &(peer, headers, local)) in table.iter().enumerate() {
        let rig = rig_classified(
            one_per_principal(),
            ShutdownSignal::never(),
            Duration::ZERO,
            1,
            Some(classifier()),
        );
        let mut b = axum::http::Request::builder()
            .uri(LIVE)
            .header(header::AUTHORIZATION, &rig.auth[0]);
        for (name, value) in headers {
            b = b.header(*name, *value);
        }
        let mut req = b.body(axum::body::Body::empty()).unwrap();
        req.extensions_mut().insert(axum::extract::ConnectInfo(
            peer.parse::<std::net::SocketAddr>().unwrap(),
        ));
        let resp = rig.app.clone().oneshot(req).await.unwrap();
        let want = if local {
            StatusCode::OK
        } else {
            StatusCode::FORBIDDEN
        };
        assert_eq!(resp.status(), want, "row {n}: {peer} {headers:?}");
        if !local {
            assert_eq!(rig.hub.calls(), 0, "row {n}: a refused class subscribed");
        }
    }
}

/// The class is decided from the peer of each request, not cached per connection: a `Remote`
/// request on a connection that also carries `Local` ones takes no budget place.
#[tokio::test(start_paused = true)]
async fn a_remote_refusal_on_a_shared_connection_takes_no_budget_place() {
    let rig = rig_full(
        limits(|l| {
            l.max_media_streams_per_connection = 3;
            l.max_live_streams_per_connection = Some(1);
        }),
        ShutdownSignal::never(),
        Duration::ZERO,
        1,
    );
    let (c, _e) = connection_control(Duration::from_secs(120));
    for _ in 0..5 {
        let mut req = request_from(Method::GET, LIVE, Some(&rig.auth[0]), REMOTE);
        req.extensions_mut().insert(c.clone());
        let resp = rig.app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }
    let ok = rig.get_via(&c, 0, LIVE).await;
    assert_eq!(ok.status(), StatusCode::OK);
    drop(ok);
}

// ---- the budget across sequential requests ------------------------------------------------------

/// HTTP/1 keep-alive: one stream at a time, many in sequence on one connection. Each ends a
/// different way (a clean `wlnd` end read to the last byte, a body dropped mid-stream, a body
/// dropped before the first byte); with a sub-cap of 1 the next stream must be admitted every
/// time, for many rounds (no drift of the counter).
#[tokio::test(start_paused = true)]
async fn sequential_streams_on_one_connection_never_drift_the_budget() {
    let rig = rig_full(
        limits(|l| {
            l.max_media_streams_per_connection = 3;
            l.max_live_streams_per_connection = Some(1);
            l.max_streams_per_principal = 1;
            l.remote_streams_per_principal = 1;
        }),
        ShutdownSignal::never(),
        Duration::ZERO,
        1,
    );
    let (c, _e) = connection_control(Duration::from_secs(120));
    for round in 0..60usize {
        let resp = rig.get_via(&c, 0, LIVE).await;
        assert_eq!(resp.status(), StatusCode::OK, "round {round}");
        let mut body = resp.into_body();
        match round % 3 {
            0 => {
                assert_eq!(chunk(&mut body).await.unwrap().as_ref(), INIT);
                settle().await;
                rig.hub.push(round, LiveItem::End(LiveEndReason::Restarted));
                assert_eq!(chunk(&mut body).await.unwrap(), wlnd(1));
                assert!(chunk(&mut body).await.is_none());
                drop(body);
            }
            1 => {
                assert_eq!(chunk(&mut body).await.unwrap().as_ref(), INIT);
                settle().await;
                rig.hub.fragment(round, 1);
                drop(body);
            }
            _ => drop(body),
        }
        // While the old stream's pump unwinds, the budget must already be free (the guard is in
        // the body); the per-principal cap of 1 may still answer 429 for a moment.
        until("the slot came back", || rig.hub.open() == 0).await;
        settle().await;
    }
}

/// The budget refusal itself, repeated many times on a full connection, never leaks a place.
#[tokio::test(start_paused = true)]
async fn repeated_use_ws_refusals_take_nothing() {
    let rig = rig_full(
        limits(|l| {
            l.max_media_streams_per_connection = 3;
            l.max_live_streams_per_connection = Some(1);
        }),
        ShutdownSignal::never(),
        Duration::ZERO,
        1,
    );
    let (c, _e) = connection_control(Duration::from_secs(120));
    let held = rig.get_via(&c, 0, LIVE).await;
    for _ in 0..100 {
        let r = rig.get_via(&c, 0, LIVE).await;
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(text(r).await, r#"{"error":"use_ws"}"#);
    }
    assert_eq!(rig.hub.calls(), 1);
    drop(held);
    settle().await;
    let again = rig.get_via(&c, 0, LIVE).await;
    assert_eq!(again.status(), StatusCode::OK);
}

// ---- shutdown edges -----------------------------------------------------------------------------

/// A stop that fired before the request: the stream ends with `wlnd` 5 at once, never hangs, and
/// gives back its slot and budget place.
#[tokio::test(start_paused = true)]
async fn a_request_after_the_stop_ends_at_once_and_holds_nothing() {
    let (trigger, signal) = shutdown_channel();
    trigger.fire();
    let rig = rig_full(one_per_principal(), signal, Duration::ZERO, 1);
    let (c, mut end) = connection_control(Duration::from_secs(120));
    for _ in 0..3 {
        let resp = rig.get_via(&c, 0, LIVE).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let mut body = resp.into_body();
        let mut last = None;
        while let Some(b) = chunk(&mut body).await {
            last = Some(b);
        }
        assert_eq!(last.unwrap(), wlnd(5));
        drop(body);
        until("slot back", || rig.hub.open() == 0).await;
        settle().await;
    }
    assert!(!aborted_now(&mut end));
}

/// The stop fires while the pump is in the reserve wait of the stop's own `wlnd` 5 and the body is
/// then dropped: no cut, no panic, everything released.
#[tokio::test(start_paused = true)]
async fn a_body_dropped_during_the_wait_for_wlnd_5_releases_everything_without_a_cut() {
    let (trigger, signal) = shutdown_channel();
    let rig = rig_full(one_per_principal(), signal, Duration::ZERO, 1);
    let (body, mut end) = opened(&rig).await;
    trigger.fire();
    settle().await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    drop(body);
    settle().await;
    assert!(!aborted_now(&mut end));
    assert_eq!(rig.hub.open(), 0);
    assert_eq!(second_status(&rig).await, StatusCode::OK);
}

/// A stop during a send wait whose reader never resumes: the cut comes at the deadline of the
/// untaken chunk, and the stop fired twice changes nothing.
#[tokio::test(start_paused = true)]
async fn a_second_stop_during_the_wait_does_not_cut_early() {
    let (trigger, signal) = shutdown_channel();
    let rig = rig_full(one_per_principal(), signal, Duration::ZERO, 1);
    let (body, mut end) = opened(&rig).await;
    rig.hub.fragment(0, 1);
    rig.hub.fragment(0, 2);
    settle().await;
    trigger.fire();
    settle().await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    trigger.fire();
    settle().await;
    assert!(!aborted_now(&mut end), "a repeated stop cut early");
    tokio::time::sleep(Duration::from_secs(4)).await;
    settle().await;
    assert!(aborted_now(&mut end));
    drop((body, end));
}
