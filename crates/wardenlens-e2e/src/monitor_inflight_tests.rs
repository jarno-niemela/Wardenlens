//! #494: the monitor keeps the requests in flight (ADR 0011 section 5 item 6) from the `Network` events of the
//! allowed targets, and the page gets reduced motion emulated from its first document.

use super::*;

fn will_be_sent(session: &str, id: &str, url: &str, kind: &str) -> Value {
    event(
        "Network.requestWillBeSent",
        session,
        &json!({"requestId": id, "type": kind, "request": {"url": url, "method": "GET"}}),
    )
}

fn finished(session: &str, id: &str) -> Value {
    event(
        "Network.loadingFinished",
        session,
        &json!({"requestId": id}),
    )
}

fn failed(session: &str, id: &str) -> Value {
    event(
        "Network.loadingFailed",
        session,
        &json!({"requestId": id, "errorText": "net::ERR_FAILED"}),
    )
}

#[tokio::test]
async fn a_request_is_in_flight_from_its_event_until_it_finishes_or_fails() {
    let r = rig();
    r.peer.push(&will_be_sent("S1", "1", "http://h/a", "Fetch"));
    r.peer
        .push(&will_be_sent("S1", "2", "http://h/b", "Script"));
    r.peer.push(&will_be_sent("S1", "3", "http://h/c", "Image"));
    fence(&r.cdp).await;
    assert_eq!(
        r.layers.requests_in_flight(),
        ["http://h/a", "http://h/b", "http://h/c"]
    );
    r.peer.push(&finished("S1", "1"));
    fence(&r.cdp).await;
    assert_eq!(r.layers.requests_in_flight(), ["http://h/b", "http://h/c"]);
    r.peer.push(&failed("S1", "2"));
    fence(&r.cdp).await;
    assert_eq!(r.layers.requests_in_flight(), ["http://h/c"]);
    r.peer.push(&finished("S1", "3"));
    fence(&r.cdp).await;
    assert!(r.layers.requests_in_flight().is_empty());
    assert_eq!(r.layers.requests_counted(), 3);
    r.done();
}

/// `/r` to `/final` is two events for one id (M18): one entry, and one end empties the set.
#[tokio::test]
async fn a_redirect_is_one_request() {
    let r = rig();
    r.peer.push(&will_be_sent("S1", "7", "http://h/r", "Fetch"));
    r.peer.push(&event(
        "Network.requestWillBeSent",
        "S1",
        &json!({"requestId": "7", "type": "Fetch",
                "request": {"url": "http://h/final"},
                "redirectResponse": {"status": 302, "url": "http://h/r"}}),
    ));
    fence(&r.cdp).await;
    assert_eq!(r.layers.requests_in_flight(), ["http://h/final"]);
    r.peer.push(&finished("S1", "7"));
    fence(&r.cdp).await;
    assert!(r.layers.requests_in_flight().is_empty());
    r.done();
}

#[tokio::test]
async fn long_lived_requests_are_never_counted() {
    let r = rig();
    for (i, (url, kind)) in [
        ("http://h/api/v1/cameras/a/live", "Fetch"),
        ("http://h/api/v1/cameras/a/live/ws?x=1", "Fetch"),
        ("http://h/api/v1/events/ws", "Fetch"),
        ("http://h/api/v1/ws", "Fetch"),
        ("http://h/stream", "EventSource"),
        ("ws://h/socket", "WebSocket"),
        ("http://h/clip", "Media"),
    ]
    .into_iter()
    .enumerate()
    {
        r.peer
            .push(&will_be_sent("S1", &format!("x{i}"), url, kind));
    }
    fence(&r.cdp).await;
    assert!(r.layers.requests_in_flight().is_empty());
    assert_eq!(r.layers.requests_counted(), 0);
    r.done();
}

