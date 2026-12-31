//! The login page on a phone (task #919), through the real bundle in a real Chrome: filled-in fields without events, a
//! refused address, white space at the ends, and the button that shows the password. Loopback only, an ephemeral port,
//! no sleeps: every wait is a condition on the page.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{GUARD, click, focus, press};
use serde_json::{Value, json};
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, Session, Theme, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const REFUSED: &str = "Sign-in failed. Check the username and password and try again.";
const EDGE: &str = "Sign-in failed. Check the username and password and try again. The password you entered begins or ends with a space or a line break.";
const ADDRESS: &str = "The server did not accept this address or this browser. Open Wardenlens at one of the addresses configured for it, or try another browser.";
const WIDTHS: [u32; 2] = [360, 1280];

/// Keeps the body of every request the page sends in `window.sent`; with `window.answer` set (`[status, body]`) the
/// request is answered with it and never leaves the page.
const RECORD: &str = "(() => { const real = window.fetch; window.sent = []; window.answer = null; window.fetch = async (...a) => { window.sent.push(await new Request(...a).clone().text()); return window.answer ? new Response(window.answer[1], { status: window.answer[0], headers: { 'Content-Type': 'application/json' } }) : real(...a); }; return true; })()";

/// What the page shows of the password field and its button, and where the focus is.
const REVEAL: &str = "(() => { const p = document.getElementById('login-password'), b = document.getElementById('login-reveal'); return [p.type, b.getAttribute('aria-pressed'), document.activeElement.id, p.selectionStart, p.selectionEnd, p.value]; })()";

