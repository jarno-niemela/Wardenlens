//! The permanent CSP probe of ADR 0010 M1 (ADR 0011 section 4): a page served by the real router with the
//! exact production header set loads a module script, a hand-assembled 8-byte WebAssembly module, a
//! stylesheet and the other probes of the table, and the harness counts the `securitypolicyviolation`
//! events: **exactly the four the probe provokes on purpose, none else**. A change of the header set that
//! admits or refuses anything else fails here, against a real browser.
//!
//! Needs a Chrome, so every test is `#[ignore]`d and run by `scripts/gate-ui`.
//!
//! Deviation from M1, stated: the real router has no WebSocket route, so the same-origin `ws:` probe shows
//! that the CSP does **not** refuse a WebSocket to the page's own origin (no violation, and
//! `webSocketCreated` names the test origin, which the layer allows); the handshake itself ends in an
//! error (`404`), where M1's hand-written server completed it.

#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "integration-test helpers outside #[test] fns; clippy.toml in-tests allowances do not reach them"
)]

mod common;

use std::net::Ipv4Addr;

use common::GUARD;
use serde_json::json;
use wardenlens_e2e::listeners::TcpRecorder;
use wardenlens_e2e::{Fixture, Violation, World, synthetic_bundle};

/// The hand-assembled empty WebAssembly module of M1: `\0asm` and version 1.
const WASM: &[u8] = b"\0asm\x01\0\0\0";
/// A 1x1 transparent PNG, base64, decoded by the page for the `blob:` image probe.
const PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

const CSS: &str = "#styled { color: rgb(1, 2, 3); }";

/// The probe's module script. `OTHER` is the URL of a listener on another loopback port.
fn probe_js(other: &str) -> String {
    format!(
        "
const r = {{}};
const wasmUrl = document.querySelector('meta[name=wasm]').content;
r.inlineRan = window.inlineRan === true;
r.wasmInstantiate = await fetch(wasmUrl).then(x => x.arrayBuffer()).then(b => WebAssembly.instantiate(b)).then(() => 'ok', e => e.name);
r.wasmStreaming = await WebAssembly.instantiateStreaming(fetch(wasmUrl)).then(() => 'ok', e => e.name);
r.newFunction = (() => {{ try {{ new Function('return 1'); return 'ran'; }} catch (e) {{ return e.name; }} }})();
r.crossOriginFetch = await fetch({other:?}).then(() => 'ok', e => e.name);
r.sameOriginFetch = await fetch('/api/v1/session').then(x => x.status, e => e.name);
r.sameOriginWebSocket = await new Promise(res => {{
  const ws = new WebSocket('ws://' + location.host + '/probe-ws');
  ws.onopen = () => res('open'); ws.onerror = () => res('error'); ws.onclose = () => res('closed');
}});
r.mediaSource = await new Promise(res => {{
  const ms = new MediaSource();
  ms.addEventListener('sourceopen', () => res('sourceopen'));
  const v = document.createElement('video');
  v.src = URL.createObjectURL(ms);
  setTimeout(() => res('timeout'), 10000);
}});
r.blobImage = await new Promise(res => {{
  const img = new Image();
  img.onload = () => res('loaded'); img.onerror = () => res('error');
  img.src = URL.createObjectURL(new Blob([Uint8Array.from(atob({PNG_BASE64:?}), c => c.charCodeAt(0))], {{ type: 'image/png' }}));
}});
const el = document.querySelector('#styled');
const plain = document.querySelector('#plain');
plain.setAttribute('style', 'color: red');
r.setAttributeStyle = getComputedStyle(plain).color === 'rgb(255, 0, 0)' ? 'applied' : 'ignored';
plain.style.color = 'rgb(4, 5, 6)';
r.styleProperty = getComputedStyle(plain).color;
plain.style.cssText = 'color: rgb(7, 8, 9)';
r.cssText = getComputedStyle(plain).color;
plain.style.setProperty('color', 'rgb(10, 11, 12)');
r.setProperty = getComputedStyle(plain).color;
r.linkedStylesheet = getComputedStyle(el).color;
window.__done = r;
window.__ready = true;
"
    )
}

fn probe_page(other: &str) -> wardenlens_api::UiAssets {
    let js = probe_js(other);
    synthetic_bundle(
        |paths| {
            format!(
                "<!doctype html><html><head><meta charset=\"utf-8\"><title>csp probe</title><meta name=\"wasm\" content=\"{}\"><link rel=\"stylesheet\" href=\"{}\"></head><body><div id=\"styled\">a</div><div id=\"plain\">b</div><script>window.inlineRan = true;</script><script type=\"module\" src=\"{}\"></script></body></html>",
                paths[1], paths[2], paths[0]
            )
        },
        &[
            ("probe", "js", js.as_bytes()),
            ("probe", "wasm", WASM),
            ("probe", "css", CSS.as_bytes()),
        ],
    )
    .unwrap()
}

/// Waits for the module script to finish: `window.__ready` is set by its last statement.
async fn ready(f: &Fixture) -> serde_json::Value {
    common::evaluate_promise(
        &f.page(),
        "new Promise(res => { const t = () => window.__ready ? res(window.__done) : setTimeout(t, 5); t(); })",
    )
    .await
}

