//! ADR 0011 section 5 item 6 (#494): waits are DOM conditions and animation frames, never sleeps.
//!
//! - `wait_for` resolves on a condition that no mutation announces (the animation-frame re-check, M13), on a
//!   mutation, and at once for a condition that already holds; a wait that cannot hold fails with its own
//!   message, naming the exception of the condition.
//! - The combined re-wait (`set_view`) over 20 changes of width and theme, against a page whose `resize`
//!   handler sets `data-wl-ready` **at once** (the adversary's `rewait_order_lag` probe, M26), and against a
//!   page that sets it two frames later, as the shell does.
//! - A step that changes neither width nor theme does not hang (#469).
//! - The in-flight set sees the page's own `Network` events and is empty once the page has settled; a page that still
//!   loads is in it until another one is shown (#931).
//!
//! Needs a Chrome, so every test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use std::time::Duration;

use common::{GUARD, evaluate_promise, fixture};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use wardenlens_e2e::error::Error;
use wardenlens_e2e::{Session, Theme, World};

/// A page that behaves as the shell must: `data-wl-ready` is set after the first data load, and again after
/// every change of layout or colour scheme once the new layout has rendered. `MODE` decides when: `now` sets
/// it synchronously in the `resize` handler (the worst case for the order of the re-wait), `later` two frames
/// after (the shell's way). The text of `#w` is what the page rendered for the layout it has.
fn shell_like(mode: &str) -> String {
    format!(
        r"
const MODE = '{mode}';
const root = document.documentElement;
const dark = matchMedia('(prefers-color-scheme: dark)');
function render() {{
  document.getElementById('w').textContent = innerWidth + ' ' + (dark.matches ? 'dark' : 'light');
}}
function ready() {{ root.setAttribute('data-wl-ready', 'live'); }}
function changed() {{
  if (MODE === 'now') {{ render(); ready(); return; }}
  root.removeAttribute('data-wl-ready');
  requestAnimationFrame(() => requestAnimationFrame(() => {{ render(); ready(); }}));
}}
addEventListener('resize', changed);
dark.addEventListener('change', changed);
window.__loaded = fetch('/api/v1/session').then((r) => r.arrayBuffer().then(() => r.status), () => 0).then((s) => {{ render(); ready(); return s; }});
"
    )
}

const BODY: &str = "<p id=\"w\">?</p>";

async fn state(f: &wardenlens_e2e::Fixture) -> serde_json::Value {
    evaluate_promise(
        &f.page(),
        "({ w: innerWidth, dark: matchMedia('(prefers-color-scheme: dark)').matches, reduced: matchMedia('(prefers-reduced-motion: reduce)').matches, ready: document.documentElement.hasAttribute('data-wl-ready'), text: document.getElementById('w').textContent, fonts: document.fonts.status })",
    )
    .await
}

