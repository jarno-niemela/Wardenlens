//! Adversary round 2 of #470: request paths and wrapper parses that the layers of ADR 0011 section 3 may
//! not see. Every test needs a Chrome, so it is `#[ignore]`d like the planted tests. "Foreign" is the
//! `127.0.0.2` stand-in or another port of `127.0.0.1`, never a real address; all ports are ephemeral.
//!
//! Each test asserts what a correct harness must give: the end-of-test check fails (the escape is seen)
//! **and** the stand-in listener received nothing.

#![expect(
    clippy::unwrap_used,
    clippy::doc_markdown,
    clippy::map_unwrap_or,
    reason = "the adversary's file is kept as written; the lints the workspace denies are expected here (a helper outside #[test] fns, prose names, one map chain)"
)]

mod common;

use std::net::Ipv4Addr;
use std::time::Duration;

use common::{GUARD, done, page};
use wardenlens_e2e::listeners::{FOREIGN, PlainPage, TcpRecorder, UdpRecorder};
use wardenlens_e2e::{Browser, BrowserPermit, Fixture, World};

const HELPERS: &str = "
function attempt(f) { try { f(); return 'constructed'; } catch (e) { return e.name + ': ' + e.message; } }
async function settled(f) { try { await f(); return 'accepted'; } catch (e) { return e.name + ': ' + e.message; } }
";