/// The probe table of ADR 0010 M1, through the real router with the production header set.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn the_production_header_set_admits_and_blocks_what_adr_0010_m1_measured() {
    let other = TcpRecorder::bind(Ipv4Addr::LOCALHOST).unwrap();
    let other_url = format!("http://127.0.0.1:{}/", other.port().unwrap());
    tokio::time::timeout(GUARD, async {
        let world = World::new();
        let f = Fixture::start(world, probe_page(&other_url)).await.unwrap();
        let report = f.browser().layers().report();
        // The four violations the probe provokes on purpose; any other one fails the test.
        for (directive, blocked) in [
            ("script-src-elem", "inline"),
            ("script-src", "eval"),
            ("connect-src", other_url.as_str()),
            ("style-src-attr", "inline"),
        ] {
            report.expect(Violation::Csp {
                directive: directive.to_owned(),
                blocked: blocked.to_owned(),
            });
        }
        f.open("/").await.unwrap();
        let r = ready(&f).await;
        // M1's table, one row per probe.
        assert_eq!(r["inlineRan"], false, "the inline <script> must not run: {r}");
        assert_eq!(r["wasmInstantiate"], "ok", "{r}");
        assert_eq!(r["wasmStreaming"], "ok", "{r}");
        assert_eq!(r["newFunction"], "EvalError", "{r}");
        assert_eq!(r["crossOriginFetch"], "TypeError", "{r}");
        assert_eq!(r["sameOriginFetch"], 401, "the same origin is admitted (the route answers 401 to no session): {r}");
        assert_eq!(r["sameOriginWebSocket"], "error", "admitted by the CSP, refused by the router (404): {r}");
        assert_eq!(r["mediaSource"], "sourceopen", "{r}");
        assert_eq!(r["blobImage"], "loaded", "{r}");
        assert_eq!(r["setAttributeStyle"], "ignored", "setAttribute(\"style\") is blocked and ignored: {r}");
        assert_eq!(r["styleProperty"], "rgb(4, 5, 6)", "el.style.color applies: {r}");
        assert_eq!(r["cssText"], "rgb(7, 8, 9)", "el.style.cssText applies: {r}");
        assert_eq!(r["setProperty"], "rgb(10, 11, 12)", "el.style.setProperty applies: {r}");
        assert_eq!(r["linkedStylesheet"], "rgb(1, 2, 3)", "a linked stylesheet applies: {r}");
        // The router sent the header set of ADR 0010 section 5 on the page's own responses.
        let headers = common::evaluate_promise(
            &f.page(),
            "fetch('/').then(x => ({ csp: x.headers.get('content-security-policy'), nosniff: x.headers.get('x-content-type-options'), referrer: x.headers.get('referrer-policy'), coop: x.headers.get('cross-origin-opener-policy') }))",
        )
        .await;
        let csp = headers["csp"].as_str().unwrap();
        for directive in [
            "default-src 'none'",
            "script-src 'self' 'wasm-unsafe-eval'",
            "style-src 'self'",
            "img-src 'self' blob: data:",
            "media-src blob:",
            "connect-src 'self'",
            "frame-ancestors 'none'",
        ] {
            assert!(csp.contains(directive), "{directive} is missing from {csp}");
        }
        assert!(!csp.contains("unsafe-inline"), "{csp}");
        assert_eq!(headers["nosniff"], "nosniff");
        assert_eq!(headers["coop"], "same-origin");
        assert!(headers["referrer"].is_string(), "{headers}");
        // Exactly the expected four, none other, and the blocked cross-origin fetch never left the page.
        f.finish().await.unwrap();
        assert_eq!(other.connections(), 0, "the CSP must stop the fetch before any connection");
    })
    .await
    .unwrap();
}

/// Zero `securitypolicyviolation` events: a page that does only what the UI rules allow (a module script, a
/// wasm module, a linked stylesheet, CSSOM styling, a blob image, a same-origin fetch) is a test that
/// passes with no expectation registered, and `check_layers` finds an empty log.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_page_that_follows_the_ui_rules_fires_no_securitypolicyviolation_event() {
    let js = "
const r = {};
const wasmUrl = document.querySelector('meta[name=wasm]').content;
r.wasm = await fetch(wasmUrl).then(x => x.arrayBuffer()).then(b => WebAssembly.instantiate(b)).then(() => 'ok', e => e.name);
r.fetch = await fetch('/api/v1/session').then(x => x.status);
document.querySelector('#plain').style.setProperty('color', 'rgb(4, 5, 6)');
r.color = getComputedStyle(document.querySelector('#plain')).color;
window.__done = r;
window.__ready = true;
";
    let ui = synthetic_bundle(
        |paths| {
            format!(
                "<!doctype html><html><head><meta charset=\"utf-8\"><title>clean</title><meta name=\"wasm\" content=\"{}\"></head><body><div id=\"plain\">b</div><script type=\"module\" src=\"{}\"></script></body></html>",
                paths[1], paths[0]
            )
        },
        &[("clean", "js", js.as_bytes()), ("clean", "wasm", WASM)],
    )
    .unwrap();
    tokio::time::timeout(GUARD, async {
        let f = Fixture::start(World::new(), ui).await.unwrap();
        f.open("/").await.unwrap();
        let r = ready(&f).await;
        assert_eq!(
            r,
            json!({"wasm": "ok", "fetch": 401, "color": "rgb(4, 5, 6)"})
        );
        assert_eq!(f.browser().layers().report().entries(), []);
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}
