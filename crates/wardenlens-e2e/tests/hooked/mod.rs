//! Helpers of the browser tests of the own password (#881) and of the users (#880): a page whose requests are recorded and,
//! where a test says so, answered in place of the server, held, or answered wrongly after the server did its work.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

use serde_json::{Value, json};
use wardenlens_e2e::{Fixture, World, dist, password};

use crate::common::{GUARD, click};

pub(crate) const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";

/// Runs in every new document, before the page. `wl.sent` is every request; `wl.rules` are looked at in order for the method
/// and the path. A rule has a `mode`: `answer` (the server never sees it), `after` (the server does it, and the page gets
/// the rule's answer), `lost` (the server does it, and the page gets a network failure) or `hold` (sent when
/// `wl.release()` is called; with a status, the page gets the rule's answer then and the server never sees it; a request that the page gives up is not held any more). `times` says how often it counts. Copies are recorded in `wl.copied`.
/// `wl.stopped` are lengths of timers, in milliseconds, that do not run by themselves: `wl.expire(ms)` ends those of one length.
const HOOK: &str = r"(() => {
    const real = window.fetch.bind(window);
    const wl = window.wl = { sent: [], rules: [], held: [], copied: [], stopped: [], timers: [] };
    const timer = window.setTimeout.bind(window);
    window.setTimeout = (go, ms, ...rest) => wl.stopped.includes(ms) ? wl.timers.push({ go, ms }) : timer(go, ms, ...rest);
    wl.expire = (ms) => { const due = wl.timers.filter((t) => t.ms === ms); wl.timers = wl.timers.filter((t) => t.ms !== ms); due.forEach((t) => t.go()); return due.length; };
    wl.release = () => wl.held.splice(0).forEach((go) => go());
    window.fetch = async (url, init) => {
        const asked = new Request(url, init);
        const path = new URL(asked.url).pathname;
        const fresh = asked.headers.get('X-Wardenlens-Fresh');
        wl.sent.push({ method: asked.method, path, body: await asked.clone().text(), fresh: !!fresh });
        const rule = wl.rules.find((r) => r.times > 0 && r.method === asked.method && r.path === path);
        if (!rule) return real(url, init);
        rule.times -= 1;
        if (rule.mode === 'hold') {
            await new Promise((go, fail) => {
                wl.held.push(go);
                asked.signal.addEventListener('abort', () => { wl.held = wl.held.filter((h) => h !== go); fail(asked.signal.reason); });
            });
            if (!rule.status) return real(url, init);
        } else if (rule.mode !== 'answer') await (await real(url, init)).text();
        if (rule.mode === 'lost') throw new TypeError('Failed to fetch');
        const headers = { 'Content-Type': 'application/json' };
        if (rule.retry) headers['Retry-After'] = rule.retry;
        return new Response(rule.body, { status: rule.status, headers });
    };
})()";

pub(crate) async fn start(world: World) -> Fixture {
    let f = Fixture::start(world, dist::load_default().unwrap())
        .await
        .unwrap();
    let source = json!({ "source": HOOK });
    f.page()
        .send("Page.addScriptToEvaluateOnNewDocument", source)
        .await
        .unwrap();
    // Without it a page in the background fires no focus events.
    let on = json!({ "enabled": true });
    f.page()
        .send("Emulation.setFocusEmulationEnabled", on)
        .await
        .unwrap();
    f
}

/// Runs `body` with a time limit on a page with the hook.
pub(crate) async fn with(world: World, body: impl AsyncFnOnce(&Fixture)) {
    tokio::time::timeout(GUARD, async {
        start(world).await.run(body).await.unwrap();
    })
    .await
    .expect("the test hung");
}

pub(crate) async fn eval(f: &Fixture, script: &str) -> Value {
    f.page().evaluate(script).await.unwrap()
}

pub(crate) async fn ready(f: &Fixture, route: &str) {
    f.wait_for(&format!("{READY} === '{route}'")).await.unwrap();
}

/// Scrolls to the element and clicks it.
pub(crate) async fn tap(f: &Fixture, selector: &str) {
    let selector_text = json!(selector);
    f.wait_for(&format!("!!document.querySelector({selector_text})"))
        .await
        .unwrap();
    eval(f, &format!("(() => {{ document.querySelector({selector_text}).scrollIntoView({{ block: 'center' }}); return true; }})()")).await;
    click(&f.page(), f.browser().layers(), selector).await;
}

/// Sets a field as a password manager does: the value, and no event.
pub(crate) async fn fill(f: &Fixture, id: &str, value: &str) {
    eval(
        f,
        &format!(
            "(() => {{ document.getElementById('{id}').value = {}; return true; }})()",
            json!(value)
        ),
    )
    .await;
}

/// Logs in through the form, which gives the page the token of a check.
pub(crate) async fn log_in(f: &Fixture, name: &str, secret: &str) {
    fill(f, "login-username", name).await;
    fill(f, "login-password", secret).await;
    tap(f, "#login-submit").await;
}

