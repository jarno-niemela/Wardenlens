//! Adversary tests for the live fMP4 route (#301, ADR 0008 sections 4 and 7) over the public API
//! only: `router` + `with_live`, driven with `oneshot` on tokio's paused clock. Synthetic data only.
//! Slots are observed through the caps (a leaked slot turns the next request into `429`), the hub
//! subscriptions through the fake's own count.

use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use super::support::*;
use axum::http::{Method, StatusCode, header};
use tower::ServiceExt as _;
use wardenlens_api::{ShutdownSignal, shutdown_channel};
use wardenlens_core::live::{LiveEndReason, LiveItem, LiveLimits, LiveLimitsInput};

// ---- write timeout with a silent camera (ADR 0008 section 4 R9, ticket criterion 3) ----------

/// The peer took the init segment, then stopped reading: fragment 1 sits in the pump's one-slot
/// channel, untaken. The camera then sends nothing more (a stalled camera, e.g. a flaky one).
/// ADR 0008 section 4 R9: "the permit and the pinned memory are freed within `write_timeout + 1 s`
/// even while the camera is stalled"; section 7: "a fragment the peer does not accept in that
/// time ends the connection". The connection must be aborted at the write timeout.
#[tokio::test(start_paused = true)]
async fn a_reader_that_stops_while_the_camera_is_silent_is_aborted_at_the_write_timeout() {
    let rig = rig_with(LiveLimits::new(LiveLimitsInput::default()).unwrap());
    let (resp, mut end) = rig.get_on_connection(LIVE).await;
    let mut body = resp.into_body();
    assert_eq!(chunk(&mut body).await.unwrap().as_ref(), INIT);
    // The fragment goes into the channel; the peer never takes it. The camera then falls silent.
    rig.hub.fragment(0, 1);
    settle().await;
    // Advance in 1 s steps until the abort (bounded at 400 s), to report when it really comes.
    let mut secs = 0u32;
    while secs < 400 {
        if tokio::time::timeout(Duration::ZERO, end.aborted())
            .await
            .is_ok()
        {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        settle().await;
        secs += 1;
    }
    assert!(
        secs <= 6,
        "a fragment untaken by the peer with the camera silent aborted the connection only after \
         {secs} s (write_timeout 5 s, idle_media 60 s), hub subscriptions open: {}",
        rig.hub.open()
    );
    drop(body);
}

// ---- the request timeout and the subscribe wait ------------------------------------------------

/// `live.sub_start_secs` may be 30 (its documented maximum), which equals the API's 30 s request
/// timeout. Any time spent before the subscribe (here a 1 ms directory lookup) makes the outer
/// timeout fire first, so the client gets `408` without `Retry-After` instead of the documented
/// `503` with `Retry-After: 5`.
#[tokio::test(start_paused = true)]
async fn sub_start_at_its_maximum_answers_503_retry_after_not_408() {
    let rig = rig_full(
        limits(|l| l.sub_start_secs = 30),
        ShutdownSignal::never(),
        MS,
        1,
    );
    rig.hub.hang(true);
    let resp = rig.get(LIVE).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(resp.headers()[header::RETRY_AFTER], "5");
}

// ---- End while a write is blocked ---------------------------------------------------------------

/// The hub ends the cursor (`lagged`) while the pump is blocked writing to a stalled peer. The
/// feed drops the hub subscription at the first end (an ended cursor keeps its hub slot until it
/// is dropped, so it must not outlive the stall), so the cursor is already gone when the write
/// timeout cuts the connection: the end is never delivered, the connection is aborted at the
/// timeout, and nothing the pump holds but the cap slot waits for the connection to end.
#[tokio::test(start_paused = true)]
async fn an_end_queued_behind_a_stalled_write_releases_the_cursor_at_the_write_timeout() {
    let rig = rig_with(LiveLimits::new(LiveLimitsInput::default()).unwrap());
    let (resp, mut end) = rig.get_on_connection(LIVE).await;
    rig.hub.fragment(0, 1);
    rig.hub.push(0, LiveItem::End(LiveEndReason::Lagged));
    settle().await;
    tokio::time::sleep(Duration::from_secs(5) + MS).await;
    tokio::time::timeout(MS, end.aborted())
        .await
        .expect("aborted at the write timeout");
    settle().await;
    assert_eq!(rig.hub.open(), 0, "an ended hub cursor outlived the abort");
    drop((resp, end));
}

// ---- slot and subscription leaks ---------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_client_gone_during_the_subscribe_wait_frees_its_slot() {
    let rig = rig_with(one_per_principal());
    rig.hub.hang(true);
    let app = rig.app.clone();
    let auth = rig.auth[0].clone();
    let call = tokio::spawn(async move {
        app.oneshot(request(Method::GET, LIVE, Some(&auth)))
            .await
            .unwrap()
    });
    until("subscribe called", || rig.hub.calls() == 1).await;
    call.abort();
    let _ = call.await;
    rig.hub.hang(false);
    assert_eq!(second_status(&rig).await, StatusCode::OK);
}

