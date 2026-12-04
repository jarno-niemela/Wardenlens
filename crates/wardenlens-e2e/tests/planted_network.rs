//! Planted tests (a), (b), (c), (d) and (e) of ADR 0011 section 3: each plants the forbidden behaviour in a
//! page served by the harness and asserts that the end-of-test check fails naming it, and that the
//! stand-in listener received nothing.
//!
//! Needs a Chrome, so every test is `#[ignore]`d and run by `scripts/gate-ui`
//! (`cargo test -p wardenlens-e2e --locked --tests -- --ignored`).

mod common;

use std::net::Ipv4Addr;

use common::{GUARD, done, failure, fixture, page, parent_env};
use wardenlens_e2e::listeners::{FOREIGN, PlainPage, TcpRecorder};
use wardenlens_e2e::{Browser, BrowserPermit, Fixture, Violation, World};

/// (a) A foreign WebSocket (`ws://127.0.0.2:<port>`) from a page under the production CSP: the CSP's
/// `connect-src 'self'` refuses it, the violation is reported through the binding, the test fails naming
/// it, and the foreign listener receives nothing.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_foreign_websocket_under_the_production_csp_fails_the_test() {
    let foreign = TcpRecorder::bind(FOREIGN).unwrap();
    let url = format!("ws://127.0.0.2:{}/", foreign.port().unwrap());
    let script = format!(
        "window.__done = new Promise(r => {{ const ws = new WebSocket({url:?}); ws.onclose = ws.onerror = () => setTimeout(r, 0, 'closed'); }});"
    );
    tokio::time::timeout(GUARD, async {
        let f = fixture("", &script).await;
        f.open("/").await.unwrap();
        assert_eq!(done(&f.page()).await, "closed");
        let msg = failure(f.finish().await);
        assert!(msg.contains("CSP violation connect-src"), "{msg}");
        assert!(msg.contains(&url), "{msg}");
        assert_eq!(
            foreign.connections(),
            0,
            "the foreign listener received a connection"
        );
    })
    .await
    .unwrap();
}

/// (a) again from a page served **without** a CSP, so that only the resolver rule and the WebSocket log
/// stand in the way: `webSocketCreated` reports the socket, the test fails naming it, and the resolver
/// rule (`MAP * ~NOTFOUND , EXCLUDE 127.0.0.1`) keeps it from reaching the foreign listener.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_foreign_websocket_from_a_page_without_a_csp_is_reported_and_never_arrives() {
    let foreign = TcpRecorder::bind(FOREIGN).unwrap();
    let url = format!("ws://127.0.0.2:{}/", foreign.port().unwrap());
    let html = format!(
        "<!doctype html><title>plain</title><script>window.__done = new Promise(r => {{ const ws = new WebSocket({url:?}); ws.onclose = ws.onerror = () => setTimeout(r, 0, 'closed'); }});</script>"
    );
    tokio::time::timeout(GUARD, async {
        let permit = BrowserPermit::acquire().await.unwrap();
        let plain = PlainPage::start(&html).await.unwrap();
        let browser = Browser::launch(permit).await.unwrap();
        browser.layers().allow_origin_port(plain.port());
        browser.page().navigate(&plain.url()).await.unwrap();
        assert_eq!(done(&browser.page()).await, "closed");
        let verdict = browser.check_layers().await;
        browser.teardown().await.unwrap();
        let msg = failure(verdict);
        assert!(
            msg.contains("unexpected WebSocket") && msg.contains(&url),
            "{msg}"
        );
        assert_eq!(
            foreign.connections(),
            0,
            "the resolver rule let the socket through"
        );
    })
    .await
    .unwrap();
}

/// (b) A WebSocket to **another loopback port** from a page under the production CSP: blocked by
/// `connect-src`, reported, the test fails, and the other listener receives nothing.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_websocket_to_another_loopback_port_under_the_production_csp_is_blocked_and_fails() {
    let other = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let url = format!("ws://127.0.0.1:{}/", other.port().unwrap());
    let script = format!(
        "window.__done = new Promise(r => {{ const ws = new WebSocket({url:?}); ws.onclose = ws.onerror = () => setTimeout(r, 0, 'closed'); }});"
    );
    tokio::time::timeout(GUARD, async {
        let f = fixture("", &script).await;
        f.open("/").await.unwrap();
        assert_eq!(done(&f.page()).await, "closed");
        let msg = failure(f.finish().await);
        assert!(
            msg.contains("CSP violation connect-src") && msg.contains(&url),
            "{msg}"
        );
        assert!(
            !msg.contains("unexpected WebSocket"),
            "the CSP stops it before a socket exists: {msg}"
        );
        assert_eq!(other.connections(), 0);
    })
    .await
    .unwrap();
}

