//! #494: the monitor keeps the requests in flight (ADR 0011 section 5 item 6) from the `Network` events of the
//! allowed targets, and the page gets reduced motion emulated from its first document.

use Load::{Asks, AsksElsewhere, Fails, Finishes, Shows, ShowsInside};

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

/// Chrome never says how a request ended whose document was replaced (#908). The top frame is `F`, `G` is one inside it.
#[tokio::test]
async fn a_new_document_takes_the_requests_of_the_one_before_it_and_only_those() {
    let sent = |session: &str, id: &str, frame: &str, loader: &str| {
        event(
            "Network.requestWillBeSent",
            session,
            &json!({"requestId": id, "type": "Fetch", "frameId": frame, "loaderId": loader,
                    "request": {"url": format!("http://h/{id}")}}),
        )
    };
    let navigated = |session: &str, frame: &Value| {
        event("Page.frameNavigated", session, &json!({"frame": frame}))
    };
    let top = json!({"id": "F", "loaderId": "new"});
    let inside = json!({"id": "G", "parentId": "F", "loaderId": "new"});
    for (frame, left) in [
        // Of the top frame: what the old documents sent goes, their frames inside included, and a worker's request.
        (&top, ["F-new", "F2", "G-new", "other"].as_slice()),
        // Of a frame inside: only its own.
        (
            &inside,
            &["F-new", "F-old", "F2", "G-new", "G2", "worker", "other"],
        ),
    ] {
        let r = rig();
        for (id, frame, loader) in [
            ("F-old", "F", "old"),
            ("F-new", "F", "new"),
            // The request for the document that comes after this one.
            ("F2", "F", "F2"),
            ("G-old", "G", "old"),
            ("G-new", "G", "new"),
            ("G2", "G", "G2"),
            ("worker", "", ""),
        ] {
            r.peer.push(&sent("S1", id, frame, loader));
        }
        r.peer.push(&sent("S2", "other", "F", "old"));
        r.peer.push(&navigated("S1", frame));
        fence(&r.cdp).await;
        let urls: Vec<String> = left.iter().map(|id| format!("http://h/{id}")).collect();
        assert_eq!(r.layers.requests_in_flight(), urls, "{frame}");
        r.done();
    }
}

/// One event of a frame's loads. A document is named by its id, which is its `requestId` and its `loaderId`.
#[derive(Debug, Clone, Copy)]
enum Load {
    /// The request for a document of a frame.
    Asks(&'static str, &'static str),
    /// The same in the session `S2`.
    AsksElsewhere(&'static str, &'static str),
    /// `Page.frameNavigated` of the top frame `F`.
    Shows(&'static str),
    /// `Page.frameNavigated` of `G`, a frame inside `F`.
    ShowsInside(&'static str),
    Finishes(&'static str),
    Fails(&'static str),
}

impl Load {
    fn event(self) -> Value {
        let asks = |session: &str, frame: &str, id: &str| {
            event(
                "Network.requestWillBeSent",
                session,
                &json!({"requestId": id, "type": "Document", "frameId": frame, "loaderId": id,
                        "request": {"url": id}}),
            )
        };
        let shows = |frame: Value| event("Page.frameNavigated", "S1", &json!({"frame": frame}));
        match self {
            Asks(frame, id) => asks("S1", frame, id),
            AsksElsewhere(frame, id) => asks("S2", frame, id),
            Shows(id) => shows(json!({"id": "F", "loaderId": id})),
            ShowsInside(id) => shows(json!({"id": "G", "parentId": "F", "loaderId": id})),
            Finishes(id) => finished("S1", id),
            Fails(id) => failed("S1", id),
        }
    }
}

/// The orders of Chrome's events when a load is overtaken by the next one (#931), and what is in flight after them. A row
/// that leaves too much holds a wait for ever; a row that leaves too little lets a page look settled while it loads.
const OVERTAKEN: &[(&str, &[Load], &[&str])] = &[
    (
        "the failed run: b7 never gets an end",
        &[
            Asks("F", "b7"),
            Asks("F", "end"),
            Shows("end"),
            Finishes("end"),
        ],
        &[],
    ),
    (
        "the same, b7 was shown and still loading",
        &[
            Asks("F", "b7"),
            Shows("b7"),
            Asks("F", "end"),
            Shows("end"),
            Finishes("end"),
        ],
        &[],
    ),
    (
        "the later one is in flight until it ends",
        &[Asks("F", "a"), Asks("F", "b"), Shows("b")],
        &["b"],
    ),
    (
        "only the newest of three is left",
        &[Asks("F", "a"), Asks("F", "b"), Asks("F", "c"), Shows("b")],
        &["b", "c"],
    ),
    (
        "the order is that of the requests, not of the ids",
        &[Asks("F", "z"), Asks("F", "a"), Shows("a")],
        &["a"],
    ),
    (
        "the older one is shown although the later one was asked for",
        &[Asks("F", "a"), Asks("F", "b"), Shows("a")],
        &["a", "b"],
    ),
    (
        "the later one was a download or a 204: the older one goes on loading",
        &[Asks("F", "a"), Shows("a"), Asks("F", "b"), Fails("b")],
        &["a"],
    ),
    (
        "the same, and the older one is shown last",
        &[Asks("F", "a"), Asks("F", "b"), Fails("b"), Shows("a")],
        &["a"],
    ),
    (
        "the later one failed and its error page is shown",
        &[
            Asks("F", "a"),
            Shows("a"),
            Asks("F", "b"),
            Fails("b"),
            Shows("b"),
        ],
        &[],
    ),
    (
        "a document without a request (about:blank) replaces the one that was shown",
        &[Asks("F", "a"), Shows("a"), Shows("blank")],
        &[],
    ),
    (
        "and leaves the one that is still to come",
        &[Asks("F", "a"), Shows("blank")],
        &["a"],
    ),
    (
        "a redirect of the later one keeps its place",
        &[Asks("F", "a"), Asks("F", "b"), Asks("F", "b"), Shows("b")],
        &["b"],
    ),
    (
        "a redirect of the older one does not make it the later one",
        &[Asks("F", "a"), Asks("F", "b"), Asks("F", "a"), Shows("b")],
        &["b"],
    ),
    (
        "a late end of the one that went changes nothing",
        &[Asks("F", "a"), Asks("F", "b"), Shows("b"), Finishes("a")],
        &["b"],
    ),
    (
        "a frame inside overtakes only its own load",
        &[
            Asks("F", "f"),
            Asks("G", "a"),
            Asks("G", "b"),
            ShowsInside("b"),
        ],
        &["b", "f"],
    ),
    (
        "another session has its own order",
        &[
            AsksElsewhere("F", "x"),
            Asks("F", "a"),
            Asks("F", "b"),
            Shows("b"),
        ],
        &["b", "x"],
    ),
];

#[tokio::test]
async fn a_load_that_was_overtaken_goes_when_the_frame_shows_a_later_document_and_not_before() {
    for (name, loads, left) in OVERTAKEN {
        let r = rig();
        for load in *loads {
            r.peer.push(&load.event());
        }
        fence(&r.cdp).await;
        assert_eq!(r.layers.requests_in_flight(), *left, "{name}");
        r.done();
    }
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