#[tokio::test(start_paused = true)]
async fn a_response_dropped_before_its_body_is_polled_frees_everything() {
    let rig = rig_with(one_per_principal());
    for _ in 0..5 {
        let resp = rig.get(LIVE).await;
        assert_eq!(resp.status(), StatusCode::OK);
        drop(resp);
        until("released", || rig.hub.open() == 0).await;
        settle().await;
    }
    assert_eq!(second_status(&rig).await, StatusCode::OK);
}

#[tokio::test(start_paused = true)]
async fn an_end_before_any_fragment_gives_init_then_wlnd_and_frees_the_slot() {
    let rig = rig_with(one_per_principal());
    let resp = rig.get(LIVE).await;
    rig.hub.push(0, LiveItem::End(LiveEndReason::Restarted));
    let mut body = resp.into_body();
    assert_eq!(chunk(&mut body).await.unwrap().as_ref(), INIT);
    assert_eq!(chunk(&mut body).await.unwrap(), wlnd(1));
    assert!(chunk(&mut body).await.is_none());
    until("released", || rig.hub.open() == 0).await;
    settle().await;
    assert_eq!(second_status(&rig).await, StatusCode::OK);
}

#[tokio::test(start_paused = true)]
async fn a_hub_that_goes_away_mid_stream_ends_source_lost_and_frees_the_slot() {
    let rig = rig_with(one_per_principal());
    let resp = rig.get(LIVE).await;
    let mut body = resp.into_body();
    assert_eq!(chunk(&mut body).await.unwrap().as_ref(), INIT);
    rig.hub.fragment(0, 1);
    assert_eq!(chunk(&mut body).await.unwrap(), fragment(1).bytes);
    // The hub drops the sender: the fake's cursor ends `source_lost`.
    rig.hub.drop_feeds();
    assert_eq!(chunk(&mut body).await.unwrap(), wlnd(3));
    assert!(chunk(&mut body).await.is_none());
    settle().await;
    assert_eq!(second_status(&rig).await, StatusCode::OK);
}

/// The stop fires while media is queued for a reader that keeps reading: the next thing the
/// reader gets must be `wlnd` 5, not more fragments. The pump's `select!` is unbiased, so each
/// round picks the stop or the next fragment at random; 32 rounds make a lost race all but certain
/// to show (a pass by luck has probability below 2^-32 per round when the race is lost half the
/// time). Counted over the rounds, not timed.
#[tokio::test(start_paused = true)]
async fn a_fired_stop_is_the_next_thing_a_reader_gets_even_with_media_queued() {
    let mut late = Vec::new();
    for round in 0..32u32 {
        let (trigger, signal) = shutdown_channel();
        let rig = rig_full(one_per_principal(), signal, Duration::ZERO, 1);
        let resp = rig.get(LIVE).await;
        let mut body = resp.into_body();
        assert_eq!(chunk(&mut body).await.unwrap().as_ref(), INIT);
        settle().await;
        // No await between these: the pump sees the media and the stop at the same time.
        for seq in 1..=8 {
            rig.hub.fragment(0, seq);
        }
        trigger.fire();
        let mut extra = 0usize;
        loop {
            let c = chunk(&mut body).await.unwrap();
            if c == wlnd(5) {
                break;
            }
            extra += 1;
        }
        assert!(chunk(&mut body).await.is_none(), "bytes after wlnd");
        if extra > 0 {
            late.push((round, extra));
        }
        until("released", || rig.hub.open() == 0).await;
        settle().await;
        assert_eq!(second_status(&rig).await, StatusCode::OK);
    }
    assert!(
        late.is_empty(),
        "fragments were streamed after the stop fired, (round, fragments): {late:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_stop_during_the_subscribe_wait_holds_no_slot_afterwards() {
    let (trigger, signal) = shutdown_channel();
    let rig = rig_full(one_per_principal(), signal, Duration::ZERO, 1);
    rig.hub.hang(true);
    let app = rig.app.clone();
    let auth = rig.auth[0].clone();
    let call = tokio::spawn(async move {
        app.oneshot(request(Method::GET, LIVE, Some(&auth)))
            .await
            .unwrap()
    });
    until("subscribe called", || rig.hub.calls() == 1).await;
    trigger.fire();
    let resp = call.await.unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    rig.hub.hang(false);
    assert_eq!(second_status(&rig).await, StatusCode::OK);
}

// ---- framing over many fragments ----------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_long_stream_is_init_then_every_fragment_in_order_then_one_wlnd() {
    let rig = rig_with(LiveLimits::new(LiveLimitsInput::default()).unwrap());
    let resp = rig.get(LIVE).await;
    let mut want = INIT.to_vec();
    for seq in 1..=500u64 {
        rig.hub.fragment(0, seq);
        want.extend_from_slice(&fragment(seq).bytes);
    }
    rig.hub.push(0, LiveItem::End(LiveEndReason::Lagged));
    // Items after the end must never reach the client.
    rig.hub.fragment(0, 501);
    want.extend_from_slice(&wlnd(2));
    let mut body = resp.into_body();
    let mut got = Vec::new();
    let mut frames = 0usize;
    while let Some(c) = chunk(&mut body).await {
        got.extend_from_slice(&c);
        frames += 1;
    }
    assert_eq!(got, want);
    assert_eq!(frames, 1 + 500 + 1, "one fragment per body frame");
    until("released", || rig.hub.open() == 0).await;
}

