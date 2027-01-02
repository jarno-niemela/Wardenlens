//! Adversary round 1 for #908: what a new document takes out of the in-flight set in a real Chrome, and what it must leave
//! there. Every test needs a Chrome, so each is `#[ignore]`d like the rest of the browser tests. No sleeps.

mod common;

use std::cell::Cell;
use std::net::Ipv4Addr;

use common::{GUARD, done, evaluate_promise, failure, fixture};
use serde_json::json;
use wardenlens_e2e::listeners::{PlainPage, TcpRecorder};
use wardenlens_e2e::{Browser, BrowserPermit, Theme};

const BODY: &str = "<p id=\"w\">?</p>";

/// Ready at once, and again after every change of the view.
const READY: &str = r"
const ready = () => document.documentElement.setAttribute('data-wl-ready', 'x');
addEventListener('resize', ready);
matchMedia('(prefers-color-scheme: dark)').addEventListener('change', ready);
ready();
";

/// A request that the new document sends while it is still being parsed stays in the set, in every one of many documents.
/// The answer is never read, so it is open for as long as its document is there.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn an_early_request_of_the_new_document_is_never_dropped() {
    tokio::time::timeout(GUARD, async {
        let script = format!(
            "window.__held = fetch('/api/v1/session?doc=' + location.search.slice(1)).then((r) => {{ window.__r = r; return r.status; }});\n{READY}"
        );
        let f = fixture(BODY, &script).await;
        for n in 0..15 {
            f.open(&format!("/?{n}")).await.unwrap();
            evaluate_promise(&f.page(), "window.__held").await;
            let open = f.browser().layers().requests_in_flight();
            assert!(open.len() == 1 && open[0].ends_with(&format!("?doc={n}")), "document {n}: {open:?}");
        }
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// A change of the address inside the same document (`pushState`, `replaceState`, a fragment) replaces nothing.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_navigation_inside_the_document_keeps_its_requests() {
    tokio::time::timeout(GUARD, async {
        let f = fixture(BODY, READY).await;
        f.open("/").await.unwrap();
        let script = "fetch('/api/v1/session?held').then((r) => { window.__r = r; history.pushState(1, '', '/live'); history.replaceState(2, '', '/events'); return new Promise((ok) => { addEventListener('hashchange', () => ok(1), { once: true }); location.hash = 'x'; }); })";
        assert_eq!(evaluate_promise(&f.page(), script).await, json!(1));
        let open = f.browser().layers().requests_in_flight();
        assert!(open.len() == 1 && open[0].ends_with("?held"), "{open:?}");
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// What the old document sends while it goes away (a plain fetch, one that outlives it, a beacon) does not hold up the next.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn requests_sent_while_the_document_goes_away_do_not_hold_up_the_next_one() {
    tokio::time::timeout(GUARD, async {
        for event in ["beforeunload", "pagehide", "visibilitychange", "unload"] {
            let script = format!(
                "{READY}\nif (location.search === '?old') {{ (('{event}' === 'visibilitychange') ? document : window).addEventListener('{event}', () => {{ fetch('/api/v1/session?plain'); fetch('/api/v1/session?keep', {{ keepalive: true }}); navigator.sendBeacon('/api/v1/session?beacon', 'x'); }}); }}"
            );
            let f = fixture(BODY, &script).await;
            for _ in 0..4 {
                f.open("/?old").await.unwrap();
                f.open("/?new").await.unwrap();
            }
            let settled = f.set_view(900, Theme::Light).await;
            assert!(settled.is_ok(), "{event}: {settled:?}");
            f.finish().await.unwrap();
        }
    })
    .await
    .unwrap();
}

/// A document that another one overtakes before it is shown leaves nothing behind.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn an_overtaken_navigation_leaves_nothing_in_flight() {
    tokio::time::timeout(GUARD, async {
        let f = fixture(BODY, READY).await;
        f.open("/").await.unwrap();
        let (page, home) = (
            f.page(),
            f.page().evaluate("location.origin").await.unwrap(),
        );
        let home = home.as_str().unwrap();
        for n in 0..8 {
            let to = |name: &str| json!({ "url": format!("{home}/?{name}{n}") });
            let (_overtaken, last) = tokio::join!(
                page.send("Page.navigate", to("a")),
                page.send("Page.navigate", to("b"))
            );
            last.unwrap();
        }
        f.open("/?end").await.unwrap();
        let settled = f.set_view(900, Theme::Light).await;
        assert!(settled.is_ok(), "{settled:?}");
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// A new document has no root element for a moment. The harness waits for it: with its style sheet, and when it changes the
/// view or waits for the page to settle (#991).
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_document_that_has_no_root_element_yet_is_waited_for() {
    tokio::time::timeout(GUARD, async {
        let f = fixture(BODY, READY).await;
        let page = f.page();
        f.open("/").await.unwrap();
        f.set_view(900, Theme::Light).await.unwrap();
        for case in ["sheet", "other view", "same view"] {
            let take = "(() => { const r = document.documentElement; r.remove(); window.__back = () => { document.append(r); return 1; }; return document.documentElement === null; })()";
            assert_eq!(page.evaluate(take).await.unwrap(), true);
            let is_back = Cell::new(false);
            // The first command of the harness is sent before the root element is put back.
            let wait = async {
                let done = match case {
                    "sheet" => page.install_sheet().await,
                    _ => f.set_view(700, Theme::Light).await,
                };
                done.map(|()| is_back.get())
            };
            let back = async {
                match case {
                    // More round trips than it takes to make a style sheet.
                    "sheet" => {
                        for _ in 0..12 {
                            page.evaluate("1").await.unwrap();
                        }
                    }
                    // The page answers the change of its size when the element is there.
                    "other view" => {}
                    // The first look at the page is made in a frame.
                    _ => {
                        let frame = "new Promise((ok) => { requestAnimationFrame(() => ok(1)); })";
                        page.evaluate_awaited(frame).await.unwrap();
                    }
                }
                page.evaluate("window.__back()").await.unwrap();
                is_back.set(true);
            };
            let (waited, ()) = tokio::join!(wait, back);
            assert!(matches!(waited, Ok(true)), "{case}: {waited:?}");
            page.install_sheet().await.unwrap();
            let sheet = "getComputedStyle(document.documentElement).getPropertyValue('--wl-e2e-sheet').trim()";
            assert_eq!(page.evaluate(sheet).await.unwrap(), "1");
        }
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// Back to a document that was left with an open request, whether Chrome kept it or loads it again.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn going_back_to_a_document_left_with_an_open_request_settles() {
    tokio::time::timeout(GUARD, async {
        let f = fixture(BODY, READY).await;
        f.open("/?one").await.unwrap();
        evaluate_promise(
            &f.page(),
            "fetch('/api/v1/session?held').then((r) => { window.__r = r; return 1; })",
        )
        .await;
        f.open("/?two").await.unwrap();
        let page = f.page();
        let history = page
            .send("Page.getNavigationHistory", json!({}))
            .await
            .unwrap();
        let at = usize::try_from(history["currentIndex"].as_u64().unwrap()).unwrap();
        let entry = history["entries"][at - 1]["id"].clone();
        page.send("Page.navigateToHistoryEntry", json!({ "entryId": entry }))
            .await
            .unwrap();
        // The answer may come before the document is there, and an evaluation can fall between two documents.
        while page
            .evaluate("location.search + document.readyState")
            .await
            .ok()
            != Some(json!("?onecomplete"))
        {
            tokio::task::yield_now().await;
        }
        let settled = f.set_view(900, Theme::Light).await;
        assert!(settled.is_ok(), "{settled:?}");
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// A frame inside the page: its open request goes with the page, and the page's own stays when only the frame is replaced.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_replaced_frame_takes_its_own_requests_only() {
    tokio::time::timeout(GUARD, async {
        let f = fixture(BODY, READY).await;
        f.open("/").await.unwrap();
        let held = "(async () => { const fr = document.createElement('iframe'); document.body.append(fr); window.__fr = fr; window.__a = await fetch('/api/v1/session?page'); window.__b = await fr.contentWindow.fetch('/api/v1/session?frame'); return 1; })()";
        evaluate_promise(&f.page(), held).await;
        let layers = f.browser().layers();
        assert_eq!(layers.requests_in_flight().len(), 2, "{:?}", layers.requests_in_flight());
        evaluate_promise(&f.page(), "new Promise((ok) => { window.__fr.onload = () => ok(1); window.__fr.srcdoc = '<p>next</p>'; })").await;
        let open = layers.requests_in_flight();
        assert!(open.len() == 1 && open[0].ends_with("?page"), "{open:?}");
        f.open("/").await.unwrap();
        f.set_view(900, Theme::Light).await.unwrap();
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// Leaving the set is not leaving the check: a request to another address that a document sends as it is replaced is
/// recorded, and it reaches nobody. The page has no content security policy.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn an_outside_request_of_a_replaced_document_is_still_a_violation() {
    tokio::time::timeout(GUARD, async {
        for (event, options) in [("pagehide", "{ keepalive: true, mode: 'no-cors' }"), ("beforeunload", "{ mode: 'no-cors' }")] {
            let other = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
            let port = other.port().unwrap();
            let html = format!(
                "<!doctype html><title>plain</title><script>if (sessionStorage.length === 0) {{ sessionStorage.setItem('left', '1'); addEventListener('{event}', () => {{ fetch('http://127.0.0.1:{port}/out', {options}).catch(() => 0); }}); }} window.__done = Promise.resolve('ok');</script>"
            );
            let permit = BrowserPermit::acquire().await.unwrap();
            let plain = PlainPage::start(&html).await.unwrap();
            let browser = Browser::launch(permit).await.unwrap();
            browser.layers().allow_origin_port(plain.port());
            browser.page().navigate(&plain.url()).await.unwrap();
            assert_eq!(done(&browser.page()).await, "ok");
            browser.page().navigate(&plain.url()).await.unwrap();
            assert_eq!(done(&browser.page()).await, "ok");
            let verdict = browser.check_layers().await;
            browser.teardown().await.unwrap();
            let message = failure(verdict);
            assert!(message.contains(&format!("127.0.0.1:{port}/out")), "{event}: {message}");
            assert_eq!((other.connections(), other.requests()), (0, 0), "{event}");
        }
    })
    .await
    .unwrap();
}

/// A frame that is taken out of the page has no next document, so nothing tells how its open request ended.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_removed_frame_leaves_nothing_in_flight() {
    tokio::time::timeout(GUARD, async {
        let f = fixture(BODY, READY).await;
        f.open("/").await.unwrap();
        let held = "(async () => { const fr = document.createElement('iframe'); document.body.append(fr); window.__b = await fr.contentWindow.fetch('/api/v1/session?frame'); fr.remove(); return 1; })()";
        evaluate_promise(&f.page(), held).await;
        let settled = f.set_view(900, Theme::Light).await;
        assert!(settled.is_ok(), "{settled:?}");
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}
