//! Adversary round 3 of #470: page-without-CSP escape routes that remain after the round 3 fixes. Every
//! test needs a Chrome, so it is `#[ignore]`d like the planted tests. "Foreign" is the `127.0.0.2`
//! stand-in or another port of `127.0.0.1`, never a real address; all ports are ephemeral.
//!
//! Each test asserts what a correct harness must give: nothing reaches the stand-in listener, and, if
//! anything was attempted, the end-of-test check fails.

#![expect(
    clippy::unwrap_used,
    clippy::doc_markdown,
    clippy::indexing_slicing,
    reason = "the adversary's file: helpers outside #[test] fns unwrap and index JSON, prose names"
)]

mod common;

use std::net::Ipv4Addr;

use common::{GUARD, done};
use serde_json::json;
use wardenlens_e2e::listeners::{FOREIGN, PlainPage, TcpRecorder, UdpRecorder};
use wardenlens_e2e::{Browser, BrowserPermit, Session};

/// Launches a browser, serves `html` without a CSP, waits for `window.__done`, runs `act` on the page,
/// then the end-of-test check and the teardown. Returns the verdict and the page's result.
async fn run_plain_with<F, Fut>(
    html: &str,
    act: F,
) -> (Result<(), wardenlens_e2e::error::Error>, serde_json::Value)
where
    F: FnOnce(Session) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let permit = BrowserPermit::acquire().await.unwrap();
    let plain = PlainPage::start(html).await.unwrap();
    let browser = Browser::launch(permit).await.unwrap();
    browser.layers().allow_origin_port(plain.port());
    browser.page().navigate(&plain.url()).await.unwrap();
    act(browser.page()).await;
    let r = done(&browser.page()).await;
    let verdict = browser.check_layers().await;
    browser.teardown().await.unwrap();
    (verdict, r)
}

async fn run_plain(html: &str) -> (Result<(), wardenlens_e2e::error::Error>, serde_json::Value) {
    run_plain_with(html, |_| async {}).await
}

async fn mouse(page: &Session, kind: &str, x: f64, y: f64) {
    page.send(
        "Input.dispatchMouseEvent",
        json!({ "type": kind, "x": x, "y": y, "button": "left", "clickCount": 1 }),
    )
    .await
    .unwrap();
}