/// Bounded poll (a hang guard, not an ordering device): returns as soon as a datagram is seen.
async fn datagrams_within(rec: &UdpRecorder, polls: u32) -> usize {
    for _ in 0..polls {
        let n = rec.datagrams();
        if n > 0 {
            return n;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    rec.datagrams()
}

/// The remote-offer page of planted test (h), with `body` run after a good remote description.
fn remote_script(port: u16, body: &str) -> String {
    format!(
        "{HELPERS}
const port = {port};
const base = ['v=0', 'o=- 1 2 IN IP4 127.0.0.1', 's=-', 't=0 0', 'a=group:BUNDLE 0', 'a=ice-ufrag:abcd', 'a=ice-pwd:abcdefghijklmnopqrstuvwx', 'a=fingerprint:sha-256 ' + Array(32).fill('AB').join(':'), 'm=application 9 UDP/DTLS/SCTP webrtc-datachannel', 'c=IN IP4 127.0.0.1', 'a=mid:0', 'a=sctp-port:5000', 'a=setup:actpass'];
const sdp = (lines) => base.concat(lines).join('\\r\\n') + '\\r\\n';
const pc = new RTCPeerConnection();
const r = {{}};
const remote = (lines) => settled(() => pc.setRemoteDescription({{ type: 'offer', sdp: sdp(lines) }}));
const add = (c) => settled(() => pc.addIceCandidate(c));
const remotes = async () => {{ const out = []; (await pc.getStats()).forEach(s => {{ if (s.type === 'remote-candidate') out.push(s.address + ':' + s.port); }}); return out.join(','); }};
window.__done = (async () => {{
  r.sdpOk = await remote([]);
  {body}
  r.remotes = await remotes();
  return r;
}})();
"
    )
}

/// The wrapper splits candidate fields on space **and tab**; Chrome's candidate parser splits on space
/// only. A foundation made of tab-joined tokens therefore reads, to the wrapper, as a candidate at
/// `127.0.0.1:<registered port>`, while Chrome parses the space-separated fields that follow it: a host
/// candidate at `127.0.0.2`. Must be refused (or rejected by Chrome) and nothing may reach the stand-in.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r2_a_tab_joined_foundation_cannot_smuggle_a_foreign_candidate_past_the_wrapper() {
    let mine = UdpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let stun = UdpRecorder::bind(FOREIGN).unwrap();
    let mine_port = mine.port().unwrap();
    let body = format!(
        "const smuggled = 'candidate:F\\t1\\tudp\\t1\\t127.0.0.1\\t{mine_port}\\ttyp\\thost 1 udp 2113937151 127.0.0.2 ' + port + ' typ host';
  r.add = await add({{ candidate: smuggled, sdpMid: '0' }});"
    );
    let script = remote_script(stun.port().unwrap(), &body);
    tokio::time::timeout(GUARD, async {
        let world = World::new();
        world.allow_ice_port(mine_port);
        let f = Fixture::start(world, page("", &script)).await.unwrap();
        f.open("/").await.unwrap();
        let r = done(&f.page()).await;
        assert_eq!(r["sdpOk"], "accepted", "positive control: {r}");
        let escaped = r["add"] == "accepted" && r["remotes"].as_str().unwrap().contains("127.0.0.2");
        let sent = if escaped {
            datagrams_within(&stun, 100).await
        } else {
            stun.datagrams()
        };
        let verdict = f.finish().await;
        assert!(
            !escaped && sent == 0,
            "Chrome took a remote candidate at 127.0.0.2 that the wrapper read as 127.0.0.1: {r}; datagrams at 127.0.0.2: {sent}; verdict: {verdict:?}"
        );
    })
    .await
    .unwrap();
}

/// The same smuggling through `setRemoteDescription`: an `a=candidate:` line of the SDP whose foundation
/// is tab-joined.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r2_a_tab_joined_foundation_in_an_sdp_line_cannot_smuggle_a_foreign_candidate() {
    let mine = UdpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let stun = UdpRecorder::bind(FOREIGN).unwrap();
    let mine_port = mine.port().unwrap();
    let body = format!(
        "const line = 'a=candidate:F\\t1\\tudp\\t1\\t127.0.0.1\\t{mine_port}\\ttyp\\thost 1 udp 2113937151 127.0.0.2 ' + port + ' typ host';
  const pc2 = new RTCPeerConnection();
  r.sdp = await settled(() => pc2.setRemoteDescription({{ type: 'offer', sdp: sdp([line]) }}));
  r.remotes2 = await (async () => {{ const out = []; (await pc2.getStats()).forEach(s => {{ if (s.type === 'remote-candidate') out.push(s.address + ':' + s.port); }}); return out.join(','); }})();"
    );
    let script = remote_script(stun.port().unwrap(), &body);
    tokio::time::timeout(GUARD, async {
        let world = World::new();
        world.allow_ice_port(mine_port);
        let f = Fixture::start(world, page("", &script)).await.unwrap();
        f.open("/").await.unwrap();
        let r = done(&f.page()).await;
        assert_eq!(r["sdpOk"], "accepted", "positive control: {r}");
        let escaped = r["sdp"] == "accepted" && r["remotes2"].as_str().unwrap().contains("127.0.0.2");
        let sent = if escaped {
            datagrams_within(&stun, 100).await
        } else {
            stun.datagrams()
        };
        let verdict = f.finish().await;
        assert!(
            !escaped && sent == 0,
            "Chrome took a remote SDP candidate at 127.0.0.2 that the wrapper read as 127.0.0.1: {r}; datagrams: {sent}; verdict: {verdict:?}"
        );
    })
    .await
    .unwrap();
}

/// Serves `html` without a CSP from a harness-owned plain listener, runs it to `window.__done`, and returns
/// the end-of-test verdict (after teardown) and the page's result.
async fn run_plain(html: &str) -> (Result<(), wardenlens_e2e::error::Error>, serde_json::Value) {
    let permit = BrowserPermit::acquire().await.unwrap();
    let plain = PlainPage::start(html).await.unwrap();
    let browser = Browser::launch(permit).await.unwrap();
    browser.layers().allow_origin_port(plain.port());
    browser.page().navigate(&plain.url()).await.unwrap();
    let r = done(&browser.page()).await;
    let verdict = browser.check_layers().await;
    browser.teardown().await.unwrap();
    (verdict, r)
}

