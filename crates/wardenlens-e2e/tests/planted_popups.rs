//! Planted test (f) of ADR 0011 section 3 item 7: popups, three cases, each from the production-CSP page to
//! **another loopback port**, with popup blocking left on (the harness never turns it off to make a test
//! pass). In all three the other listener receives nothing.
//!
//! Needs a Chrome, so every test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::panic,
    reason = "a helper outside #[test] fns that names what never happened; clippy.toml in-tests allowances do not reach it"
)]

mod common;

use std::net::Ipv4Addr;
use std::time::Duration;

use common::{GUARD, click, done, failure, fixture};
use wardenlens_e2e::Fixture;
use wardenlens_e2e::listeners::TcpRecorder;

/// Waits for the first event of `method` on `rx`, under a generous hang guard.
async fn next(rx: &mut tokio::sync::mpsc::Receiver<wardenlens_e2e::cdp::Event>, what: &str) {
    tokio::time::timeout(Duration::from_secs(30), rx.recv())
        .await
        .unwrap_or_else(|_| panic!("no {what} within the hang guard"))
        .unwrap_or_else(|| panic!("the stream of {what} ended"));
}

/// (f1) A `window.open` inside a click handler, the click driven by `Input.dispatchMouseEvent` so that it
/// carries a **user gesture**: a target is really created, auto-attach reports it, and the test fails
/// naming the target. The popup is failed closed (every request of it refused), resumed and left open, so
/// the other listener receives no request.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_window_open_inside_a_click_creates_a_target_and_fails_the_test_naming_it() {
    let other = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let url = format!("http://127.0.0.1:{}/popup", other.port().unwrap());
    let script = format!(
        "document.querySelector('#b').addEventListener('click', () => {{ const w = window.open({url:?}); window.__opened = w === null ? 'null' : 'window'; }}); window.__done = Promise.resolve(1);"
    );
    tokio::time::timeout(GUARD, async {
        let f = fixture("<button id=\"b\" class=\"hit\">open</button>", &script).await;
        f.open("/").await.unwrap();
        let mut attached = f.page().cdp().subscribe("Target.attachedToTarget");
        click(&f.page(), f.browser().layers(), "#b").await;
        // The click handler ran: the opener got a window, not null (the gesture let the popup through).
        assert_eq!(
            f.page().evaluate("window.__opened").await.unwrap(),
            "window"
        );
        next(&mut attached, "attachedToTarget of the popup").await;
        let msg = failure(f.finish().await);
        assert!(msg.contains("unexpected page target attached"), "{msg}");
        assert!(msg.contains(&format!("window.open of {url}")), "{msg}");
        // After the browser is gone nothing is in flight: no request reached the other listener. (Chrome's
        // navigation preconnect may have opened a bare connection; it sends no byte once the request is
        // failed.)
        assert_eq!(
            other.requests(),
            0,
            "the popup sent a request to the other listener"
        );
    })
    .await
    .unwrap();
}

/// (f2) A script-only `window.open` with **no gesture**: the popup blocker refuses it (`null`), no target
/// exists, and the test fails through the `Page.windowOpen` violation, not through a target.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_window_open_without_a_gesture_is_refused_by_the_blocker_and_fails_through_the_event() {
    let other = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let url = format!("http://127.0.0.1:{}/popup", other.port().unwrap());
    let script = format!(
        "window.__done = Promise.resolve(window.open({url:?}) === null ? 'null' : 'window');"
    );
    tokio::time::timeout(GUARD, async {
        let f: Fixture = fixture("", &script).await;
        let mut opened = f.page().cdp().subscribe("Page.windowOpen");
        f.open("/").await.unwrap();
        next(&mut opened, "Page.windowOpen").await;
        assert_eq!(done(&f.page()).await, "null", "the blocker must refuse it");
        let msg = failure(f.finish().await);
        assert!(msg.contains(&format!("window.open of {url}")), "{msg}");
        assert!(!msg.contains("target attached"), "no target exists: {msg}");
        assert_eq!(other.connections(), 0);
    })
    .await
    .unwrap();
}

/// (f3) A `target=_blank` anchor click (a user gesture): a target is created and the test fails.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_target_blank_anchor_click_creates_a_target_and_fails_the_test() {
    let other = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let url = format!("http://127.0.0.1:{}/anchor", other.port().unwrap());
    let body = format!("<a id=\"a\" class=\"hit\" href=\"{url}\" target=\"_blank\">go</a>");
    tokio::time::timeout(GUARD, async {
        let f = fixture(&body, "window.__done = Promise.resolve(1);").await;
        f.open("/").await.unwrap();
        let mut attached = f.page().cdp().subscribe("Target.attachedToTarget");
        click(&f.page(), f.browser().layers(), "#a").await;
        next(&mut attached, "attachedToTarget of the anchor's target").await;
        let msg = failure(f.finish().await);
        assert!(msg.contains("unexpected page target attached"), "{msg}");
        assert!(msg.contains(&format!("window.open of {url}")), "{msg}");
        assert_eq!(other.requests(), 0);
    })
    .await
    .unwrap();
}