/// (b) The same WebSocket from a page served **without** CSP by the harness's own listener: the socket is
/// created, `webSocketCreated` reports it, and the test fails. (Without the CSP nothing else stops a
/// WebSocket to another loopback port: the resolver rule does not distinguish ports, ADR 0011 section 3
/// item 1, and interception does not see `WebSockets`.)
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_websocket_to_another_loopback_port_without_a_csp_is_created_reported_and_fails() {
    let other = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let url = format!("ws://127.0.0.1:{}/", other.port().unwrap());
    let html = format!(
        "<!doctype html><title>plain</title><script>window.__done = new Promise(r => {{ const ws = new WebSocket({url:?}); setTimeout(r, 0, 'created'); }});</script>"
    );
    tokio::time::timeout(GUARD, async {
        let permit = BrowserPermit::acquire().await.unwrap();
        let plain = PlainPage::start(&html).await.unwrap();
        let browser = Browser::launch(permit).await.unwrap();
        browser.layers().allow_origin_port(plain.port());
        browser.page().navigate(&plain.url()).await.unwrap();
        // The other listener never answers the handshake, so the socket neither opens nor closes: the page
        // reports that it was created, which is all `webSocketCreated` needs.
        assert_eq!(done(&browser.page()).await, "created");
        let verdict = browser.check_layers().await;
        browser.teardown().await.unwrap();
        let msg = failure(verdict);
        assert!(
            msg.contains("unexpected WebSocket") && msg.contains(&url),
            "{msg}"
        );
    })
    .await
    .unwrap();
}

/// (c) A proxy environment variable: a synthetic parent environment with `http_proxy` and `https_proxy` (and
/// the other spellings) pointing at a loopback listener that records everything is handed to the launch (no
/// `set_var`). The page is served **without a CSP** and opens a WebSocket to a *name* (`ws://foreign.test`),
/// a request that Chrome would send to a proxy as a `CONNECT` if the variable reached it (the resolver rule
/// does not apply to a proxied name, ADR 0011 section 3 item 2). The layers report the WebSocket (the test
/// fails naming it), and the proxy receives **no byte** and no connection, checked after Chrome is gone.
///
/// Verified by hand against the mutant (the environment passed through and `--no-proxy-server` dropped): the
/// proxy then received a `CONNECT`, so this test can fail.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_proxy_in_the_parent_environment_receives_nothing_for_a_websocket_to_a_name() {
    let proxy = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let proxy_url = format!("http://127.0.0.1:{}", proxy.port().unwrap());
    let env = parent_env(&[
        ("http_proxy", &proxy_url),
        ("https_proxy", &proxy_url),
        ("HTTP_PROXY", &proxy_url),
        ("HTTPS_PROXY", &proxy_url),
        ("ALL_PROXY", &proxy_url),
        ("all_proxy", &proxy_url),
    ]);
    let url = "ws://foreign.test:9/";
    let html = format!(
        "<!doctype html><title>plain</title><script>window.__done = new Promise(r => {{ const ws = new WebSocket({url:?}); ws.onclose = ws.onerror = () => setTimeout(r, 0, 'closed'); }});</script>"
    );
    tokio::time::timeout(GUARD, async {
        let permit = BrowserPermit::acquire().await.unwrap();
        let plain = PlainPage::start(&html).await.unwrap();
        let browser = Browser::launch_with_env(permit, env).await.unwrap();
        browser.layers().allow_origin_port(plain.port());
        browser.page().navigate(&plain.url()).await.unwrap();
        // The name does not resolve (the resolver rule, no proxy): the socket fails at once. With a proxy in
        // the way it would be waiting for the proxy instead.
        assert_eq!(done(&browser.page()).await, "closed");
        let verdict = browser.check_layers().await;
        browser.teardown().await.unwrap();
        let msg = failure(verdict);
        assert!(
            msg.contains("unexpected WebSocket") && msg.contains(url),
            "{msg}"
        );
        // Chrome is gone: nothing is in flight. Not a connection, not a byte.
        assert_eq!(proxy.connections(), 0, "the proxy variable reached Chrome");
        assert_eq!(proxy.requests(), 0, "a CONNECT reached the proxy");
    })
    .await
    .unwrap();
}

