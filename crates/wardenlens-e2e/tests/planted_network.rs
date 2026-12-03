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
        let browser = Browser::launch().await.unwrap();
        browser.layers().allow_origin_port(plain.port());
        browser.page().navigate(&plain.url()).await.unwrap();
        assert_eq!(done(&browser.page()).await, "closed");
        let verdict = browser.check_layers().await;
        browser.teardown().await.unwrap();
        drop(permit);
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
        let browser = Browser::launch().await.unwrap();
        browser.layers().allow_origin_port(plain.port());
        browser.page().navigate(&plain.url()).await.unwrap();
        // The other listener never answers the handshake, so the socket neither opens nor closes: the page
        // reports that it was created, which is all `webSocketCreated` needs.
        assert_eq!(done(&browser.page()).await, "created");
        let verdict = browser.check_layers().await;
        browser.teardown().await.unwrap();
        drop(permit);
        let msg = failure(verdict);
        assert!(
            msg.contains("unexpected WebSocket") && msg.contains(&url),
            "{msg}"
        );
    })
    .await
    .unwrap();
}

/// (c) A proxy environment variable: a synthetic parent environment with `http_proxy` and `https_proxy`
/// (and the upper-case spellings) pointing at a loopback listener that records everything is handed to the
/// launch (no `set_var`). The listener receives nothing, a real Chrome started with that map loads the
/// planted page, whose image from a name is refused by the CSP (an entry the test expects).
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_proxy_in_the_parent_environment_receives_nothing_and_the_page_still_loads() {
    let proxy = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let proxy_url = format!("http://127.0.0.1:{}", proxy.port().unwrap());
    let env = parent_env(&[
        ("http_proxy", &proxy_url),
        ("https_proxy", &proxy_url),
        ("HTTP_PROXY", &proxy_url),
        ("HTTPS_PROXY", &proxy_url),
        ("ALL_PROXY", &proxy_url),
    ]);
    let image = "http://foreign.test/name.png";
    let script = format!(
        "window.__done = new Promise(r => {{ const i = new Image(); i.onload = i.onerror = () => r(document.title); i.src = {image:?}; }}); document.title = 'loaded';"
    );
    tokio::time::timeout(GUARD, async {
        let world = World::new();
        let f = Fixture::start_with_env(env, world, page("", &script))
            .await
            .unwrap();
        // `img-src 'self' blob: data:` of the production CSP refuses the image before any request exists;
        // the test expects that one entry and nothing else.
        f.browser().layers().report().expect(Violation::Csp {
            directive: "img-src".to_owned(),
            blocked: image.to_owned(),
        });
        f.open("/").await.unwrap();
        assert_eq!(done(&f.page()).await, "loaded");
        let proxy_connections = proxy.connections();
        let verdict = f.finish().await;
        assert_eq!(proxy_connections, 0, "the proxy variable reached Chrome");
        assert_eq!(proxy.connections(), 0);
        verdict.unwrap();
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