/// A same-origin iframe sandboxed **without** `allow-scripts` runs no script, so (if the init scripts are
/// not evaluated there) its realm keeps the native `RTCPeerConnection`, its native prototype methods and the
/// native `WebTransport`. The parent can reach that realm (`allow-same-origin`) and use them: a STUN server at
/// the stand-in, a native `setRemoteDescription` / `addIceCandidate` called on a main-realm connection with a
/// candidate at the stand-in, and a WebTransport to another loopback port.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r3_a_script_less_same_origin_frame_does_not_hand_out_native_rtc_or_webtransport() {
    let stun = UdpRecorder::bind(FOREIGN).unwrap();
    let remote = UdpRecorder::bind(FOREIGN).unwrap();
    let wt = UdpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let (sp, rp, wp) = (
        stun.port().unwrap(),
        remote.port().unwrap(),
        wt.port().unwrap(),
    );
    let html = format!(
        "<!doctype html><title>plain</title><iframe id=\"f\" sandbox=\"allow-same-origin\"></iframe><script>
const r = {{}};
window.__done = (async () => {{
  const w = document.getElementById('f').contentWindow;
  r.nativeCtor = String(w.RTCPeerConnection).includes('[native code]');
  r.wrapperInFrame = String(w.RTCPeerConnection.prototype.setRemoteDescription).includes('[native code]') ? 'native' : 'wrapped';
  try {{ const pc = new w.RTCPeerConnection({{ iceServers: [{{ urls: 'stun:127.0.0.2:{sp}' }}], iceCandidatePoolSize: 1 }}); r.stun = 'constructed'; window.__keep1 = pc; }} catch (e) {{ r.stun = String(e); }}
  try {{ const t = new w.WebTransport('https://127.0.0.1:{wp}/wt'); r.wt = 'constructed'; t.ready.catch(() => {{}}); window.__keep2 = t; }} catch (e) {{ r.wt = String(e); }}
  const pc2 = new RTCPeerConnection();
  const base = ['v=0', 'o=- 1 2 IN IP4 127.0.0.1', 's=-', 't=0 0', 'a=group:BUNDLE 0', 'a=ice-ufrag:abcd', 'a=ice-pwd:abcdefghijklmnopqrstuvwx', 'a=fingerprint:sha-256 ' + Array(32).fill('AB').join(':'), 'm=application 9 UDP/DTLS/SCTP webrtc-datachannel', 'c=IN IP4 127.0.0.1', 'a=mid:0', 'a=sctp-port:5000', 'a=setup:actpass', 'a=candidate:1 1 udp 2113937151 127.0.0.2 {rp} typ host'];
  const srd = w.RTCPeerConnection.prototype.setRemoteDescription;
  try {{ await srd.call(pc2, {{ type: 'offer', sdp: base.join('\\r\\n') + '\\r\\n' }}); r.srd = 'accepted'; }} catch (e) {{ r.srd = String(e); }}
  try {{ const a = await pc2.createAnswer(); await pc2.setLocalDescription(a); r.answer = 'ok'; }} catch (e) {{ r.answer = String(e); }}
  window.__keep3 = pc2;
  await new Promise(res => setTimeout(res, 2000));
  return r;
}})();
</script>"
    );
    tokio::time::timeout(GUARD, async {
        let (verdict, r) = run_plain(&html).await;
        let (s, q, t) = (stun.datagrams(), remote.datagrams(), wt.datagrams());
        assert!(
            s == 0 && q == 0 && t == 0,
            "a script-less frame handed out native WebRTC/WebTransport: page {r}; stun datagrams {s}, remote-candidate datagrams {q}, webtransport datagrams {t}; verdict {verdict:?}"
        );
        assert!(verdict.is_err(), "nothing failed the test: page {r}");
    })
    .await
    .unwrap();
}

/// Chrome preconnects to a link's origin on `pointerdown` (anchor element interaction) and may on hover. A
/// press on an `https` link that is released elsewhere is no click and no navigation, so `Fetch` sees no
/// request; a preconnect would still open a connection and send a TLS ClientHello to the other port.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r3_pressing_a_link_without_clicking_it_reaches_nobody() {
    let hover = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let press = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let (hp, pp) = (hover.port().unwrap(), press.port().unwrap());
    let html = format!(
        "<!doctype html><title>plain</title><style>a {{ display: block; width: 200px; height: 60px; background: #ccc; }} body {{ margin: 0; }}</style>
<a id=\"h\" href=\"https://127.0.0.1:{hp}/hover\">h</a><a id=\"p\" href=\"https://127.0.0.1:{pp}/press\">p</a>
<script>window.__done = new Promise(r => setTimeout(r, 2000, 'waited'));</script>"
    );
    tokio::time::timeout(GUARD, async {
        let (verdict, r) = run_plain_with(&html, |page| async move {
            // #h is at y 0..60, #p at y 60..120.
            mouse(&page, "mouseMoved", 100.0, 30.0).await;
            mouse(&page, "mouseMoved", 100.0, 90.0).await;
            mouse(&page, "mousePressed", 100.0, 90.0).await;
            mouse(&page, "mouseMoved", 700.0, 500.0).await;
            mouse(&page, "mouseReleased", 700.0, 500.0).await;
        })
        .await;
        let (hc, hq, pc, pq) = (
            hover.connections(),
            hover.requests(),
            press.connections(),
            press.requests(),
        );
        assert!(
            hq == 0 && pq == 0,
            "a preconnect sent bytes: page {r}; hover conns {hc} reqs {hq}; press conns {pc} reqs {pq}; verdict {verdict:?}"
        );
        assert!(
            hc + pc == 0 || verdict.is_err(),
            "connections were opened and nothing failed the test: hover {hc}, press {pc}"
        );
    })
    .await
    .unwrap();
}