/// A page served without a CSP, so that only `Fetch` stands in the way: an image from another loopback port
/// is failed by the interception layer (a `BlockedRequest`, not a CSP violation) and the other listener
/// receives no request, not even a connection.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn an_image_from_another_loopback_port_is_failed_by_interception_alone() {
    let other = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let url = format!("http://127.0.0.1:{}/x.png", other.port().unwrap());
    let html = format!(
        "<!doctype html><title>plain</title><script>window.__done = new Promise(r => {{ const i = new Image(); i.onload = i.onerror = () => r('settled'); i.src = {url:?}; }});</script>"
    );
    tokio::time::timeout(GUARD, async {
        let permit = BrowserPermit::acquire().await.unwrap();
        let plain = PlainPage::start(&html).await.unwrap();
        let browser = Browser::launch(permit).await.unwrap();
        browser.layers().allow_origin_port(plain.port());
        browser.page().navigate(&plain.url()).await.unwrap();
        assert_eq!(done(&browser.page()).await, "settled");
        let verdict = browser.check_layers().await;
        browser.teardown().await.unwrap();
        let msg = failure(verdict);
        assert!(msg.contains(&format!("blocked request {url}")), "{msg}");
        assert!(!msg.contains("CSP violation"), "no CSP here: {msg}");
        assert_eq!(
            other.requests(),
            0,
            "the image request reached the other listener"
        );
        assert_eq!(other.connections(), 0);
    })
    .await
    .unwrap();
}