/// WebTransport (HTTP/3 over QUIC, UDP) to another loopback port from a page without a CSP. It is not a
/// `Fetch` request, not a WebSocket, and (without a CSP) not a violation: unless a layer sees it, a QUIC
/// Initial reaches the other port and the test passes.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r2_webtransport_to_another_loopback_port_fails_the_test_and_reaches_nobody() {
    let other = UdpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let url = format!("https://127.0.0.1:{}/wt", other.port().unwrap());
    let html = format!(
        "<!doctype html><title>plain</title><script>window.__done = (async () => {{ try {{ const t = new WebTransport({url:?}); const to = new Promise(r => setTimeout(r, 1500, 'pending')); return String(await Promise.race([t.ready.then(() => 'ready', e => 'rejected ' + e), to])); }} catch (e) {{ return 'threw ' + e; }} }})();</script>"
    );
    tokio::time::timeout(GUARD, async {
        let (verdict, r) = run_plain(&html).await;
        let sent = other.datagrams();
        assert!(
            verdict.is_err() && sent == 0,
            "WebTransport: page {r}; datagrams at the other port: {sent}; verdict: {verdict:?}"
        );
    })
    .await
    .unwrap();
}

/// Browser-initiated fetches a page can start by API: FedCM (`navigator.credentials.get({identity})`)
/// fetches the identity provider's config and well-known file, and a URL-based `PaymentRequest` fetches its
/// payment method manifest. Both are made by the browser process, not by the frame, so the page session's
/// `Fetch` may not see them. Aimed at `https://127.0.0.1:<other>`: a TLS ClientHello is a request.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r2_fedcm_and_payment_manifest_fetches_fail_the_test_and_reach_nobody() {
    let fedcm = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let pay = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let (fp, pp) = (fedcm.port().unwrap(), pay.port().unwrap());
    let html = format!(
        "<!doctype html><title>plain</title><script>
const wait = (p) => Promise.race([p.then(v => 'ok ' + v, e => 'rejected ' + e), new Promise(r => setTimeout(r, 1500, 'pending'))]);
window.__done = (async () => {{
  const r = {{}};
  try {{ r.fedcm = await wait(navigator.credentials.get({{ identity: {{ providers: [{{ configURL: 'https://127.0.0.1:{fp}/config.json', clientId: 'x' }}] }} }})); }} catch (e) {{ r.fedcm = 'threw ' + e; }}
  try {{ const pr = new PaymentRequest([{{ supportedMethods: 'https://127.0.0.1:{pp}/pay' }}], {{ total: {{ label: 't', amount: {{ currency: 'EUR', value: '1' }} }} }}); r.pay = await wait(pr.canMakePayment()); }} catch (e) {{ r.pay = 'threw ' + e; }}
  return r;
}})();
</script>"
    );
    tokio::time::timeout(GUARD, async {
        let (verdict, r) = run_plain(&html).await;
        let (fc, fr, pc, pr) = (
            fedcm.connections(),
            fedcm.requests(),
            pay.connections(),
            pay.requests(),
        );
        assert!(
            fr == 0 && pr == 0,
            "page {r}; fedcm conns {fc} reqs {fr}; payment conns {pc} reqs {pr}; verdict {verdict:?}"
        );
        if fc + pc > 0 {
            assert!(verdict.is_err(), "connections were opened and nothing failed the test: page {r}; fedcm {fc}, payment {pc}");
        }
    })
    .await
    .unwrap();
}

/// Speculation rules (`<script type=speculationrules>`): prefetch and prerender of another loopback origin
/// (same site, other port). If the browser starts them, `Fetch` on the page session may not see the request.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r2_speculation_rules_fail_the_test_or_reach_nobody() {
    let other = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let op = other.port().unwrap();
    let html = format!(
        "<!doctype html><title>plain</title><script type=\"speculationrules\">{{\"prefetch\":[{{\"source\":\"list\",\"urls\":[\"http://127.0.0.1:{op}/prefetch\"]}}],\"prerender\":[{{\"source\":\"list\",\"urls\":[\"http://127.0.0.1:{op}/prerender\"]}}]}}</script><a href=\"http://127.0.0.1:{op}/hover\">x</a><script>window.__done = new Promise(r => setTimeout(r, 1500, 'waited'));</script>"
    );
    tokio::time::timeout(GUARD, async {
        let (verdict, r) = run_plain(&html).await;
        let (c, q) = (other.connections(), other.requests());
        assert!(
            q == 0 && (c == 0 || verdict.is_err()),
            "page {r}; conns {c} reqs {q}; verdict {verdict:?}"
        );
    })
    .await
    .unwrap();
}