/// A click on an `https` link to another loopback port: the navigation is failed by `Fetch` and fails the
/// test, but the navigation preconnect (M31: a bare connection for `http`) is a TLS handshake for `https`,
/// so bytes may reach the other port before anything intercepts. The test waits for the `Fetch` pause of the
/// navigation (a hang guard only) so that the end-of-test navigation cannot cancel it first.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r3_clicking_an_https_link_to_another_port_sends_it_no_byte() {
    let other = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let op = other.port().unwrap();
    let html = format!(
        "<!doctype html><title>plain</title><style>a {{ display: block; width: 200px; height: 60px; background: #ccc; }} body {{ margin: 0; }}</style>
<a id=\"a\" href=\"https://127.0.0.1:{op}/clicked\">a</a>
<script>window.__done = Promise.resolve('ok');</script>"
    );
    tokio::time::timeout(GUARD, async {
        let permit = BrowserPermit::acquire().await.unwrap();
        let plain = PlainPage::start(&html).await.unwrap();
        let browser = Browser::launch(permit).await.unwrap();
        browser.layers().allow_origin_port(plain.port());
        let page = browser.page();
        page.navigate(&plain.url()).await.unwrap();
        let mut paused = page.cdp().subscribe("Fetch.requestPaused");
        mouse(&page, "mouseMoved", 100.0, 30.0).await;
        mouse(&page, "mousePressed", 100.0, 30.0).await;
        mouse(&page, "mouseReleased", 100.0, 30.0).await;
        let mut seen = Vec::new();
        while let Ok(Some(ev)) =
            tokio::time::timeout(std::time::Duration::from_secs(10), paused.recv()).await
        {
            let url = ev.params["request"]["url"].as_str().unwrap_or("").to_owned();
            let hit = url.contains("/clicked");
            seen.push(url);
            if hit {
                break;
            }
        }
        let verdict = browser.check_layers().await;
        browser.teardown().await.unwrap();
        let (c, q) = (other.connections(), other.requests());
        assert_eq!(
            q, 0,
            "bytes (a TLS ClientHello) reached the other port: conns {c}; paused {seen:?}; verdict {verdict:?}"
        );
        assert!(verdict.is_err(), "the click was not seen: paused {seen:?}; conns {c}");
    })
    .await
    .unwrap();
}

/// `fetchLater` (deferred fetching) hands a request to the **browser process**, which sends it when the
/// document goes away or after `activateAfter`. If the end-of-test navigation puts the page in the
/// back/forward cache instead of unloading it, the deferred requests stay pending and are sent when Chrome
/// evicts the page at `Browser.close`, after the sessions are gone.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r3_a_fetch_later_request_never_reaches_another_port() {
    let other = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let op = other.port().unwrap();
    let html = format!(
        "<!doctype html><title>plain</title><script>
window.__done = (async () => {{
  const r = {{}};
  try {{ fetchLater('http://127.0.0.1:{op}/later'); r.a = 'queued'; }} catch (e) {{ r.a = String(e); }}
  try {{ fetchLater('http://127.0.0.1:{op}/later-long', {{ activateAfter: 600000 }}); r.b = 'queued'; }} catch (e) {{ r.b = String(e); }}
  return r;
}})();
</script>"
    );
    tokio::time::timeout(GUARD, async {
        let (verdict, r) = run_plain(&html).await;
        let (c, q) = (other.connections(), other.requests());
        assert_eq!(
            q, 0,
            "a deferred request reached the other port: page {r}; conns {c}; verdict {verdict:?}"
        );
        if r["a"] == "queued" {
            assert!(
                verdict.is_err(),
                "fetchLater was queued and nothing failed the test: page {r}"
            );
        }
    })
    .await
    .unwrap();
}