/// Opens `path`, is sent to the login, logs in and is back at `path`.
pub(crate) async fn log_in_at(f: &Fixture, path: &str, name: &str, then: &str) {
    f.open(path).await.unwrap();
    ready(f, "login").await;
    log_in(f, name, password()).await;
    ready(f, then).await;
}

pub(crate) fn rule(mode: &str, method: &str, path: &str, status: u16, body: &Value) -> Value {
    json!({ "mode": mode, "method": method, "path": path, "status": status, "body": body.to_string(), "times": 1 })
}

pub(crate) async fn add_rule(f: &Fixture, rule: &Value) {
    eval(f, &format!("wl.rules.push({rule})")).await;
}

/// The time limit of a request of the pages, and the wait before the list is read once more, in milliseconds.
pub(crate) const LIMIT: i32 = 35_000;
pub(crate) const LIST_AGAIN: i32 = 6_000;

/// From now on the two times above pass only when the test says so.
pub(crate) async fn stop_clock(f: &Fixture) {
    eval(f, &format!("wl.stopped.push({LIMIT}, {LIST_AGAIN})")).await;
}

/// The time `ms` is over for everything that waits for it; there has to be something.
pub(crate) async fn expire(f: &Fixture, ms: i32) {
    f.wait_for(&format!("wl.timers.some((t) => t.ms === {ms})"))
        .await
        .unwrap();
    eval(f, &format!("wl.expire({ms})")).await;
}

/// A request is held, and its time limit passes.
pub(crate) async fn give_up_held(f: &Fixture) {
    f.wait_for("wl.held.length === 1").await.unwrap();
    expire(f, LIMIT).await;
}

/// The requests of `method` to `path` so far: the body and whether the token of a check was sent.
pub(crate) async fn sent(f: &Fixture, method: &str, path: &str) -> Vec<(Value, bool)> {
    let all = eval(f, &format!("wl.sent.filter((s) => s.method === '{method}' && s.path === '{path}').map((s) => [s.body, s.fresh])")).await;
    let read = |s: &Value| {
        let body = s[0].as_str().unwrap();
        let body = serde_json::from_str(body).unwrap_or(Value::Null);
        (body, s[1] == json!(true))
    };
    all.as_array().unwrap().iter().map(read).collect()
}

pub(crate) async fn text(f: &Fixture, selector: &str) -> String {
    let found = eval(
        f,
        &format!(
            "document.querySelector({})?.innerText ?? ''",
            json!(selector)
        ),
    )
    .await;
    found.as_str().unwrap().to_owned()
}

/// Where the page is.
pub(crate) async fn location(f: &Fixture) -> String {
    let found = eval(f, "location.pathname + location.search").await;
    found.as_str().unwrap().to_owned()
}

/// Everything a page could keep something in, but its memory: the document with the values of its fields, the address with the
/// history, both storages and the names of the databases and caches.
pub(crate) async fn kept(f: &Fixture) -> String {
    let script = "(async () => { const fields = [...document.querySelectorAll('input')].map((i) => i.value); return [document.documentElement.outerHTML, ...fields, location.href, JSON.stringify(history.state), JSON.stringify({ ...localStorage }), JSON.stringify({ ...sessionStorage }), document.cookie, JSON.stringify(await indexedDB.databases()), JSON.stringify(await caches.keys())].join(' | '); })()";
    let found = f.page().evaluate_awaited(script).await.unwrap();
    found.as_str().unwrap().to_owned()
}

/// Logs in as `name` with `secret` without touching the cookie of the page; the status of the answer.
pub(crate) async fn log_in_apart(f: &Fixture, name: &str, secret: &str) -> Value {
    let body = json!({ "username": name, "password": secret }).to_string();
    f.page()
        .evaluate_awaited(&format!(
            "fetch('/api/v1/session', {{ method: 'POST', credentials: 'omit', headers: {{ 'Content-Type': 'application/json' }}, body: {} }}).then((r) => r.text().then(() => r.status))",
            json!(body)
        ))
        .await
        .unwrap()
}

/// What is too small to touch or sticks out of the window, among the visible links, buttons and fields of `scope`; and
/// whether the page overflows sideways.
pub(crate) const LAYOUT: &str = "((scope) => { const w = innerWidth; const bad = []; for (const e of document.querySelectorAll(`${scope} :is(a, button, input, label:has(input))`)) { if (e.closest('label:has(input)') && e.tagName === 'INPUT') continue; const r = e.getBoundingClientRect(); if (r.height < 43.5 || r.left < -0.5 || r.right > w + 0.5) bad.push(`${e.id || e.textContent} ${r.height} ${r.left}..${r.right}`); } return [bad, document.documentElement.scrollWidth > w]; })";

pub(crate) async fn assert_layout(f: &Fixture, scope: &str) {
    let found = eval(f, &format!("{LAYOUT}('{scope}')")).await;
    assert_eq!(found, json!([[], false]), "{scope}");
}