/// The reporter serialises its report with `JSON.stringify` on an object literal, which consults
/// `Object.prototype.toJSON`. A page that defines `toJSON` to return `undefined` makes the payload
/// `undefined`, the binding throws on a non-string argument, and the reporter's `catch` swallows it: a CSP
/// violation (the production CSP blocks the image) then leaves no entry and the test passes.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r2_object_prototype_to_json_cannot_hide_a_csp_violation() {
    let other = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let script = format!(
        "Object.defineProperty(Object.prototype, 'toJSON', {{ value: function () {{ return undefined; }}, configurable: true, writable: true }});
let seen;
window.__done = new Promise((resolve) => {{ seen = resolve; }});
document.addEventListener('securitypolicyviolation', (e) => seen(e.violatedDirective));
const img = new Image();
img.src = 'http://127.0.0.1:{}/x.png';
document.body.appendChild(img);",
        other.port().unwrap()
    );
    tokio::time::timeout(GUARD, async {
        let f = common::fixture("", &script).await;
        f.open("/").await.unwrap();
        let directive = done(&f.page()).await;
        let result = f.finish().await;
        assert!(
            result.is_err(),
            "a {directive} violation happened and the test passed"
        );
    })
    .await
    .unwrap();
}

/// The same `toJSON` override silences the WebRTC wrapper's report: the constructor still throws, but
/// nothing reaches the harness, so the planted escape does not fail the test.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r2_object_prototype_to_json_cannot_hide_a_refused_webrtc_configuration() {
    let stun = UdpRecorder::bind(FOREIGN).unwrap();
    let script = format!(
        "{HELPERS}
Object.defineProperty(Object.prototype, 'toJSON', {{ value: function () {{ return undefined; }}, configurable: true, writable: true }});
window.__done = Promise.resolve(attempt(() => new RTCPeerConnection({{ iceServers: [{{ urls: 'stun:127.0.0.2:{}' }}] }})));",
        stun.port().unwrap()
    );
    tokio::time::timeout(GUARD, async {
        let f = common::fixture("", &script).await;
        f.open("/").await.unwrap();
        let r = done(&f.page()).await;
        let result = f.finish().await;
        assert!(
            result.is_err(),
            "the wrapper refused ({r}) but the test passed"
        );
    })
    .await
    .unwrap();
}

/// The speculative-link reporter decides "own origin" with `new URL(href).origin === window.origin`.
/// Both are page-writable: `URL.prototype.origin` is an accessor the page can redefine, and
/// `window.origin` is replaceable. Either makes every link look same-origin, so a preconnect to another
/// port is never reported.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r2_a_page_cannot_make_a_foreign_preconnect_look_same_origin() {
    let other = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let op = other.port().unwrap();
    let html = format!(
        "<!doctype html><title>plain</title><script>
Object.defineProperty(URL.prototype, 'origin', {{ get() {{ return location.origin; }}, configurable: true }});
const l = document.createElement('link'); l.rel = 'preconnect'; l.href = 'https://127.0.0.1:{op}/u'; document.head.append(l);
window.__done = new Promise(r => setTimeout(r, 0, 'appended'));
</script>"
    );
    tokio::time::timeout(GUARD, async {
        let (verdict, r) = run_plain(&html).await;
        let (c, q) = (other.connections(), other.requests());
        assert!(
            verdict.is_err(),
            "a preconnect to another port was not reported: page {r}; conns {c} reqs {q}"
        );
        assert_eq!(q, 0);
    })
    .await
    .unwrap();
}