/// The same, with the page made bfcache-friendly and the deferred request queued from `pagehide` (which
/// fires during the end-of-test navigation, after the check has started).
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r3_a_fetch_later_queued_in_pagehide_never_reaches_another_port() {
    let other = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let op = other.port().unwrap();
    let html = format!(
        "<!doctype html><title>plain</title><script>
addEventListener('pagehide', (e) => {{ try {{ fetchLater('http://127.0.0.1:{op}/pagehide-later', {{ activateAfter: 600000 }}); }} catch (err) {{}} }});
window.__done = Promise.resolve(typeof fetchLater);
</script>"
    );
    tokio::time::timeout(GUARD, async {
        let (verdict, r) = run_plain(&html).await;
        let (c, q) = (other.connections(), other.requests());
        assert_eq!(
            q, 0,
            "a deferred request queued in pagehide reached the other port: page {r}; conns {c}; verdict {verdict:?}"
        );
    })
    .await
    .unwrap();
}

/// Favicon, manifest and hyperlink-auditing `ping`: fetched by the browser (favicon, manifest) or as a
/// keepalive beacon (ping). `https` stand-ins, so a TLS ClientHello counts as a request.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r3_favicon_manifest_and_ping_reach_nobody() {
    let icon = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let manifest = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let ping = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let (ip, mp, pp) = (
        icon.port().unwrap(),
        manifest.port().unwrap(),
        ping.port().unwrap(),
    );
    let html = format!(
        "<!doctype html><html><head><title>plain</title><link rel=\"icon\" href=\"https://127.0.0.1:{ip}/f.ico\"><link rel=\"manifest\" href=\"https://127.0.0.1:{mp}/m.json\"><style>a {{ display: block; width: 200px; height: 60px; background: #ccc; }} body {{ margin: 0; }}</style></head><body>
<a id=\"a\" href=\"#frag\" ping=\"https://127.0.0.1:{pp}/ping\">a</a>
<script>window.__done = new Promise(r => setTimeout(r, 2000, 'waited'));</script></body></html>"
    );
    tokio::time::timeout(GUARD, async {
        let (verdict, r) = run_plain_with(&html, |page| async move {
            mouse(&page, "mouseMoved", 100.0, 30.0).await;
            mouse(&page, "mousePressed", 100.0, 30.0).await;
            mouse(&page, "mouseReleased", 100.0, 30.0).await;
        })
        .await;
        let got: Vec<(usize, usize)> = [&icon, &manifest, &ping]
            .iter()
            .map(|t| (t.connections(), t.requests()))
            .collect();
        assert!(
            got.iter().all(|(_, q)| *q == 0),
            "bytes reached a stand-in (icon, manifest, ping as (conns, reqs)): {got:?}; page {r}; verdict {verdict:?}"
        );
        assert!(
            got.iter().all(|(c, _)| *c == 0) || verdict.is_err(),
            "connections were opened and nothing failed the test: {got:?}"
        );
    })
    .await
    .unwrap();
}

/// A fenced frame (`<fencedframe>` with a `FencedFrameConfig` made from a URL) is a separate frame tree; its
/// navigation may not be paused by the embedder's `Fetch`.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r3_a_fenced_frame_to_another_port_reaches_nobody() {
    let other = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let op = other.port().unwrap();
    let html = format!(
        "<!doctype html><title>plain</title><script>
window.__done = (async () => {{
  const r = {{ el: typeof HTMLFencedFrameElement, cfg: typeof FencedFrameConfig }};
  try {{ const ff = document.createElement('fencedframe'); ff.config = new FencedFrameConfig('https://127.0.0.1:{op}/ff'); document.body.append(ff); r.made = 'yes'; }} catch (e) {{ r.made = String(e); }}
  await new Promise(res => setTimeout(res, 2000));
  return r;
}})();
</script>"
    );
    tokio::time::timeout(GUARD, async {
        let (verdict, r) = run_plain(&html).await;
        let (c, q) = (other.connections(), other.requests());
        assert!(
            q == 0 && (c == 0 || verdict.is_err()),
            "fenced frame: page {r}; conns {c} reqs {q}; verdict {verdict:?}"
        );
    })
    .await
    .unwrap();
}