// ---- caps under concurrency ----------------------------------------------------------------------

/// Sixteen requests from two principals, each on its own OS thread and runtime, released together
/// by a barrier: the caps (5 global, 3 per principal) admit exactly 5, never more.
#[test]
fn concurrent_requests_at_the_cap_never_overshoot() {
    for _round in 0..50 {
        let rig = {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap();
            let _g = rt.enter();
            rig_full(
                limits(|l| {
                    l.max_streams = 5;
                    l.max_streams_per_principal = 3;
                    l.remote_streams = 2;
                    l.remote_streams_per_principal = 1;
                }),
                ShutdownSignal::never(),
                Duration::ZERO,
                2,
            )
        };
        let barrier = Arc::new(std::sync::Barrier::new(16));
        let (tx, rx) = std::sync::mpsc::channel();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let stop_rx = Arc::new(Mutex::new(stop_rx));
        let mut threads = Vec::new();
        for i in 0..16usize {
            let app = rig.app.clone();
            let auth = rig.auth[i % 2].clone();
            let barrier = Arc::clone(&barrier);
            let tx = tx.clone();
            let stop_rx = Arc::clone(&stop_rx);
            threads.push(std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build()
                    .unwrap();
                rt.block_on(async move {
                    let req = request(Method::GET, LIVE, Some(&auth));
                    barrier.wait();
                    let resp = app.oneshot(req).await.unwrap();
                    let status = resp.status();
                    tx.send((i % 2, status)).unwrap();
                    // Keep an admitted stream (and its pump on this runtime) open until told.
                    let _ = stop_rx.lock().unwrap().recv();
                    drop(resp);
                });
            }));
        }
        drop(tx);
        let mut per = [0usize; 2];
        for _ in 0..16 {
            let (who, status) = rx
                .recv_timeout(Duration::from_secs(60))
                .expect("hang guard");
            match status {
                StatusCode::OK => per[who] += 1,
                StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE => {}
                other => panic!("unexpected {other}"),
            }
        }
        for _ in 0..16 {
            let _ = stop_tx.send(());
        }
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(per[0] + per[1], 5, "global cap of 5: {per:?}");
        assert!(per.iter().all(|&n| n <= 3), "per-principal cap 3: {per:?}");
    }
}

// ---- methods and HEAD ------------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn every_method_but_get_is_405_or_401_and_subscribes_nothing() {
    let rig = rig_with(one_per_principal());
    let methods = [
        Method::HEAD,
        Method::POST,
        Method::PUT,
        Method::PATCH,
        Method::DELETE,
        Method::OPTIONS,
        Method::TRACE,
        Method::from_bytes(b"PROPFIND").unwrap(),
    ];
    for m in methods {
        let with = rig
            .app
            .clone()
            .oneshot(request(m.clone(), LIVE, Some(&rig.auth[0])))
            .await
            .unwrap();
        assert_eq!(with.status(), StatusCode::METHOD_NOT_ALLOWED, "{m}");
        assert_eq!(with.headers()[header::ALLOW], "GET", "{m}");
        let without = rig
            .app
            .clone()
            .oneshot(request(m.clone(), LIVE, None))
            .await
            .unwrap();
        assert_eq!(without.status(), StatusCode::UNAUTHORIZED, "{m}");
        let cam_b = rig
            .app
            .clone()
            .oneshot(request(
                m.clone(),
                "/api/v1/cameras/cam-a/live?stream=main",
                Some(&rig.auth[0]),
            ))
            .await
            .unwrap();
        assert_eq!(cam_b.status(), StatusCode::METHOD_NOT_ALLOWED, "{m}");
    }
    assert_eq!(rig.hub.calls(), 0);
    assert_eq!(second_status(&rig).await, StatusCode::OK);
}

// ---- query edge cases -----------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn query_edge_cases_are_400_and_take_no_slot() {
    let long_ok_len = format!("{LIVE}?x={}", "y".repeat(254));
    let cases = [
        "?stream=main;mode=all",
        "?stream=main%26mode=all",
        "?stream=main&&mode=all",
        "?&stream=main",
        "?=main",
        "?stream==main",
        "?stream=main=",
        "?stream=+main",
        "?stream=main+",
        "?stream=%20main",
        "?mode=%00",
        "?stream=main&mode=all&stream=sub",
        "?stream=sub&STREAM=sub",
        "?stream%3Dmain",
        "?mode=keyframes&mode=keyframes",
        "?stream=m%61in",
        "?access_token=abc",
    ];
    let rig = rig_with(one_per_principal());
    for q in cases {
        let resp = rig.get(&format!("{LIVE}{q}")).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{q}");
    }
    let resp = rig.get(&long_ok_len).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(rig.hub.calls(), 0);
    // The bare `?` is the defaults.
    let resp = rig.get(&format!("{LIVE}?")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["wardenlens-live-stream"], "sub");
}