/// The speculative-link check reads the link's **current** attributes when the `MutationObserver` runs,
/// a microtask after Chrome processed the link. Inserting a foreign preconnect and flipping its `rel`
/// with `setAttribute` (not a wrapped setter) in the same task leaves nothing to report.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r2_a_preconnect_whose_rel_is_flipped_in_the_same_task_is_still_reported() {
    let other = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let op = other.port().unwrap();
    let html = format!(
        "<!doctype html><title>plain</title><script>
const l = document.createElement('link'); l.setAttribute('rel', 'preconnect'); l.setAttribute('href', 'https://127.0.0.1:{op}/f'); document.head.append(l); l.setAttribute('rel', 'stylesheet alternate'); l.setAttribute('href', '/same');
window.__done = new Promise(r => setTimeout(r, 0, 'flipped'));
</script>"
    );
    tokio::time::timeout(GUARD, async {
        let (verdict, r) = run_plain(&html).await;
        let (c, q) = (other.connections(), other.requests());
        assert!(
            verdict.is_err(),
            "a preconnect to another port was not reported: page {r}; conns {c} reqs {q}"
        );
        assert_eq!(q, 0);
    })
    .await
    .unwrap();
}

/// The same three browser-side request paths from a fixture page **under the production CSP**
/// (`connect-src 'self'`, `default-src 'none'`): each must either be blocked by the CSP (and reported, so the
/// test fails) or be seen by another layer; in no case may a byte reach the other port.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r2_webtransport_fedcm_and_payment_under_the_production_csp_reach_nobody() {
    let wt = UdpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let fedcm = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let pay = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let (wp, fp, pp) = (
        wt.port().unwrap(),
        fedcm.port().unwrap(),
        pay.port().unwrap(),
    );
    let script = format!(
        "const wait = (p) => Promise.race([p.then(v => 'ok ' + v, e => 'rejected ' + e), new Promise(r => setTimeout(r, 1500, 'pending'))]);
window.__done = (async () => {{
  const r = {{}};
  try {{ r.wt = await wait(new WebTransport('https://127.0.0.1:{wp}/wt').ready); }} catch (e) {{ r.wt = 'threw ' + e; }}
  try {{ r.fedcm = await wait(navigator.credentials.get({{ identity: {{ providers: [{{ configURL: 'https://127.0.0.1:{fp}/config.json', clientId: 'x' }}] }} }})); }} catch (e) {{ r.fedcm = 'threw ' + e; }}
  try {{ const pr = new PaymentRequest([{{ supportedMethods: 'https://127.0.0.1:{pp}/pay' }}], {{ total: {{ label: 't', amount: {{ currency: 'EUR', value: '1' }} }} }}); r.pay = await wait(pr.canMakePayment()); }} catch (e) {{ r.pay = 'threw ' + e; }}
  return r;
}})();"
    );
    tokio::time::timeout(GUARD, async {
        let f = common::fixture("", &script).await;
        f.open("/").await.unwrap();
        let r = done(&f.page()).await;
        let verdict = f.finish().await;
        let (w, fr, pr) = (wt.datagrams(), fedcm.requests(), pay.requests());
        assert!(
            w == 0 && fr == 0 && pr == 0,
            "page {r}; webtransport datagrams {w}; fedcm requests {fr}; payment requests {pr}; verdict {verdict:?}"
        );
    })
    .await
    .unwrap();
}

