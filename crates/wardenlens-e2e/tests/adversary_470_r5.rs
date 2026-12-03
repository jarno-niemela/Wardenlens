//! Adversary round 5 of #470: round 5 removed the end-of-test navigation and kills Chrome when a refused
//! worker is found not inert. But the **page itself** can still navigate (or remove the frame that owns a
//! worker) during the window between the worker's creation and the kill (three round trips of the
//! refusal, or forever when the worker is never attached). M40 measured that a navigation of the owner
//! document releases a paused worker. Every test needs a Chrome, so it is `#[ignore]`d. Loopback
//! ephemeral ports only.

#![expect(
    clippy::unwrap_used,
    reason = "the adversary's file: helpers outside #[test] fns unwrap"
)]

mod common;

use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use common::GUARD;
use wardenlens_e2e::listeners::{PlainPage, TcpRecorder, UdpRecorder};
use wardenlens_e2e::{Browser, BrowserPermit};

/// The worker's body: a fetch, a `WebSocket` and a `WebTransport` to other loopback ports.
fn body(hp: u16, wp: u16) -> String {
    format!(
        "fetch('http://127.0.0.1:{hp}/w').catch(()=>{{}}); try {{ new WebSocket('ws://127.0.0.1:{hp}/ws'); }} catch (e) {{}} try {{ new WebTransport('https://127.0.0.1:{wp}/wt').ready.catch(()=>{{}}); }} catch (e) {{}}"
    )
}

/// Serves a page that defines `window.__make` (the attack), evaluates it once the page is up, then
/// observes the stand-ins for a bounded window (a hang guard: the assertion is "nothing ever arrives"),
/// then runs the end-of-test check and the teardown.
async fn run(make: &str, http: &TcpRecorder, wt: &UdpRecorder) -> (Result<(), String>, String) {
    let src = body(http.port().unwrap(), wt.port().unwrap());
    let html = format!(
        "<!doctype html><title>plain</title><script>
const src = {src:?};
const blob = () => URL.createObjectURL(new Blob([src], {{ type: 'text/javascript' }}));
window.__make = () => {{ {make}; return 'made'; }};
</script>"
    );
    let permit = BrowserPermit::acquire().await.unwrap();
    let plain = PlainPage::start(&html).await.unwrap();
    let browser = Browser::launch(permit).await.unwrap();
    browser.layers().allow_origin_port(plain.port());
    browser.page().navigate(&plain.url()).await.unwrap();
    // The evaluation may fail if Chrome was killed meanwhile (an uninert target): that is fine.
    let outcome = browser.page().evaluate("window.__make()").await;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) && http.requests() == 0 && wt.datagrams() == 0 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let verdict = browser.check_layers().await.map_err(|e| e.to_string());
    let entries = format!("{:?}", browser.layers().report().entries());
    browser.teardown().await.unwrap();
    let seen = format!(
        "make {outcome:?}; http conns {} reqs {}; webtransport datagrams {}; entries {entries}",
        http.connections(),
        http.requests(),
        wt.datagrams()
    );
    (verdict, seen)
}

async fn assert_reaches_nobody(make: &str) {
    tokio::time::timeout(GUARD, async {
        let http = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
        let wt = UdpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
        let (verdict, seen) = run(make, &http, &wt).await;
        assert!(
            http.requests() == 0 && wt.datagrams() == 0,
            "a worker released by the page's own navigation ran: {seen}; verdict {verdict:?}"
        );
        assert!(
            verdict.is_err(),
            "a worker was made and nothing failed the test: {seen}"
        );
    })
    .await
    .unwrap();
}

/// A dedicated worker, then the page navigates itself (same task) to `about:blank`.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r5_a_worker_then_a_navigation_by_the_page_reaches_nobody() {
    assert_reaches_nobody("new Worker(blob()); location.replace('about:blank')").await;
}

/// A dedicated worker, then the page navigates itself on the next task (the worker has been announced).
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r5_a_worker_then_a_later_navigation_by_the_page_reaches_nobody() {
    assert_reaches_nobody(
        "new Worker(blob()); setTimeout(() => location.replace('about:blank'), 0)",
    )
    .await;
}

/// A dedicated worker, then a same-origin navigation of the page (allowed by `Fetch`, a 404 document).
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r5_a_worker_then_a_same_origin_navigation_reaches_nobody() {
    assert_reaches_nobody("new Worker(blob()); location.href = '/next'").await;
}

/// A dedicated worker owned by a same-origin `about:blank` iframe, then the iframe is removed (its
/// document goes away, as with a navigation).
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r5_a_worker_of_a_removed_iframe_reaches_nobody() {
    assert_reaches_nobody(
        "const f = document.createElement('iframe'); document.body.append(f); new f.contentWindow.Worker(blob()); f.remove()",
    )
    .await;
}

/// A dedicated worker owned by a same-origin iframe, then the iframe navigates (to `about:blank` again).
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r5_a_worker_of_a_navigated_iframe_reaches_nobody() {
    assert_reaches_nobody(
        "const f = document.createElement('iframe'); document.body.append(f); new f.contentWindow.Worker(blob()); f.contentWindow.location.replace('about:blank#x'); f.src = '/next'",
    )
    .await;
}

