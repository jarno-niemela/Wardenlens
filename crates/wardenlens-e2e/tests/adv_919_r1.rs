//! Adversarial tests of the login page on a phone (#919, round 1), through the real bundle in a real Chrome. Loopback only,
//! no sleeps: every wait is a condition on the page.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{GUARD, click, evaluate_promise, focus, press_enter};
use serde_json::json;
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, Session, Theme, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";

/// Keeps each request of the page as the browser would build it; with `window.hold` set the answer waits for
/// `window.release(status)`.
const RECORD: &str = "(() => { const real = window.fetch; window.reqs = []; window.hold = false; window.fetch = async (...a) => { const r = new Request(...a); window.reqs.push({ method: r.method, mode: r.mode, policy: r.referrerPolicy, body: await r.clone().text() }); if (!window.hold) return real(...a); const status = await new Promise((ok) => { window.release = ok; }); return new Response('{\"error\":\"unauthorized\"}', { status, headers: { 'Content-Type': 'application/json' } }); }; return true; })()";

async fn on_login(body: impl AsyncFnOnce(&Fixture, &Session)) {
    tokio::time::timeout(GUARD, async {
        let world = World::new().with_user("viewer-1", Role::Viewer).unwrap();
        let f = Fixture::start(world, dist::load_default().unwrap())
            .await
            .unwrap();
        f.run(async |f| {
            f.open("/login").await.unwrap();
            f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
            f.set_view(360, Theme::Light).await.unwrap();
            let page = f.page();
            page.evaluate(RECORD).await.unwrap();
            body(f, &page).await;
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

async fn fill_in(page: &Session, user: &str, pass: &str) {
    page.evaluate(&format!(
        "(() => {{ document.getElementById('login-username').value = {}; document.getElementById('login-password').value = {}; return true; }})()",
        json!(user),
        json!(pass)
    ))
    .await
    .unwrap();
}

/// The `Origin` of a same-origin request by the Fetch standard, "append a request `Origin` header": for a method other than
/// GET and HEAD and a mode other than `cors`, the referrer policy `no-referrer` makes it `null`. Safari (every browser on an
/// iPhone) and Firefox do this; Chrome does not, so the other browser tests cannot see it. The server refuses `null`
/// (ADR 0009 section 4.2), so such a login fails on every address, also a configured one.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_login_request_keeps_its_origin_in_a_browser_that_follows_the_fetch_standard() {
    on_login(async |f, page| {
        fill_in(page, "viewer-1", password()).await;
        click(page, f.browser().layers(), "#login-submit").await;
        f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
        let header = evaluate_promise(
            page,
            "fetch('/login').then((r) => r.headers.get('referrer-policy') ?? '')",
        )
        .await;
        let sent = page
            .evaluate("(() => { const r = window.reqs.find((r) => r.method === 'POST' && r.body.includes('username')); return [r.mode, r.policy]; })()")
            .await
            .unwrap();
        let mode = sent[0].as_str().unwrap();
        let own = sent[1].as_str().unwrap();
        let policy = if own.is_empty() {
            header.as_str().unwrap()
        } else {
            own
        };
        assert!(
            mode == "cors" || policy != "no-referrer",
            "mode {mode:?} with referrer policy {policy:?}: the standard sends `Origin: null`, which the server refuses"
        );
    })
    .await;
}

/// The Enter key sends the form (it does not press the button that shows the password), a second Enter while the answer is
/// awaited sends nothing more, and what a password manager changes after the submit is neither sent nor kept.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn enter_sends_once_with_the_password_hidden_and_a_later_change_is_not_kept() {
    on_login(async |f, page| {
        fill_in(page, "viewer-1", "first value").await;
        click(page, f.browser().layers(), "#login-reveal").await;
        f.wait_for("document.getElementById('login-password').type === 'text'")
            .await
            .unwrap();
        page.evaluate("window.hold = true").await.unwrap();
        focus(f, "#login-password").await;
        press_enter(page).await;
        f.wait_for("typeof window.release === 'function'")
            .await
            .unwrap();
        assert_eq!(
            page.evaluate("[document.getElementById('login-password').type, document.getElementById('login-reveal').getAttribute('aria-pressed')]")
                .await
                .unwrap(),
            json!(["password", "false"])
        );
        fill_in(page, "viewer-1", "second value").await;
        press_enter(page).await;
        page.evaluate("window.release(401)").await.unwrap();
        f.wait_for("document.getElementById('login-error') !== null")
            .await
            .unwrap();
        assert_eq!(
            page.evaluate("[window.reqs.length, JSON.parse(window.reqs[0].body).password, document.getElementById('login-password').value]")
                .await
                .unwrap(),
            json!([1, "first value", ""])
        );
    })
    .await;
}