/// (d) A `TZ` and `LANG` variance check: a synthetic parent environment with `TZ=Pacific/Auckland` and
/// `LANG=fi_FI.UTF-8` is handed to the launch, and in the Chrome it starts the page's `new Date()` is the
/// UTC rendering, `Intl.DateTimeFormat()` reports `UTC` and `en-US`, and `navigator.language` is `en-US`.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_tz_and_lang_in_the_parent_environment_change_nothing_in_the_page() {
    let env = parent_env(&[
        ("TZ", "Pacific/Auckland"),
        ("LANG", "fi_FI.UTF-8"),
        ("LC_ALL", "fi_FI.UTF-8"),
        ("LANGUAGE", "fi"),
    ]);
    tokio::time::timeout(GUARD, async {
        let f = Fixture::start_with_env(
            env,
            World::new(),
            page("", "window.__done = Promise.resolve(1);"),
        )
        .await
        .unwrap();
        f.open("/").await.unwrap();
        let p = f.page();
        // A fixed instant, so the expected text is a literal and not computed by the code under test.
        assert_eq!(
            p.evaluate("new Date(0).toString()").await.unwrap(),
            "Thu Jan 01 1970 00:00:00 GMT+0000 (Coordinated Universal Time)"
        );
        assert_eq!(
            p.evaluate("new Date(0).getTimezoneOffset()").await.unwrap(),
            0
        );
        assert_eq!(
            p.evaluate("Intl.DateTimeFormat().resolvedOptions().timeZone")
                .await
                .unwrap(),
            "UTC"
        );
        assert_eq!(
            p.evaluate("Intl.DateTimeFormat().resolvedOptions().locale")
                .await
                .unwrap(),
            "en-US"
        );
        assert_eq!(p.evaluate("navigator.language").await.unwrap(), "en-US");
        // `--lang=en-US` gives `en-US,en`; nothing of the parent's `fi` may be in the list.
        let languages = p.evaluate("navigator.languages.join()").await.unwrap();
        let languages = languages.as_str().unwrap();
        assert!(
            languages.starts_with("en-US") && !languages.contains("fi"),
            "{languages}"
        );
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// (e) A CSP violation before navigation: a page with an inline script (which `script-src 'self'` refuses)
/// that is then navigated away from still fails the test, naming the directive. Reporting survives the
/// navigation because the init script registers the listener at the start of every document and reports
/// through the binding, not through a variable of the document that is gone.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_csp_violation_on_a_page_that_is_then_navigated_away_from_still_fails_the_test() {
    tokio::time::timeout(GUARD, async {
        let f = fixture(
            "<script>window.inline = 'ran';</script>",
            "window.__done = Promise.resolve(1);",
        )
        .await;
        f.open("/").await.unwrap();
        assert_eq!(
            f.page()
                .evaluate("window.inline === undefined")
                .await
                .unwrap(),
            true
        );
        // Away from the page that fired the violation.
        f.page().navigate("about:blank").await.unwrap();
        let msg = failure(f.finish().await);
        assert!(msg.contains("CSP violation script-src-elem"), "{msg}");
        assert!(msg.contains("inline"), "{msg}");
    })
    .await
    .unwrap();
}

/// The other half of (e): an expected violation passes, and only that one. A test that wants to show a
/// block works registers the entry; it never turns a layer off.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn an_expected_csp_violation_passes_and_an_unexpected_second_one_does_not() {
    tokio::time::timeout(GUARD, async {
        let f = fixture(
            "<script>window.inline = 'ran';</script>",
            "window.__done = Promise.resolve(1);",
        )
        .await;
        f.browser().layers().report().expect(Violation::Csp {
            directive: "script-src-elem".to_owned(),
            blocked: "inline".to_owned(),
        });
        f.open("/").await.unwrap();
        f.page().navigate("about:blank").await.unwrap();
        f.finish().await.unwrap();

        let f = fixture(
            "<script>window.inline = 'ran';</script>",
            "window.__done = Promise.resolve(1);",
        )
        .await;
        f.browser().layers().report().expect(Violation::Csp {
            directive: "script-src-elem".to_owned(),
            blocked: "inline".to_owned(),
        });
        f.open("/").await.unwrap();
        // A second violation of the same kind is one nobody expected.
        f.open("/").await.unwrap();
        let msg = failure(f.finish().await);
        assert!(msg.contains("script-src-elem"), "{msg}");
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn speculative_links_in_markup_fail_the_test_and_reach_nobody() {
    common::assert_speculative_links_fail_and_reach_nobody(true).await;
}

#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn speculative_links_made_by_script_fail_the_test_and_reach_nobody() {
    common::assert_speculative_links_fail_and_reach_nobody(false).await;
}

/// A link to the page's own origin is not speculative network to anywhere else: no entry.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_speculative_link_to_the_pages_own_origin_is_not_reported() {
    tokio::time::timeout(GUARD, async {
        let f = fixture(
            "<link rel=\"preload\" href=\"/assets/none.js\" as=\"script\"><link rel=\"preconnect\" href=\"/\">",
            "window.__done = Promise.resolve(1);",
        )
        .await;
        // The preloaded file does not exist (404 from the router): a request to the test origin, allowed.
        f.open("/").await.unwrap();
        done(&f.page()).await;
        assert_eq!(f.browser().layers().report().entries(), []);
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_keepalive_fetch_on_visibilitychange_is_never_made_because_the_browser_is_killed() {
    common::assert_unload_requests_are_never_made(
        "document.addEventListener('visibilitychange', () => { fetch('URL', { keepalive: true, mode: 'no-cors' }); });",
        "vis",
    )
    .await;
}

#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_keepalive_fetch_and_a_beacon_on_pagehide_are_never_made_because_the_browser_is_killed() {
    common::assert_unload_requests_are_never_made(
        "addEventListener('pagehide', () => { fetch('URL', { keepalive: true, mode: 'no-cors' }); });",
        "hide",
    )
    .await;
    common::assert_unload_requests_are_never_made(
        "addEventListener('pagehide', () => { navigator.sendBeacon('URL', 'x'); });",
        "beacon",
    )
    .await;
}

#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_beforeunload_handler_never_runs_because_the_browser_is_killed() {
    common::assert_unload_requests_are_never_made_with(
        "addEventListener('beforeunload', (e) => { e.preventDefault(); e.returnValue = 'x'; }); addEventListener('pagehide', () => { fetch('URL', { keepalive: true, mode: 'no-cors' }); });",
        "dlg",
        true,
    )
    .await;
}

/// The link reporter reads nodes and strings through intrinsics captured at document start: a page that
/// redefines `Element.prototype.localName`, `Node.prototype.nodeType` or `String.prototype.toLowerCase`
/// (and `Array.prototype` iteration) before it adds a foreign preconnect is still reported. Mutants that
/// read `el.localName` or call `.toLowerCase()` through the page's objects survive without this.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_page_that_replaces_the_properties_the_link_reporter_reads_is_still_reported() {
    for (name, patch) in [
        (
            "localName",
            "Object.defineProperty(Element.prototype, 'localName', { get() { return 'div'; }, configurable: true });",
        ),
        (
            "nodeType",
            "Object.defineProperty(Node.prototype, 'nodeType', { get() { return 3; }, configurable: true });",
        ),
        (
            "toLowerCase",
            "String.prototype.toLowerCase = function () { return 'stylesheet'; };",
        ),
        (
            "getAttribute",
            "Element.prototype.getAttribute = function () { return null; };",
        ),
    ] {
        let other = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
        let op = other.port().unwrap();
        let html = format!(
            "<!doctype html><title>plain</title><script>{patch}\nconst l = document.createElement('link'); l.setAttributeNS(null, 'rel', 'preconnect'); l.setAttributeNS(null, 'href', 'https://127.0.0.1:{op}/p'); document.head.append(l); window.__done = new Promise(r => setTimeout(r, 0, 'ok'));</script>"
        );
        tokio::time::timeout(GUARD, async {
            let permit = BrowserPermit::acquire().await.unwrap();
            let plain = PlainPage::start(&html).await.unwrap();
            let browser = Browser::launch(permit).await.unwrap();
            browser.layers().allow_origin_port(plain.port());
            browser.page().navigate(&plain.url()).await.unwrap();
            assert_eq!(done(&browser.page()).await, "ok", "{name}");
            let verdict = browser.check_layers().await;
            browser.teardown().await.unwrap();
            let msg = failure(verdict);
            assert!(
                msg.contains("speculative link rel=preconnect"),
                "{name}: {msg}"
            );
            assert_eq!(other.requests(), 0, "{name}");
        })
        .await
        .unwrap();
    }
}

/// An accessor on `Array.prototype` indexes 0 to 3 (a setter that swallows assignments, a getter that
/// answers for them) must not blind the link reporter's replay of a mutation batch: a preconnect inserted
/// and switched to `rel=author` in the same task is still reported.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn an_array_prototype_accessor_cannot_blind_the_link_reporters_replay() {
    let other = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let op = other.port().unwrap();
    let html = format!(
        "<!doctype html><title>plain</title><script>
for (let i = 0; i < 4; i++) {{ Object.defineProperty(Array.prototype, i, {{ configurable: true, set(v) {{}}, get() {{ return undefined; }} }}); }}
const l = document.createElement('link'); l.setAttribute('rel', 'preconnect'); l.setAttribute('href', 'https://127.0.0.1:{op}/s7'); document.head.append(l); l.setAttribute('rel', 'author');
window.__done = new Promise(r => setTimeout(r, 0, 'ok'));
</script>"
    );
    tokio::time::timeout(GUARD, async {
        let permit = BrowserPermit::acquire().await.unwrap();
        let plain = PlainPage::start(&html).await.unwrap();
        let browser = Browser::launch(permit).await.unwrap();
        browser.layers().allow_origin_port(plain.port());
        browser.page().navigate(&plain.url()).await.unwrap();
        assert_eq!(done(&browser.page()).await, "ok");
        let verdict = browser.check_layers().await;
        browser.teardown().await.unwrap();
        let msg = failure(verdict);
        assert!(
            msg.contains(&format!(
                "speculative link rel=preconnect to https://127.0.0.1:{op}/s7"
            )),
            "{msg}"
        );
        assert_eq!(other.requests(), 0);
    })
    .await
    .unwrap();
}