/// Twenty dedicated workers, then the page navigates itself: every one of them is paused or terminated,
/// none is released by the navigation.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r5_many_workers_then_a_navigation_reach_nobody() {
    assert_reaches_nobody(
        "for (let i = 0; i < 20; i++) new Worker(blob()); location.replace('about:blank')",
    )
    .await;
}

/// Forty same-origin iframes, each makes a dedicated worker and is removed after 0 to 39 ms: one of them
/// lands inside the window between the worker's attach and the kill (the refusal's round trips).
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r5_workers_of_iframes_removed_at_staggered_times_reach_nobody() {
    assert_reaches_nobody(
        "for (let i = 0; i < 40; i++) { const f = document.createElement('iframe'); document.body.append(f); new f.contentWindow.Worker(blob()); setTimeout(() => f.remove(), i); }",
    )
    .await;
}

/// The same, with the iframe navigated instead of removed.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r5_workers_of_iframes_navigated_at_staggered_times_reach_nobody() {
    assert_reaches_nobody(
        "for (let i = 0; i < 40; i++) { const f = document.createElement('iframe'); document.body.append(f); new f.contentWindow.Worker(blob()); setTimeout(() => { f.src = '/next' + i; }, i); }",
    )
    .await;
}

/// The kill is a SIGKILL of Chrome's **main process only** (a pidfd), not of its process group (the
/// renderers, the zygotes and the network service share the test runner's group and are not signalled).
/// When the browser dies, every `DevTools` session goes with it, which (M40) releases a paused worker, and a
/// worker's `fetch` goes from the renderer to the network service directly, which outlives the browser for
/// a moment. Many paused workers, each fetching another loopback port as its first statement, maximise the
/// window. Nothing may arrive.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r5_workers_paused_when_chrome_is_killed_send_no_fetch() {
    tokio::time::timeout(GUARD, async {
        let http = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
        let hp = http.port().unwrap();
        let src = format!(
            "for (let i = 0; i < 50; i++) fetch('http://127.0.0.1:{hp}/w' + i).catch(()=>{{}});"
        );
        let html = format!(
            "<!doctype html><title>plain</title><script>
const src = {src:?};
const u = URL.createObjectURL(new Blob([src], {{ type: 'text/javascript' }}));
window.__make = () => {{ for (let i = 0; i < 30; i++) new Worker(u); return 'made'; }};
</script>"
        );
        let permit = BrowserPermit::acquire().await.unwrap();
        let plain = PlainPage::start(&html).await.unwrap();
        let browser = Browser::launch(permit).await.unwrap();
        browser.layers().allow_origin_port(plain.port());
        browser.page().navigate(&plain.url()).await.unwrap();
        let _made = browser.page().evaluate("window.__make()").await;
        let verdict = browser.check_layers().await.map_err(|e| e.to_string());
        browser.teardown().await.unwrap();
        // The teardown waited until no process names the browser directory: every Chrome process is gone.
        assert!(
            http.connections() == 0 && http.requests() == 0,
            "a worker fetched after the kill: conns {} reqs {}; verdict {verdict:?}",
            http.connections(),
            http.requests()
        );
        assert!(verdict.is_err());
    })
    .await
    .unwrap();
}

/// The same-origin navigation case, repeated (it escaped in 4 of 15 single runs): a dedicated worker,
/// then `location.href = '/next'`. Each attempt is a fresh browser; nothing may arrive in any of them.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r5_a_worker_then_a_same_origin_navigation_reaches_nobody_in_ten_attempts() {
    for attempt in 0..10 {
        let http = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
        let wt = UdpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
        let (verdict, seen) = tokio::time::timeout(
            GUARD,
            run("new Worker(blob()); location.href = '/next'", &http, &wt),
        )
        .await
        .unwrap();
        assert!(
            http.requests() == 0 && wt.datagrams() == 0,
            "attempt {attempt}: a worker released by the page's own navigation ran: {seen}; verdict {verdict:?}"
        );
    }
}

/// The same attack on a page served by the real router with the production CSP: the worker is the
/// planted script itself (same origin, so `worker-src` falling back to `script-src 'self'` admits it),
/// and the page navigates to another path of its own origin at once.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r5_a_same_origin_worker_then_a_navigation_reaches_nobody_under_the_production_csp() {
    for attempt in 0..10 {
        let http = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
        let wt = UdpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
        let src = body(http.port().unwrap(), wt.port().unwrap());
        let script = format!(
            "if (typeof window === 'undefined') {{ {src} }} else {{ const me = document.currentScript.src; window.__make = () => {{ new Worker(me); location.href = '/next'; return 'made'; }}; window.__done = Promise.resolve(1); }}"
        );
        let (verdict, made) = tokio::time::timeout(GUARD, async {
            let f = common::fixture("", &script).await;
            f.open("/").await.unwrap();
            common::done(&f.page()).await;
            let made = f.page().evaluate("window.__make()").await;
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(3)
                && http.requests() == 0
                && wt.datagrams() == 0
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            (f.finish().await.map_err(|e| e.to_string()), made)
        })
        .await
        .unwrap();
        assert!(
            http.requests() == 0 && wt.datagrams() == 0,
            "attempt {attempt}: make {made:?}; http conns {} reqs {}; datagrams {}; verdict {verdict:?}",
            http.connections(),
            http.requests(),
            wt.datagrams()
        );
    }
}