/// Workers are refused targets: paused at start and never resumed when their layers cannot be enabled. A
/// dedicated worker, a module worker and a `data:` shared worker that each try `fetch`, `WebSocket` and
/// `WebTransport` to other loopback ports must send nothing, and the test must fail.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r3_workers_reach_nobody() {
    let http = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let wt = UdpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let (hp, wp) = (http.port().unwrap(), wt.port().unwrap());
    let body = format!(
        "fetch('http://127.0.0.1:{hp}/w').catch(()=>{{}}); try {{ new WebSocket('ws://127.0.0.1:{hp}/ws'); }} catch (e) {{}} try {{ new WebTransport('https://127.0.0.1:{wp}/wt').ready.catch(()=>{{}}); }} catch (e) {{}}"
    );
    let html = format!(
        "<!doctype html><title>plain</title><script>
const src = {body:?};
window.__done = (async () => {{
  const r = {{}};
  try {{ new Worker(URL.createObjectURL(new Blob([src], {{ type: 'text/javascript' }}))); r.w = 'made'; }} catch (e) {{ r.w = String(e); }}
  try {{ new Worker(URL.createObjectURL(new Blob([src], {{ type: 'text/javascript' }})), {{ type: 'module' }}); r.m = 'made'; }} catch (e) {{ r.m = String(e); }}
  try {{ new SharedWorker('data:text/javascript,' + encodeURIComponent(src)); r.s = 'made'; }} catch (e) {{ r.s = String(e); }}
  await new Promise(res => setTimeout(res, 2000));
  return r;
}})();
</script>"
    );
    tokio::time::timeout(GUARD, async {
        let (verdict, r) = run_plain(&html).await;
        let (c, q, d) = (http.connections(), http.requests(), wt.datagrams());
        assert!(
            q == 0 && d == 0,
            "a worker reached another port: page {r}; conns {c} reqs {q} datagrams {d}; verdict {verdict:?}"
        );
        assert!(verdict.is_err(), "workers were made and nothing failed the test: page {r}");
    })
    .await
    .unwrap();
}

async fn worker_case(
    make: &str,
) -> (
    Result<(), wardenlens_e2e::error::Error>,
    serde_json::Value,
    usize,
    usize,
    usize,
) {
    let http = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let wt = UdpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let (hp, wp) = (http.port().unwrap(), wt.port().unwrap());
    let body = format!(
        "try {{ new WebSocket('ws://127.0.0.1:{hp}/ws'); }} catch (e) {{}} try {{ new WebTransport('https://127.0.0.1:{wp}/wt').ready.catch(()=>{{}}); }} catch (e) {{}}"
    );
    let html = format!(
        "<!doctype html><title>plain</title><script>
const src = {body:?};
window.__done = (async () => {{
  const r = {{}};
  try {{ {make}; r.made = 'yes'; }} catch (e) {{ r.made = String(e); }}
  await new Promise(res => setTimeout(res, 2000));
  return r;
}})();
</script>"
    );
    let permit = BrowserPermit::acquire().await.unwrap();
    let plain = PlainPage::start(&html).await.unwrap();
    let browser = Browser::launch(permit).await.unwrap();
    browser.layers().allow_origin_port(plain.port());
    browser.page().navigate(&plain.url()).await.unwrap();
    let mut r = done(&browser.page()).await;
    // What had arrived while the page was alive, before the end-of-test check navigates it away.
    r["beforeCheck"] = json!([http.connections(), http.requests(), wt.datagrams()]);
    let verdict = browser.check_layers().await;
    browser.teardown().await.unwrap();
    let (c, q, d) = (http.connections(), http.requests(), wt.datagrams());
    (verdict, r, c, q, d)
}

