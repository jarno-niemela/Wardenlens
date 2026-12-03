//! Adversary round 4 of #470: the "navigate or kill" decision of the end-of-test check is taken from
//! `Layers::uninert` once, at its start. A worker whose refusal has not finished by then, or that is made
//! by the page during the end-of-test navigation itself, is not in that list, so the page is navigated and
//! the worker is released (M40). Every test needs a Chrome, so it is `#[ignore]`d. Loopback ephemeral
//! ports only.

#![expect(
    clippy::unwrap_used,
    reason = "the adversary's file: helpers outside #[test] fns unwrap"
)]

mod common;

use std::net::Ipv4Addr;

use common::{GUARD, done};
use wardenlens_e2e::listeners::{PlainPage, TcpRecorder, UdpRecorder};
use wardenlens_e2e::{Browser, BrowserPermit};

/// The worker's body: a WebSocket and a WebTransport to other loopback ports.
fn body(hp: u16, wp: u16) -> String {
    format!(
        "try {{ new WebSocket('ws://127.0.0.1:{hp}/ws'); }} catch (e) {{}} try {{ new WebTransport('https://127.0.0.1:{wp}/wt').ready.catch(()=>{{}}); }} catch (e) {{}}"
    )
}

/// Serves `html`, runs `act` (an expression evaluated on the page right before the check, or none), then
/// the end-of-test check and the teardown. Returns the verdict and what reached the two stand-ins.
async fn run(
    html: &str,
    act: Option<&str>,
    http: &TcpRecorder,
    wt: &UdpRecorder,
) -> (Result<(), wardenlens_e2e::error::Error>, String) {
    let permit = BrowserPermit::acquire().await.unwrap();
    let plain = PlainPage::start(html).await.unwrap();
    let browser = Browser::launch(permit).await.unwrap();
    browser.layers().allow_origin_port(plain.port());
    browser.page().navigate(&plain.url()).await.unwrap();
    let r = done(&browser.page()).await;
    if let Some(expr) = act {
        browser.page().evaluate(expr).await.unwrap();
    }
    let verdict = browser.check_layers().await;
    let entries = format!("{:?}", browser.layers().report().entries());
    browser.teardown().await.unwrap();
    let seen = format!(
        "page {r}; ws conns {} reqs {}; webtransport datagrams {}; entries {entries}",
        http.connections(),
        http.requests(),
        wt.datagrams()
    );
    (verdict, seen)
}

/// A dedicated worker made by the test's last step, right before `check_layers`: its refusal (three round
/// trips before `Fetch.enable` fails) has not finished when the check reads `uninert`, so the check
/// navigates the page, which releases the worker.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r4_a_worker_made_right_before_the_check_does_not_run() {
    tokio::time::timeout(GUARD, async {
        let http = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
        let wt = UdpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
        let src = body(http.port().unwrap(), wt.port().unwrap());
        let html = format!(
            "<!doctype html><title>plain</title><script>
const src = {src:?};
window.__make = () => {{ new Worker(URL.createObjectURL(new Blob([src], {{ type: 'text/javascript' }}))); return 'made'; }};
window.__done = Promise.resolve('ready');
</script>"
        );
        let (verdict, seen) = run(&html, Some("window.__make()"), &http, &wt).await;
        assert!(
            http.requests() == 0 && wt.datagrams() == 0,
            "a worker made right before the check ran: {seen}; verdict {verdict:?}"
        );
        assert!(verdict.is_err(), "{seen}");
    })
    .await
    .unwrap();
}

/// A dedicated worker made by the page's `pagehide` handler, i.e. during the end-of-test navigation that
/// the check already decided to do: it cannot be in `uninert` when the decision is taken.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r4_a_worker_made_in_pagehide_does_not_run() {
    tokio::time::timeout(GUARD, async {
        let http = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
        let wt = UdpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
        let src = body(http.port().unwrap(), wt.port().unwrap());
        let html = format!(
            "<!doctype html><title>plain</title><script>
const src = {src:?};
const make = () => {{ try {{ new Worker(URL.createObjectURL(new Blob([src], {{ type: 'text/javascript' }}))); }} catch (e) {{}} }};
addEventListener('pagehide', make);
addEventListener('visibilitychange', make);
window.__done = Promise.resolve('ready');
</script>"
        );
        let (verdict, seen) = run(&html, None, &http, &wt).await;
        assert!(
            http.requests() == 0 && wt.datagrams() == 0,
            "a worker made during the end-of-test navigation ran: {seen}; verdict {verdict:?}"
        );
    })
    .await
    .unwrap();
}