/// The M13 page: the condition becomes true in a microtask, with **no** DOM change after the wait began, so no
/// mutation announces it. A mutation-only wait hung to its guard on it; the animation-frame re-check resolves.
/// The order is forced without a sleep: the condition itself says when the wait has started checking
/// (`__polled`), and only then does the test release the state.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn wait_for_sees_state_that_no_mutation_announces() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<p id=\"w\">?</p>", "window.__flag = false;").await;
        f.open("/").await.unwrap();
        let page = f.page();
        let waiter = tokio::spawn(async move {
            page.wait_for("(window.__polled = true, window.__flag === true)")
                .await
        });
        // The wait has made its first check: from here on nothing but the frames can see a change.
        evaluate_promise(
            &f.page(),
            "new Promise((resolve) => { (function look() { if (window.__polled === true) { resolve(1); } else { requestAnimationFrame(look); } })(); })",
        )
        .await;
        evaluate_promise(&f.page(), "Promise.resolve().then(() => { window.__flag = true; })").await;
        waiter.await.unwrap().unwrap();
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn wait_for_resolves_on_a_condition_that_holds_now_and_on_one_a_mutation_makes_true() {
    tokio::time::timeout(GUARD, async {
        let f = fixture(
            "<p id=\"w\">?</p>",
            "fetch('/api/v1/session').then(() => {}, () => {}).then(() => { document.getElementById('w').textContent = 'done'; });",
        )
        .await;
        f.open("/").await.unwrap();
        // Holds now.
        f.wait_for("document.getElementById('w') !== null").await.unwrap();
        // A mutation makes it true.
        f.wait_for("document.getElementById('w').textContent === 'done'")
            .await
            .unwrap();
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// The guard reports: the deadline of the page-side loop (so that nothing keeps looping), the last exception
/// the condition threw, and the requests in flight. A short guard stands in for 20 s.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_wait_that_never_holds_fails_with_its_own_message_and_stops_looping() {
    tokio::time::timeout(GUARD, async {
        let f = fixture(BODY, "window.__ticks = 0;").await;
        f.open("/").await.unwrap();
        let err = f
            .page()
            .wait_for_within("window.nothing.at.all === 1", Duration::from_millis(400))
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(matches!(err, Error::WaitTimeout { .. }), "{msg}");
        assert!(msg.contains("wait_for(window.nothing.at.all === 1)"), "{msg}");
        assert!(msg.contains("no request is in flight"), "{msg}");
        assert!(msg.contains("last exception: TypeError"), "{msg}");
        // The page's loop ended with the wait: a frame loop that kept running would keep calling this.
        let calls = evaluate_promise(
            &f.page(),
            "(() => { let n = 0; const raf = window.requestAnimationFrame; window.requestAnimationFrame = (cb) => { n += 1; return raf.call(window, cb); }; return new Promise((r) => raf.call(window, () => raf.call(window, () => raf.call(window, () => r(n))))); })()",
        )
        .await;
        assert_eq!(calls, json!(0), "the loop of the failed wait is still running");
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_condition_that_does_not_compile_is_an_error_at_once() {
    tokio::time::timeout(GUARD, async {
        let f = fixture(BODY, "window.__x = 1;").await;
        f.open("/").await.unwrap();
        let err = f.wait_for("1 +").await.unwrap_err();
        assert!(matches!(err, Error::Protocol(_)), "{err}");
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// The adversary's `rewait_order_lag` probe: 20 changes of width and theme against a page whose handler sets
/// the attribute at once. Removal first (and its reply), then the Emulation calls: the attribute is never
/// wiped after the page set it, so every change settles.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn twenty_changes_against_a_handler_that_sets_the_attribute_at_once_all_settle() {
    twenty_changes("now").await;
}

#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn twenty_changes_against_a_page_that_sets_the_attribute_two_frames_later_all_settle() {
    twenty_changes("later").await;
}

/// Twenty widths, none equal to the one before it (a repeat would be the no-change step of #469), over the
/// range of the matrix.
const WIDTHS: [u32; 20] = [
    360, 500, 641, 800, 1100, 1280, 1920, 600, 1099, 1100, 360, 361, 1500, 700, 701, 1000, 480,
    900, 1366, 420,
];

async fn twenty_changes(mode: &'static str) {
    tokio::time::timeout(GUARD, async move {
        let f = fixture(BODY, &shell_like(mode)).await;
        f.open("/").await.unwrap();
        f.wait_for("window.__loaded !== undefined && document.documentElement.hasAttribute('data-wl-ready')")
            .await
            .unwrap();
        for (i, width) in WIDTHS.into_iter().enumerate() {
            let theme = if i % 3 == 0 { Theme::Dark } else { Theme::Light };
            f.set_view(width, theme).await.unwrap_or_else(|e| {
                panic!("change {i} ({width} px, {}) did not settle: {e}", theme.as_str())
            });
            let s = state(&f).await;
            assert_eq!(s["w"], json!(width), "change {i}");
            assert_eq!(s["dark"], json!(theme == Theme::Dark), "change {i}");
            assert_eq!(s["reduced"], json!(true), "reduced motion is emulated: change {i}");
            assert_eq!(s["ready"], json!(true), "change {i}");
            assert_eq!(s["fonts"], json!("loaded"), "change {i}");
            // What the page rendered is the layout it has: the settled page, not an intermediate one.
            assert_eq!(
                s["text"],
                json!(format!("{width} {}", theme.as_str())),
                "change {i}"
            );
        }
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// #469: a step that changes neither width nor theme raises no `resize`, so a removal of the attribute would
/// hang the loop to its guard. The same view, twice and then again, returns at once.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_step_that_changes_nothing_does_not_hang() {
    tokio::time::timeout(GUARD, async {
        let f = fixture(BODY, &shell_like("later")).await;
        f.open("/").await.unwrap();
        f.set_view(900, Theme::Light).await.unwrap();
        // A hang would be 20 s each; the three together are far inside the test's guard only if none hangs.
        for _ in 0..3 {
            f.set_view(900, Theme::Light).await.unwrap();
        }
        f.set_view(900, Theme::Dark).await.unwrap();
        f.set_view(900, Theme::Dark).await.unwrap();
        let s = state(&f).await;
        assert_eq!(s["dark"], json!(true));
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// A page that never sets the attribute does not settle: the failure names the attribute, and it is the
/// guard's, not a hang.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_page_that_never_says_it_is_ready_fails_naming_the_attribute() {
    tokio::time::timeout(GUARD, async {
        let f = fixture(BODY, "window.__x = 1;").await;
        f.open("/").await.unwrap();
        let err = f
            .page()
            .set_view_within(800, Theme::Light, Duration::from_secs(3))
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(matches!(err, Error::WaitTimeout { .. }), "{msg}");
        assert!(msg.contains("`data-wl-ready` is not on <html>"), "{msg}");
        assert!(!msg.contains("fonts.status"), "{msg}");
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// The in-flight set sees real `Network` events: the page's requests are counted, and once the page has
/// settled none is left (the ids Chrome sends are the ones the set removes).
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn the_pages_own_requests_are_counted_and_none_is_left_once_it_has_settled() {
    tokio::time::timeout(GUARD, async {
        let script = format!(
            "{}\nwindow.__many = Promise.all([1, 2, 3, 4, 5].map((n) => fetch('/api/v1/session?n=' + n).then((r) => r.arrayBuffer().then(() => r.status), () => 0)));",
            shell_like("later")
        );
        let f = fixture(BODY, &script).await;
        f.open("/").await.unwrap();
        f.set_view(800, Theme::Light).await.unwrap();
        evaluate_promise(&f.page(), "window.__many").await;
        let layers = f.browser().layers();
        assert!(
            layers.requests_counted() >= 6,
            "the document, its script and style, and the six fetches: {}",
            layers.requests_counted()
        );
        assert!(
            layers.requests_in_flight().is_empty(),
            "{:?}",
            layers.requests_in_flight()
        );
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// A request that is open when its document is replaced has no end that Chrome tells (#908). Here its answer has come, and
/// the page never reads the body. The next document does not wait for it.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_request_that_the_last_document_left_open_does_not_hold_up_the_next_one() {
    tokio::time::timeout(GUARD, async {
        let f = fixture(BODY, &shell_like("later")).await;
        f.open("/").await.unwrap();
        f.set_view(800, Theme::Light).await.unwrap();
        let answered = "fetch('/api/v1/session?left-open').then((r) => { window.__left = r; return r.status; })";
        assert_eq!(evaluate_promise(&f.page(), answered).await, json!(401));
        let layers = f.browser().layers();
        let open = layers.requests_in_flight();
        assert!(open.len() == 1 && open[0].ends_with("?left-open"), "{open:?}");
        f.open("/").await.unwrap();
        f.set_view(900, Theme::Light).await.unwrap();
        assert_eq!(layers.requests_in_flight(), [""; 0]);
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// `/slow` starts a page whose body never ends, `/none` is a 204, everything else a short page.
async fn answer_a_load(mut stream: TcpStream) {
    let mut head = vec![0; 4096];
    let n = stream.read(&mut head).await.unwrap_or(0);
    let is = |path: &str| head[..n].starts_with(format!("GET {path} ").as_bytes());
    let answer = if is("/none") {
        "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n".to_owned()
    } else {
        let text = "<p>text</p>".repeat(400);
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n<!doctype html>{text}"
        )
    };
    // Chrome may have gone away already.
    let _sent = stream.write_all(answer.as_bytes()).await;
    if is("/slow") {
        std::future::pending::<()>().await;
    }
}

/// `Page.navigate` without the wait for the page's load event.
async fn go(page: &Session, url: &str) -> serde_json::Value {
    let answer = page.send("Page.navigate", json!({ "url": url })).await;
    answer.unwrap()
}

/// A page that is shown while its body still loads (#931): a later load that shows nothing leaves it in flight, and the
/// next document that is shown, with or without a request of its own, ends it. Chrome tells no end of it then.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_page_that_still_loads_is_in_flight_until_another_one_is_shown() {
    tokio::time::timeout(GUARD, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let mut loads = JoinSet::new();
            while let Ok((stream, _)) = listener.accept().await {
                loads.spawn(answer_a_load(stream));
            }
        });
        let f = fixture(BODY, &shell_like("later")).await;
        f.open("/").await.unwrap();
        let layers = f.browser().layers();
        layers.allow_origin_port(port);
        let page = f.page();
        let at = |path: &str| format!("http://127.0.0.1:{port}{path}");
        let mut shown = page.cdp().subscribe("Page.frameNavigated");
        // The icon of a page is not a page.
        let pages = || {
            let mut open = layers.requests_in_flight();
            open.retain(|url| !url.ends_with("/favicon.ico"));
            open
        };
        for next in [at("/short"), "about:blank".to_owned()] {
            go(&page, &at("/slow")).await;
            assert_eq!(
                shown.recv().await.unwrap().params["frame"]["url"],
                json!(at("/slow"))
            );
            assert_eq!(
                go(&page, &at("/none")).await["errorText"],
                json!("net::ERR_ABORTED")
            );
            assert_eq!(pages(), [at("/slow")], "a 204 replaces nothing");
            go(&page, &next).await;
            assert_eq!(
                shown.recv().await.unwrap().params["frame"]["url"],
                json!(next)
            );
            assert!(
                !pages().contains(&at("/slow")),
                "{next} is shown: {:?}",
                pages()
            );
        }
        f.finish().await.unwrap();
        server.abort();
    })
    .await
    .unwrap();
}

/// The whole sequence of a shot (`Fixture::shot`): the view, the wait, the freeze and the two shots 12 frames
/// apart. The same view of the same page is the same bytes; the other theme is not.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_whole_shot_of_a_settled_page_is_a_png_and_two_shots_agree() {
    tokio::time::timeout(GUARD, async {
        let f = fixture(BODY, &shell_like("later")).await;
        f.open("/").await.unwrap();
        let a = f.shot(800, Theme::Light).await.unwrap();
        assert_eq!(&a[..8], b"\x89PNG\r\n\x1a\n");
        let b = f.shot(800, Theme::Light).await.unwrap();
        assert_eq!(a, b, "the same view of the same page is the same bytes");
        let dark = f.shot(800, Theme::Dark).await.unwrap();
        assert_ne!(a, dark, "the theme changed the page");
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_world_with_no_user_still_settles_a_plain_page() {
    tokio::time::timeout(GUARD, async {
        let f =
            wardenlens_e2e::Fixture::start(World::new(), common::page(BODY, &shell_like("later")))
                .await
                .unwrap();
        f.open("/").await.unwrap();
        f.set_view(700, Theme::Dark).await.unwrap();
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}