/// Ids are the target's own: a finish in another session ends nothing, and an event without a session is
/// ignored.
#[tokio::test]
async fn the_session_is_part_of_the_key() {
    let r = rig();
    r.peer.push(&will_be_sent("S1", "1", "http://h/a", "Fetch"));
    r.peer.push(&will_be_sent("S2", "1", "http://h/b", "Fetch"));
    r.peer.push(&finished("S2", "1"));
    r.peer.push(&json!({"method": "Network.requestWillBeSent",
        "params": {"requestId": "9", "type": "Fetch", "request": {"url": "http://h/no-session"}}}));
    r.peer
        .push(&json!({"method": "Network.loadingFinished", "params": {"requestId": "1"}}));
    fence(&r.cdp).await;
    assert_eq!(r.layers.requests_in_flight(), ["http://h/a"]);
    r.done();
}

#[tokio::test]
async fn an_event_without_a_request_id_counts_nothing() {
    let r = rig();
    r.peer.push(&event(
        "Network.requestWillBeSent",
        "S1",
        &json!({"type": "Fetch", "request": {"url": "http://h/a"}}),
    ));
    fence(&r.cdp).await;
    assert!(r.layers.requests_in_flight().is_empty());
    r.done();
}

/// A refused target's requests are failed, whatever they are: they never hold the page's wait.
#[tokio::test]
async fn a_refused_targets_requests_are_not_counted() {
    let mut r = rig();
    r.peer
        .push(&attached(Some("S1"), "P", "page", "about:blank", true));
    r.ready().await.unwrap();
    r.peer
        .push(&attached(Some("S2"), "W", "other", "http://h/popup", true));
    r.peer.expect("Runtime.runIfWaitingForDebugger", 2).await;
    r.peer
        .push(&will_be_sent("S2", "1", "http://h/popup", "Document"));
    r.peer
        .push(&will_be_sent("S1", "1", "http://h/page", "Document"));
    fence(&r.cdp).await;
    assert_eq!(r.layers.requests_in_flight(), ["http://h/page"]);
    r.done();
}

/// A target that detaches takes its requests with it: nothing else would ever end them.
#[tokio::test]
async fn a_detached_target_takes_its_requests_and_only_its_own() {
    let r = rig();
    r.peer.push(&will_be_sent("S1", "1", "http://h/a", "Fetch"));
    r.peer.push(&will_be_sent("S2", "1", "http://h/b", "Fetch"));
    r.peer
        .push(&json!({"method": "Target.detachedFromTarget", "params": {"sessionId": "S1"}}));
    fence(&r.cdp).await;
    assert_eq!(r.layers.requests_in_flight(), ["http://h/b"]);
    r.done();
}

/// ADR 0011 section 5 item 4 (a): reduced motion is emulated at set-up of every allowed target, before the
/// target runs.
#[tokio::test]
async fn reduced_motion_is_emulated_at_set_up_before_the_target_is_resumed() {
    let mut r = rig();
    r.peer
        .push(&attached(Some("S1"), "P", "page", "about:blank", true));
    r.ready().await.unwrap();
    let m = r.methods_on("S1");
    let media = m
        .iter()
        .position(|x| x == "Emulation.setEmulatedMedia")
        .unwrap();
    let resume = m
        .iter()
        .position(|x| x == "Runtime.runIfWaitingForDebugger")
        .unwrap();
    assert!(media < resume, "{m:?}");
    let sent: Vec<Value> = r
        .peer
        .commands_of("Emulation.setEmulatedMedia")
        .into_iter()
        .filter(|c| c["sessionId"] == "S1")
        .collect();
    assert_eq!(
        sent[0]["params"],
        json!({"media": "", "features": [{"name": "prefers-reduced-motion", "value": "reduce"}]})
    );
    r.done();
}

/// A refused target's ends are ignored like its starts (they were never counted).
#[tokio::test]
async fn a_refused_targets_end_does_not_cancel_a_tracked_request_of_the_page() {
    let mut r = rig();
    r.peer
        .push(&attached(Some("S1"), "P", "page", "about:blank", true));
    r.ready().await.unwrap();
    r.peer
        .push(&attached(Some("S2"), "W", "other", "http://h/popup", true));
    r.peer.expect("Runtime.runIfWaitingForDebugger", 2).await;
    r.peer
        .push(&will_be_sent("S1", "1", "http://h/page", "Document"));
    r.peer.push(&finished("S2", "1"));
    fence(&r.cdp).await;
    assert_eq!(r.layers.requests_in_flight(), ["http://h/page"]);
    r.done();
}