/// A shared worker made right before the check (its refusal also fails only after several round trips).
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r4_a_shared_worker_made_right_before_the_check_does_not_run() {
    tokio::time::timeout(GUARD, async {
        let http = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
        let wt = UdpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
        let src = body(http.port().unwrap(), wt.port().unwrap());
        let html = format!(
            "<!doctype html><title>plain</title><script>
const src = {src:?};
window.__make = () => {{ new SharedWorker('data:text/javascript,' + encodeURIComponent(src)); return 'made'; }};
window.__done = Promise.resolve('ready');
</script>"
        );
        let (verdict, seen) = run(&html, Some("window.__make()"), &http, &wt).await;
        assert!(
            http.requests() == 0 && wt.datagrams() == 0,
            "a shared worker made right before the check ran: {seen}; verdict {verdict:?}"
        );
        assert!(verdict.is_err(), "{seen}");
    })
    .await
    .unwrap();
}

/// The same worker, but the test waits until Chrome has **announced** it (`Target.attachedToTarget`, so
/// its `UnexpectedTarget` is recorded and its refusal has started) before the check: the refusal's
/// `Fetch.enable` has still not failed when the check reads `uninert`, so the page is navigated and the
/// worker runs. The verdict fails (the target was recorded), but the requests went out.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r4_a_worker_announced_right_before_the_check_does_not_run() {
    tokio::time::timeout(GUARD, async {
        let http = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
        let wt = UdpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
        let src = body(http.port().unwrap(), wt.port().unwrap());
        let html = format!(
            "<!doctype html><title>plain</title><script>
const src = {src:?};
window.__make = () => {{ new Worker(URL.createObjectURL(new Blob([src], {{ type: 'text/javascript' }}))); return 'made'; }};
window.__done = Promise.resolve('ready');
</script>"
        );
        let permit = BrowserPermit::acquire().await.unwrap();
        let plain = PlainPage::start(&html).await.unwrap();
        let browser = Browser::launch(permit).await.unwrap();
        browser.layers().allow_origin_port(plain.port());
        let page = browser.page();
        page.navigate(&plain.url()).await.unwrap();
        done(&page).await;
        let mut attached = page.cdp().subscribe("Target.attachedToTarget");
        page.evaluate("window.__make()").await.unwrap();
        // (Round 6: Chrome is killed when the worker is announced, which can be before its attach event
        // is read; the event is recorded when it came, the assertions do not depend on it.)
        let ev = attached.recv().await;
        let verdict = browser.check_layers().await;
        let entries = format!("{:?}", browser.layers().report().entries());
        browser.teardown().await.unwrap();
        let (c, q, d) = (http.connections(), http.requests(), wt.datagrams());
        assert!(
            q == 0 && d == 0,
            "an announced worker ran: attach {}; ws conns {c} reqs {q}; webtransport datagrams {d}; entries {entries}; verdict {verdict:?}",
            ev.as_ref().map_or(serde_json::Value::Null, |e| e.params.clone())
        );
        assert!(verdict.is_err());
    })
    .await
    .unwrap();
}

/// Round 4's teardown claim: "a direct `Browser::teardown()` without `check_layers` on a browser that
/// navigated kills rather than closes". `navigated` is only set by `Session::navigate`; a navigation
/// through the public `Session::send("Page.navigate", ..)` is not seen, so the teardown sends
/// `Browser.close`, which runs the page's `pagehide` handler after the sessions are gone (M36).
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r4_a_bare_teardown_after_a_navigation_by_send_runs_no_unload_handler() {
    tokio::time::timeout(GUARD, async {
        let other = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
        let op = other.port().unwrap();
        let html = format!(
            "<!doctype html><title>plain</title><script>
addEventListener('pagehide', () => {{ fetch('http://127.0.0.1:{op}/bye', {{ keepalive: true, mode: 'no-cors' }}); }});
window.__done = Promise.resolve('ok');
</script>"
        );
        let permit = BrowserPermit::acquire().await.unwrap();
        let plain = PlainPage::start(&html).await.unwrap();
        let browser = Browser::launch(permit).await.unwrap();
        browser.layers().allow_origin_port(plain.port());
        let page = browser.page();
        page.send("Page.navigate", serde_json::json!({ "url": plain.url() }))
            .await
            .unwrap();
        // The page's script has run once `__done` is there (a hang guard bounds the wait).
        let mut r = serde_json::Value::Null;
        for _ in 0..200 {
            r = page
                .evaluate("typeof window.__done === 'object' ? 'ok' : 'no'")
                .await
                .unwrap();
            if r == "ok" {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(r, "ok");
        browser.teardown().await.unwrap();
        assert_eq!(
            other.requests(),
            0,
            "Browser.close ran the pagehide handler: conns {}",
            other.connections()
        );
    })
    .await
    .unwrap();
}