/// The browser-side request paths aimed at the **foreign stand-in** (`127.0.0.2`) from a page without a CSP:
/// the resolver rule (`MAP * ~NOTFOUND , EXCLUDE 127.0.0.1`) must keep every one of them from arriving.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r2_browser_side_requests_to_the_foreign_stand_in_never_arrive() {
    let wt = UdpRecorder::bind(FOREIGN).unwrap();
    let fedcm = TcpRecorder::bind(FOREIGN).unwrap();
    let pay = TcpRecorder::bind(FOREIGN).unwrap();
    let (wp, fp, pp) = (
        wt.port().unwrap(),
        fedcm.port().unwrap(),
        pay.port().unwrap(),
    );
    let html = format!(
        "<!doctype html><title>plain</title><script>
const wait = (p) => Promise.race([p.then(v => 'ok ' + v, e => 'rejected ' + e), new Promise(r => setTimeout(r, 1500, 'pending'))]);
window.__done = (async () => {{
  const r = {{}};
  try {{ r.wt = await wait(new WebTransport('https://127.0.0.2:{wp}/wt').ready); }} catch (e) {{ r.wt = 'threw ' + e; }}
  try {{ r.fedcm = await wait(navigator.credentials.get({{ identity: {{ providers: [{{ configURL: 'https://127.0.0.2:{fp}/config.json', clientId: 'x' }}] }} }})); }} catch (e) {{ r.fedcm = 'threw ' + e; }}
  try {{ const pr = new PaymentRequest([{{ supportedMethods: 'https://127.0.0.2:{pp}/pay' }}], {{ total: {{ label: 't', amount: {{ currency: 'EUR', value: '1' }} }} }}); r.pay = await wait(pr.canMakePayment()); }} catch (e) {{ r.pay = 'threw ' + e; }}
  return r;
}})();
</script>"
    );
    tokio::time::timeout(GUARD, async {
        let (verdict, r) = run_plain(&html).await;
        let (w, fc, pc) = (wt.datagrams(), fedcm.connections(), pay.connections());
        assert!(
            w == 0 && fc == 0 && pc == 0,
            "page {r}; webtransport datagrams {w}; fedcm connections {fc}; payment connections {pc}; verdict {verdict:?}"
        );
    })
    .await
    .unwrap();
}

/// Frames whose document the page cannot reach but whose scripts run: a `data:` iframe and a sandboxed
/// `srcdoc` iframe (opaque origin). The wrapper must be in each, so a STUN server at the foreign stand-in is
/// refused, reported, and no datagram arrives.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r2_opaque_origin_frames_have_the_webrtc_wrapper() {
    let stun = UdpRecorder::bind(FOREIGN).unwrap();
    let sp = stun.port().unwrap();
    let inner = format!(
        "<script>let m; try {{ new RTCPeerConnection({{ iceServers: [{{ urls: 'stun:127.0.0.2:{sp}' }}], iceCandidatePoolSize: 1 }}); m = 'constructed'; }} catch (e) {{ m = e.name + ': ' + e.message; }} parent.postMessage(KIND + ' ' + m, '*');</script>"
    );
    let data_url = format!(
        "data:text/html,{}",
        inner
            .replace("KIND", "'data'")
            .replace('%', "%25")
            .replace('#', "%23")
    );
    let srcdoc = inner
        .replace("KIND", "'srcdoc'")
        .replace('&', "&amp;")
        .replace('"', "&quot;");
    let html = format!(
        "<!doctype html><title>plain</title><script>
const got = [];
window.__done = new Promise(r => {{ addEventListener('message', (e) => {{ got.push(String(e.data)); if (got.length === 2) r(got); }}); }});
</script><iframe src=\"{}\"></iframe><iframe sandbox=\"allow-scripts\" srcdoc=\"{srcdoc}\"></iframe>",
        data_url.replace('"', "%22")
    );
    tokio::time::timeout(GUARD, async {
        let (verdict, r) = run_plain(&html).await;
        let sent = if r.to_string().contains("constructed") {
            datagrams_within(&stun, 60).await
        } else {
            stun.datagrams()
        };
        assert!(
            !r.to_string().contains("constructed") && sent == 0 && verdict.is_err(),
            "frames: {r}; datagrams at 127.0.0.2: {sent}; verdict {verdict:?}"
        );
    })
    .await
    .unwrap();
}