/// Runs `body` on the signed-out login page.
async fn on_login(body: impl AsyncFnOnce(&Fixture, &Session)) {
    tokio::time::timeout(GUARD, async {
        let world = World::new().with_user("viewer-1", Role::Viewer).unwrap();
        let f = Fixture::start(world, dist::load_default().unwrap())
            .await
            .unwrap();
        f.run(async |f| {
            f.open("/login").await.unwrap();
            f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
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

/// Sets both fields as a password manager on a phone can: the values, and no event at all.
async fn fill_in(page: &Session, user: &str, pass: &str) {
    page.evaluate(&format!(
        "(() => {{ document.getElementById('login-username').value = {}; document.getElementById('login-password').value = {}; return true; }})()",
        json!(user),
        json!(pass)
    ))
    .await
    .unwrap();
}

/// Submits and waits for the answer: the fields' values are then `[name, '']`, the text is returned.
async fn refused_text(f: &Fixture, page: &Session) -> Value {
    click(page, f.browser().layers(), "#login-submit").await;
    f.wait_for("document.getElementById('login-error') !== null && document.getElementById('login-password').value === ''")
        .await
        .unwrap();
    page.evaluate("document.getElementById('login-error').textContent")
        .await
        .unwrap()
}

/// The last body the page sent.
async fn sent(page: &Session) -> Value {
    let text = page.evaluate("window.sent.at(-1)").await.unwrap();
    serde_json::from_str(text.as_str().unwrap()).unwrap()
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn fields_filled_in_without_an_event_log_in_and_the_name_is_trimmed() {
    for width in WIDTHS {
        on_login(async |f, page| {
            f.set_view(width, Theme::Light).await.unwrap();
            // A wrong try first: what the page read then is not what it sends next.
            fill_in(page, "viewer-1", "an older password").await;
            assert_eq!(refused_text(f, page).await, json!(REFUSED), "{width}");
            fill_in(page, "  viewer-1 ", password()).await;
            click(page, f.browser().layers(), "#login-submit").await;
            f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
            let bodies = page
                .evaluate("window.sent.filter((b) => b.includes('username'))")
                .await
                .unwrap();
            let last: Value = serde_json::from_str(bodies[1].as_str().unwrap()).unwrap();
            assert_eq!(
                last,
                json!({ "username": "viewer-1", "password": password() }),
                "{width}"
            );
        })
        .await;
    }
}

/// The two codes of a refused address, and a `403` that is not one of them. The space at the end of the password is not
/// named for a refused address: the password was not looked at.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_refused_address_is_named_and_does_not_blame_the_password() {
    on_login(async |f, page| {
        for (body, want) in [
            (r#"{"error":"origin_not_allowed"}"#, ADDRESS),
            (r#"{"error":"insecure_transport"}"#, ADDRESS),
            (r#"{"error":"something_else"}"#, EDGE),
            ("<html>blocked by a proxy</html>", EDGE),
        ] {
            page.evaluate(&format!("window.answer = [403, {}]", json!(body)))
                .await
                .unwrap();
            fill_in(page, "viewer-1", "pasted ").await;
            assert_eq!(refused_text(f, page).await, json!(want), "{body}");
        }
        for width in WIDTHS {
            f.set_view(width, Theme::Light).await.unwrap();
            assert_eq!(
                page.evaluate("document.documentElement.scrollWidth <= innerWidth")
                    .await
                    .unwrap(),
                json!(true),
                "the long text fits at {width}"
            );
        }
    })
    .await;
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_space_at_an_end_of_the_password_is_sent_and_named_when_the_login_is_refused() {
    on_login(async |f, page| {
        for (pass, want) in [
            (format!("{} ", password()), EDGE),
            (format!(" {}", password()), EDGE),
            ("not the password".to_owned(), REFUSED),
        ] {
            fill_in(page, "viewer-1", &pass).await;
            assert_eq!(refused_text(f, page).await, json!(want), "{pass:?}");
            assert_eq!(
                sent(page).await,
                json!({ "username": "viewer-1", "password": pass })
            );
        }
    })
    .await;
}

/// A click, a tap and the keyboard each show and hide the password. The focus and the caret stay in the field for a click
/// and a tap; with the keyboard the focus stays on the button. Nothing is sent, and sending hides the password.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_button_shows_and_hides_the_password_and_sending_hides_it() {
    for width in WIDTHS {
        on_login(async |f, page| {
            f.set_view(width, Theme::Light).await.unwrap();
            let layers = f.browser().layers();
            assert_eq!(
                page.evaluate("(() => { const b = document.getElementById('login-reveal'), r = b.getBoundingClientRect(); return [b.type, b.textContent.trim(), b.getAttribute('aria-label'), b.getAttribute('aria-controls'), r.width >= 44 && r.height >= 44]; })()")
                    .await
                    .unwrap(),
                json!(["button", "Show password", null, "login-password", true]),
                "{width}"
            );
            fill_in(page, "viewer-1", "secret words").await;
            focus(f, "#login-password").await;
            page.evaluate("document.getElementById('login-password').setSelectionRange(3, 5)")
                .await
                .unwrap();
            let state = |kind: &str, pressed: &str, active: &str| json!([kind, pressed, active, 3, 5, "secret words"]);
            let hidden = state("password", "false", "login-password");
            let shown = state("text", "true", "login-password");
            assert_eq!(page.evaluate(REVEAL).await.unwrap(), hidden, "{width}");

            click(page, layers, "#login-reveal").await;
            assert_eq!(page.evaluate(REVEAL).await.unwrap(), shown, "{width}: a click");
            click(page, layers, "#login-reveal").await;
            assert_eq!(page.evaluate(REVEAL).await.unwrap(), hidden, "{width}: a click again");

            page.send("Emulation.setTouchEmulationEnabled", json!({ "enabled": true, "maxTouchPoints": 1 }))
                .await
                .unwrap();
            let at = common::centre(page, "#login-reveal").await;
            for (kind, points) in [("touchStart", json!([{ "x": at.0, "y": at.1 }])), ("touchEnd", json!([]))] {
                page.send("Input.dispatchTouchEvent", json!({ "type": kind, "touchPoints": points }))
                    .await
                    .unwrap();
            }
            // The browser makes the click of a tap after the touch events are answered.
            f.wait_for("document.getElementById('login-password').type === 'text'").await.unwrap();
            assert_eq!(page.evaluate(REVEAL).await.unwrap(), shown, "{width}: a tap");
            page.send("Emulation.setTouchEmulationEnabled", json!({ "enabled": false }))
                .await
                .unwrap();

            // The browser holds a tapped button down for a moment longer. If it lets go between the two events of a key, that key
            // makes no click.
            f.wait_for("!document.getElementById('login-reveal').matches(':active')").await.unwrap();
            press(page, "Tab", 9, false).await;
            for pressed in [false, true] {
                page.send("Input.dispatchKeyEvent", json!({ "type": "keyDown", "key": " ", "code": "Space", "text": " ", "windowsVirtualKeyCode": 32 }))
                    .await
                    .unwrap();
                page.send("Input.dispatchKeyEvent", json!({ "type": "keyUp", "key": " ", "code": "Space", "windowsVirtualKeyCode": 32 }))
                    .await
                    .unwrap();
                let got = page.evaluate(REVEAL).await.unwrap();
                let kind = if pressed { "text" } else { "password" };
                assert_eq!(
                    [&got[0], &got[1], &got[2], &got[5]],
                    [&json!(kind), &json!(pressed.to_string()), &json!("login-reveal"), &json!("secret words")],
                    "{width}: the space bar"
                );
            }
            assert_eq!(page.evaluate("window.sent.length").await.unwrap(), json!(0), "nothing was sent");

            // Shown, then sent: hidden before the request leaves, and still hidden after the refusal.
            page.evaluate("(() => { const f = window.fetch; window.fetch = (...a) => { window.typeAtSend = document.getElementById('login-password').type; return f(...a); }; return true; })()")
                .await
                .unwrap();
            assert_eq!(refused_text(f, page).await, json!(REFUSED), "{width}");
            let got = page.evaluate(REVEAL).await.unwrap();
            assert_eq!([&got[0], &got[1]], [&json!("password"), &json!("false")], "{width}: after sending");
            assert_eq!(page.evaluate("window.typeAtSend").await.unwrap(), json!("password"), "{width}");
        })
        .await;
    }
}

/// Safari on a phone zooms in on a field with text under 16 px, and corrects what is typed into it.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_fields_do_not_make_a_phone_zoom_in_or_correct_the_text() {
    on_login(async |f, page| {
        f.set_view(360, Theme::Light).await.unwrap();
        for id in ["login-username", "login-password"] {
            assert_eq!(
                page.evaluate(&format!(
                    "(() => {{ const e = document.getElementById('{id}'); return [parseFloat(getComputedStyle(e).fontSize) >= 16, e.getAttribute('autocorrect'), e.getAttribute('autocapitalize'), e.getAttribute('spellcheck')]; }})()"
                ))
                .await
                .unwrap(),
                json!([true, "off", "none", "false"]),
                "{id}"
            );
        }
    })
    .await;
}

/// While a login is pending the button does nothing, so the next password is not typed in clear after the answer.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_button_does_nothing_while_a_login_is_pending() {
    on_login(async |f, page| {
        page.evaluate("(() => { window.fetch = () => new Promise((ok) => { window.release = () => ok(new Response('{}', { status: 401 })); }); return true; })()")
            .await
            .unwrap();
        fill_in(page, "viewer-1", "secret words").await;
        click(page, f.browser().layers(), "#login-submit").await;
        f.wait_for("typeof window.release === 'function'").await.unwrap();
        let hidden = "document.getElementById('login-password').type === 'password' && document.getElementById('login-reveal').getAttribute('aria-pressed') === 'false'";
        click(page, f.browser().layers(), "#login-reveal").await;
        assert_eq!(page.evaluate(hidden).await.unwrap(), json!(true), "pending");
        page.evaluate("(() => { window.release(); return true; })()").await.unwrap();
        f.wait_for("document.getElementById('login-error') !== null").await.unwrap();
        assert_eq!(page.evaluate(hidden).await.unwrap(), json!(true), "after the answer");
        click(page, f.browser().layers(), "#login-reveal").await;
        assert_eq!(page.evaluate(hidden).await.unwrap(), json!(false), "it works again");
    })
    .await;
}

/// The page's own policy (`no-referrer`) makes a browser that follows the Fetch standard send `Origin: null` with a changing
/// request. Each such request goes through one function that sets another policy: seen here for the login and the logout.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_changing_request_does_not_take_the_no_referrer_policy_of_the_page() {
    on_login(async |f, page| {
        page.evaluate("(() => { const real = window.fetch; window.changes = []; window.fetch = (...a) => { const r = new Request(...a); if (r.method !== 'GET') window.changes.push([r.method, r.mode, r.referrerPolicy]); return real(...a); }; return true; })()")
            .await
            .unwrap();
        fill_in(page, "viewer-1", password()).await;
        click(page, f.browser().layers(), "#login-submit").await;
        f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
        click(page, f.browser().layers(), "#logout-button").await;
        f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
        assert_eq!(
            page.evaluate("window.changes").await.unwrap(),
            json!([
                ["POST", "same-origin", "same-origin"],
                ["DELETE", "same-origin", "same-origin"]
            ])
        );
    })
    .await;
}