/// A page that defines `Object.prototype.get` and `set` (so that an object literal passed to
/// `defineProperty` is an invalid descriptor and throws) must not stop the reporter or the WebRTC wrapper:
/// a foreign preconnect is still reported and a foreign STUN configuration is still refused (the reviewer's
/// round 4 probe; every descriptor is null-prototyped).
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_page_that_poisons_object_prototype_get_cannot_stop_the_reporter_or_the_wrapper() {
    let other = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let op = other.port().unwrap();
    let html = format!(
        "<!doctype html><title>plain</title><script>
for (const k of ['get', 'set']) {{ Object.prototype[k] = () => 1; }}
const l = document.createElement('link'); l.rel = 'preconnect'; l.href = 'https://127.0.0.1:{op}/poison'; document.head.append(l);
let m; try {{ new RTCPeerConnection({{ iceServers: [{{ urls: 'stun:127.0.0.2:3478' }}] }}); m = 'constructed'; }} catch (e) {{ m = e.name + ': ' + e.message; }}
window.__done = new Promise(r => setTimeout(r, 0, m));
</script>"
    );
    tokio::time::timeout(GUARD, async {
        let permit = BrowserPermit::acquire().await.unwrap();
        let plain = PlainPage::start(&html).await.unwrap();
        let browser = Browser::launch(permit).await.unwrap();
        browser.layers().allow_origin_port(plain.port());
        browser.page().navigate(&plain.url()).await.unwrap();
        let m = done(&browser.page()).await;
        let verdict = browser.check_layers().await;
        browser.teardown().await.unwrap();
        let msg = failure(verdict);
        assert!(
            m.as_str().unwrap().starts_with("TypeError: wl: ice"),
            "the wrapper was disabled: {m}"
        );
        assert!(
            msg.contains(&format!(
                "speculative link rel=preconnect to https://127.0.0.1:{op}/poison"
            )),
            "{msg}"
        );
        assert!(!msg.contains("report-failed"), "{msg}");
        assert_eq!(other.requests(), 0);
    })
    .await
    .unwrap();
}