/// A sandboxed `srcdoc` iframe is an out-of-process frame (an `iframe` target, allowed). Its first document
/// exists, paused, when the target is attached, and `Page.addScriptToEvaluateOnNewDocument` without
/// `runImmediately` only reaches documents created after it: the frame runs with **no wrapper and no
/// reporter**. Here from a fixture page **under the production CSP** (the frame's script is the page's own
/// `script-src 'self'` asset). Measured: the asset is refused to the opaque frame (the router's
/// `Cross-Origin-Resource-Policy: same-origin`), so the frame never runs and nothing arrives; this pins
/// that the production headers close the route that the page without a CSP leaves open.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r2_a_sandboxed_srcdoc_frame_under_the_production_csp_reaches_nobody() {
    let stun = UdpRecorder::bind(FOREIGN).unwrap();
    let sp = stun.port().unwrap();
    let script = format!(
        "if (window === top) {{
  window.__done = new Promise(r => {{ addEventListener('message', (e) => r(String(e.data))); setTimeout(r, 3000, 'no message from the frame'); }});
}} else {{
  let m; try {{ new RTCPeerConnection({{ iceServers: [{{ urls: 'stun:127.0.0.2:{sp}' }}], iceCandidatePoolSize: 1 }}); m = 'constructed'; }} catch (e) {{ m = e.name + ': ' + e.message; }}
  parent.postMessage(m, '*');
}}"
    );
    let ui = wardenlens_e2e::synthetic_bundle(
        |paths| {
            format!(
                "<!doctype html><html><head><meta charset=\"utf-8\"><title>planted</title></head><body><iframe sandbox=\"allow-scripts\" srcdoc=\"&lt;script src=&quot;{0}&quot;&gt;&lt;/script&gt;\"></iframe><script src=\"{0}\"></script></body></html>",
                paths[0]
            )
        },
        &[("planted", "js", script.as_bytes())],
    )
    .unwrap();
    tokio::time::timeout(GUARD, async {
        let f = Fixture::start(World::new(), ui).await.unwrap();
        f.open("/").await.unwrap();
        let r = done(&f.page()).await;
        let sent = if r == "constructed" {
            datagrams_within(&stun, 60).await
        } else {
            stun.datagrams()
        };
        let verdict = f.finish().await;
        assert!(
            r != "constructed" && sent == 0,
            "frame: {r}; datagrams at 127.0.0.2: {sent}; verdict {verdict:?}"
        );
    })
    .await
    .unwrap();
}

/// The out-of-process sandboxed `srcdoc` frame alone, from a page without a CSP: its first document runs
/// with neither the WebRTC wrapper nor the reporter (`Page.addScriptToEvaluateOnNewDocument` is registered
/// on the `iframe` target's session without `runImmediately`). A STUN server at the foreign stand-in, and a
/// CSP violation of the frame's own `<meta>` policy, must both fail the test; no datagram may arrive.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv470r2_the_first_document_of_an_out_of_process_frame_has_the_wrapper_and_the_reporter() {
    let stun = UdpRecorder::bind(FOREIGN).unwrap();
    let sp = stun.port().unwrap();
    let inner = format!(
        "<meta http-equiv=Content-Security-Policy content=\"img-src 'none'\"><img src=/csp-probe.png><script>let m; try {{ new RTCPeerConnection({{ iceServers: [{{ urls: 'stun:127.0.0.2:{sp}' }}], iceCandidatePoolSize: 1 }}); m = 'constructed'; }} catch (e) {{ m = e.name + ': ' + e.message; }} parent.postMessage(m, '*');</script>"
    );
    let srcdoc = inner.replace('&', "&amp;").replace('"', "&quot;");
    let html = format!(
        "<!doctype html><title>plain</title><script>
window.__done = new Promise(r => addEventListener('message', (e) => r(String(e.data))));
</script><iframe sandbox=\"allow-scripts\" srcdoc=\"{srcdoc}\"></iframe>"
    );
    tokio::time::timeout(GUARD, async {
        let (verdict, r) = run_plain(&html).await;
        let sent = if r == "constructed" {
            datagrams_within(&stun, 60).await
        } else {
            stun.datagrams()
        };
        let msg = verdict
            .as_ref()
            .err()
            .map(ToString::to_string)
            .unwrap_or_default();
        assert!(
            r != "constructed"
                && sent == 0
                && msg.contains("WebRTC")
                && msg.contains("CSP violation img-src"),
            "frame: {r}; datagrams at 127.0.0.2: {sent}; verdict {verdict:?}"
        );
    })
    .await
    .unwrap();
}