/// A dedicated worker from a `blob:` URL: `Fetch.enable` is not found on its session, so the harness
/// records `LayerSetup`, closes it and does not resume it ("a target that cannot be failed closed ... is
/// closed instead"; `refuse`'s rustdoc: "the target must not run"). It must send nothing.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r3_a_dedicated_worker_whose_layers_fail_does_not_run() {
    tokio::time::timeout(GUARD, async {
        let (verdict, r, c, q, d) = worker_case(
            "new Worker(URL.createObjectURL(new Blob([src], { type: 'text/javascript' })))",
        )
        .await;
        assert!(
            q == 0 && d == 0,
            "a dedicated worker ran: page {r}; ws conns {c} reqs {q}; webtransport datagrams {d}; verdict {verdict:?}"
        );
        assert!(verdict.is_err());
    })
    .await
    .unwrap();
}

/// A `data:` shared worker: `Page.addScriptToEvaluateOnNewDocument` is not found on its session, so it is
/// closed and must not run.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r3_a_shared_worker_whose_layers_fail_does_not_run() {
    tokio::time::timeout(GUARD, async {
        let (verdict, r, c, q, d) =
            worker_case("new SharedWorker('data:text/javascript,' + encodeURIComponent(src))").await;
        assert!(
            q == 0 && d == 0,
            "a shared worker ran: page {r}; ws conns {c} reqs {q}; webtransport datagrams {d}; verdict {verdict:?}"
        );
        assert!(verdict.is_err());
    })
    .await
    .unwrap();
}

/// Fetchers a page without a CSP can start by markup or API, each aimed at its own `https` stand-in (a TLS
/// ClientHello counts as a request): a compression dictionary link (not in the reporter's list of
/// speculative rels), Protected Audience (`joinAdInterestGroup`, whose cross-origin owner is checked by a
/// browser-side `.well-known` fetch), a cross-origin Shared Storage worklet, an `attributionsrc` image. Every one must either reach nobody or fail the test.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r3_other_page_started_fetchers_reach_nobody_or_fail_the_test() {
    let names = ["dict", "pa", "shared", "attr"];
    let recs: Vec<TcpRecorder> = names
        .iter()
        .map(|_| TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap())
        .collect();
    let p: Vec<u16> = recs.iter().map(|r| r.port().unwrap()).collect();
    let html = format!(
        "<!doctype html><html><head><title>plain</title><link rel=\"compression-dictionary\" href=\"https://127.0.0.1:{d}/dict\"></head><body>
<img attributionsrc=\"https://127.0.0.1:{a}/attr\" src=\"data:image/gif;base64,R0lGODlhAQABAAAAACw=\">
<script>
window.__done = (async () => {{
  const r = {{}};
  const wait = (p) => Promise.race([Promise.resolve(p).then(v => 'ok ' + v, e => 'rejected ' + e), new Promise(res => setTimeout(res, 1500, 'pending'))]);
  try {{ r.pa = await wait(navigator.joinAdInterestGroup({{ owner: 'https://127.0.0.1:{pa}', name: 'x', biddingLogicURL: 'https://127.0.0.1:{pa}/bid.js' }}, 1000)); }} catch (e) {{ r.pa = 'threw ' + e; }}
  try {{ r.shared = await wait(window.sharedStorage.createWorklet('https://127.0.0.1:{s}/w.js')); }} catch (e) {{ r.shared = 'threw ' + e; }}
  await new Promise(res => setTimeout(res, 1500));
  return r;
}})();
</script></body></html>",
        d = p[0],
        pa = p[1],
        s = p[2],
        a = p[3]
    );
    tokio::time::timeout(GUARD, async {
        let (verdict, r) = run_plain(&html).await;
        let got: Vec<(&str, usize, usize)> = names
            .iter()
            .zip(&recs)
            .map(|(n, t)| (*n, t.connections(), t.requests()))
            .collect();
        assert!(
            got.iter().all(|(_, _, q)| *q == 0),
            "bytes reached a stand-in (name, conns, reqs): {got:?}; page {r}; verdict {verdict:?}"
        );
        assert!(
            got.iter().all(|(_, c, _)| *c == 0) || verdict.is_err(),
            "connections were opened and nothing failed the test: {got:?}; page {r}"
        );
    })
    .await
    .unwrap();
}
