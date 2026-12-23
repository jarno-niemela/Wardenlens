//! #472 (ADR 0011 sections 6 and 7, ADR 0010): the real UI bundle through the real router over the fakes.
//!
//! - **The ten-shot matrix of the shell** (widths 360, 768, 1280, 1920, 2560 at height 800, light and dark): each
//!   shot is compared with its committed baseline within the tolerance, and the layout is asserted from the
//!   DOM as well (the bottom tab bar below 600 px, the rail from 600 px), so a baseline blessed with the wrong
//!   layout cannot pass quietly. `WARDENLENS_BLESS=1` rewrites a baseline whose comparison failed (refused in
//!   CI); the committed set is the one the unit test of `baseline` audits.
//! - **Keyboard-only navigation** reaches every section with Tab and Enter, read from the accessibility tree.
//! - **A deep-link reload of every root** in `crates/wardenlens-api/ui-routes.txt` is served the application
//!   and lands where the route says (the login page when signed out, with the return route kept).
//! - **CSS-only styling** (ADR 0010 section 5): no `<style>` element and no `style=` attribute in the markup
//!   the server sends, every sheet in the page is the bundle's linked one, and no
//!   `securitypolicyviolation` fired (the harness fails the test on one).
//!
//! Needs a Chrome and a built bundle (`scripts/ui-build`), so every test is `#[ignore]`d. Loopback only.

#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::GUARD;
use serde_json::{Value, json};
use wardenlens_e2e::baseline::BASELINE_PAGES;
use wardenlens_e2e::{Fixture, Session, Theme, World, dist, password};

/// The roots of the client routes, one per line (the api's file is the source; a root added there is
/// exercised here without a change to this test).
const UI_ROUTES: &str = include_str!("../../wardenlens-api/ui-routes.txt");

const USER: &str = "viewer-1";

fn roots() -> Vec<&'static str> {
    UI_ROUTES
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect()
}

fn ready_is(value: &str) -> String {
    format!(
        "document.documentElement.getAttribute('data-wl-ready') === {}",
        serde_json::to_string(value).unwrap()
    )
}

async fn real_fixture() -> Fixture {
    let world = World::new()
        .with_user(USER, wardenlens_core::user::Role::Viewer)
        .unwrap();
    Fixture::start(world, dist::load_default().unwrap())
        .await
        .unwrap()
}

/// Signs in through the real login form, then lands on `path` by a fresh navigation (the session cookie
/// stays in the browser) and waits for that route to be ready.
async fn sign_in_and_open(f: &Fixture, path: &str, ready: &str) {
    f.open("/login").await.unwrap();
    f.wait_for(&ready_is("login")).await.unwrap();
    let set = format!(
        "(() => {{ const set = (id, v) => {{ const e = document.getElementById(id); e.value = v; e.dispatchEvent(new Event('input', {{ bubbles: true }})); }}; set('login-username', {}); set('login-password', {}); document.getElementById('login-form').requestSubmit(); return true; }})()",
        serde_json::to_string(USER).unwrap(),
        serde_json::to_string(password()).unwrap()
    );
    f.page().evaluate(&set).await.unwrap();
    f.wait_for(
        "document.getElementById('app-root').getAttribute('data-session-state') === 'active'",
    )
    .await
    .unwrap();
    // The guard takes the new session to the default route; wait for it to settle before leaving it, so no
    // request of that page is cut off by the navigation.
    f.wait_for(&ready_is("live")).await.unwrap();
    f.open(path).await.unwrap();
    f.wait_for(&ready_is(ready)).await.unwrap();
}

/// The top bar shows the brand and the camera health in full, is one row from 360 px (a long user name may wrap it), and every item of it
/// lies inside the bar.
fn assert_top_bar(m: &Value, width: u32, long_user: bool) {
    for c in m["cut"].as_array().unwrap() {
        let (sw, cw) = (c[1].as_f64().unwrap(), c[2].as_f64().unwrap());
        assert!(sw <= cw, "{width}: {} is truncated: {m}", c[0]);
    }
    let bar = m["bar"].as_array().unwrap();
    let edge = |i: usize| bar[i].as_f64().unwrap();
    for k in m["kids"].as_array().unwrap() {
        let (left, top, right, bottom) = (
            k["l"].as_f64().unwrap(),
            k["t"].as_f64().unwrap(),
            k["r"].as_f64().unwrap(),
            k["b"].as_f64().unwrap(),
        );
        assert!(
            left >= edge(0) - 0.5
                && top >= edge(1) - 0.5
                && right <= edge(2) + 0.5
                && bottom <= edge(3) + 0.5,
            "{width}: a top-bar item lies outside the bar: {k} in {bar:?}"
        );
    }
    if width >= 360 && !long_user {
        // From 360 px the usual bar is one row (48 px); at 320 px the controls may wrap into a second row, and
        // so may any bar from 600 px that holds a long user name (the bar wraps at every width).
        assert!(
            edge(3) - edge(1) <= 48.5,
            "{width}: the top bar is one row: {bar:?}"
        );
    }
}

/// Where the shell puts its navigation at `width`: asserted from the DOM next to the picture.
async fn assert_layout(f: &Fixture, width: u32, long_user: bool) {
    let m = f
        .page()
        .evaluate(
            "(() => { const n = document.querySelector('nav.nav').getBoundingClientRect(); const m = document.getElementById('main').getBoundingClientRect(); const l = document.querySelector('nav.nav .label').getBoundingClientRect(); return { w: innerWidth, h: innerHeight, nl: n.left, nt: n.top, nr: n.right, nb: n.bottom, nw: n.width, mt: m.top, ml: m.left, lw: l.width, sw: document.documentElement.scrollWidth, bar: (() => { const b = document.querySelector('header.topbar').getBoundingClientRect(); return [b.left, b.top, b.right, b.bottom]; })(), kids: Array.from(document.querySelectorAll('header.topbar > *')).filter(e => getComputedStyle(e).display !== 'none').map(e => { const r = e.getBoundingClientRect(); return { cls: e.className, l: r.left, t: r.top, r: r.right, b: r.bottom }; }), cut: ['slot-health', 'brand'].map(k => { const e = k === 'brand' ? document.querySelector('.topbar .brand') : document.getElementById(k); return [k, e.scrollWidth, e.clientWidth]; }), tabs: Array.from(document.querySelectorAll('nav.nav a')).map(a => { const r = a.getBoundingClientRect(); return [r.left, r.right]; }) }; })()",
        )
        .await
        .unwrap();
    let n = |k: &str| m[k].as_f64().unwrap();
    assert_eq!(n("w"), f64::from(width), "viewport width: {m}");
    // No sideways scroll at any width, and every navigation link lies inside the viewport (#535).
    assert!(
        n("sw") <= n("w"),
        "{width}: the document overflows sideways: {m}"
    );
    let tabs = m["tabs"].as_array().unwrap();
    assert_eq!(tabs.len(), 5, "{width}: five section links: {m}");
    for t in tabs {
        let (left, right) = (t[0].as_f64().unwrap(), t[1].as_f64().unwrap());
        assert!(
            left >= -0.5 && right <= n("w") + 0.5,
            "{width}: a tab lies outside the viewport: {m}"
        );
    }
    assert_top_bar(&m, width, long_user);
    if width < 600 {
        // The bottom tab bar: from the left edge, below the page, labels shown, as wide as the viewport.
        assert!(
            (n("nw") - n("w")).abs() < 1.0,
            "{width}: the tab bar fits the viewport: {m}"
        );
        assert!(n("nl").abs() < 1.0, "{width}: {m}");
        assert!(
            n("nt") > n("mt"),
            "{width}: the tab bar is below the main area: {m}"
        );
        assert!(
            (n("nb") - n("h")).abs() < 1.0,
            "{width}: the tab bar ends at the bottom edge: {m}"
        );
        assert!(n("lw") > 10.0, "{width}: labels are shown: {m}");
    } else {
        // The rail: on the left, narrower than the page, never over the main area; labels only from 1100 px.
        assert!(n("nl").abs() < 1.0 && n("nt") < n("h"), "{width}: {m}");
        assert!(
            n("nw") < f64::from(width) / 2.0,
            "{width}: the rail is narrow: {m}"
        );
        assert!(
            n("nr") <= n("ml") + 1.0,
            "{width}: the rail does not overlap main: {m}"
        );
        if width >= 1100 {
            assert!(n("lw") > 10.0, "{width}: the full rail shows labels: {m}");
        } else {
            assert!(n("lw") <= 1.0, "{width}: the icon rail hides labels: {m}");
        }
    }
}

/// The layout and overflow facts at the phone widths and the breakpoint, in both themes (no baselines).
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_shell_holds_at_the_narrow_widths_and_the_breakpoint() {
    tokio::time::timeout(GUARD, async {
        let f = real_fixture().await;
        f.run(async |f| {
            sign_in_and_open(f, "/settings", "settings").await;
            for width in [320, 360, 599, 600, 768] {
                for theme in [Theme::Light, Theme::Dark] {
                    f.set_view(width, theme).await.unwrap();
                    assert_layout(f, width, false).await;
                }
            }
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// A 32-character user name (the longest accepted, `MAX_USERNAME_LEN`) at the tablet widths: the bar may wrap
/// onto a second row, the brand and the camera health stay whole (they do not shrink), and nothing leaves
/// the bar.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_long_user_name_wraps_without_cutting_the_brand_or_the_health_slot() {
    tokio::time::timeout(GUARD, async {
        let f = real_fixture().await;
        f.run(async |f| {
            sign_in_and_open(f, "/settings", "settings").await;
            f.page()
                .evaluate("(() => { document.getElementById('session-user').textContent = 'a'.repeat(32); return true; })()")
                .await
                .unwrap();
            for width in [600, 700, 767, 768] {
                f.set_view(width, Theme::Light).await.unwrap();
                assert_layout(f, width, true).await;
            }
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_shell_matches_its_ten_baselines() {
    tokio::time::timeout(GUARD, async {
        let f = real_fixture().await;
        f.run(async |f| {
            sign_in_and_open(f, "/settings", "settings").await;
            // The shots are of the shell alone, so the page in it is swapped for the heading and one line they were taken with
            // (the Settings page has its own baselines, `settings_781.rs`).
            f.page()
                .evaluate("(() => { document.getElementById('main').innerHTML = '<h1>Settings</h1><p class=\"empty\">Nothing to show yet.</p>'; return true; })()")
                .await
                .unwrap();
            let baselines = f.baselines().unwrap();
            let outcomes = f
                .matrix(BASELINE_PAGES[0], &baselines, async |f, width, theme| {
                    assert_layout(f, width, false).await;
                    let dark = f
                        .page()
                        .evaluate("matchMedia('(prefers-color-scheme: dark)').matches")
                        .await?;
                    assert_eq!(dark, Value::Bool(theme == Theme::Dark));
                    Ok(())
                })
                .await
                .unwrap();
            assert_eq!(outcomes.len(), 10);
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

// ---- keyboard ----

async fn key(page: &Session, kind: &str, key: &str, code: &str, vk: u32, text: Option<&str>) {
    let mut params = json!({ "type": kind, "key": key, "code": code, "windowsVirtualKeyCode": vk });
    if let Some(t) = text {
        params["text"] = json!(t);
    }
    page.send("Input.dispatchKeyEvent", params).await.unwrap();
}

async fn press(page: &Session, key_name: &str, code: &str, vk: u32, text: Option<&str>) {
    // A key that types nothing is a `rawKeyDown`; one that types (Enter types a carriage return) is a `keyDown`.
    let down = if text.is_some() {
        "keyDown"
    } else {
        "rawKeyDown"
    };
    key(page, down, key_name, code, vk, text).await;
    key(page, "keyUp", key_name, code, vk, None).await;
}

/// The role and accessible name of the node that has focus, from the accessibility tree: the focused DOM
/// node's accessibility node (`getFullAXTree` does not follow focus changes made by key events, measured).
async fn focused(page: &Session) -> Option<(String, String)> {
    let active = page
        .send(
            "Runtime.evaluate",
            json!({ "expression": "document.activeElement" }),
        )
        .await
        .unwrap();
    let object_id = active["result"]["objectId"].as_str()?;
    let described = page
        .send("DOM.describeNode", json!({ "objectId": object_id }))
        .await
        .unwrap();
    let backend = described["node"]["backendNodeId"].as_i64()?;
    let tree = page
        .send(
            "Accessibility.getPartialAXTree",
            json!({ "backendNodeId": backend, "fetchRelatives": false }),
        )
        .await
        .unwrap();
    let node = tree["nodes"].as_array()?.first()?;
    Some((
        node["role"]["value"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        node["name"]["value"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    ))
}

/// The accessible name of the page's one `<h1>`, from the accessibility tree.
async fn heading(page: &Session) -> Option<String> {
    let tree = page
        .send("Accessibility.getFullAXTree", json!({}))
        .await
        .unwrap();
    tree["nodes"].as_array().unwrap().iter().find_map(|node| {
        let level = node["properties"].as_array().and_then(|ps| {
            ps.iter()
                .find(|p| p["name"] == "level")
                .map(|p| p["value"]["value"].clone())
        });
        (node["role"]["value"] == "heading" && level == Some(json!(1))).then(|| {
            node["name"]["value"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
    })
}

/// Tab and Enter only (no pointer): the first stop is the skip link, then the top bar, then the five section
/// links in order; each Enter shows that section's page (its `<h1>`, read from the accessibility tree).
///
/// Each Enter must also move the address bar: after it the test waits for `location.pathname` to be the section's
/// path (a link navigation pushes its history entry, #534), as well as for `aria-current` and the settled route.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn keyboard_only_navigation_reaches_every_section() {
    // The sections in navigation order and the heading each page shows (`routes::Section::label`).
    const SECTIONS: [(&str, &str); 5] = [
        ("Live", "live"),
        ("Recent", "recent"),
        ("Archive", "archive"),
        ("Cameras", "cameras"),
        ("Settings", "settings"),
    ];
    tokio::time::timeout(GUARD, async {
        let f = real_fixture().await;
        f.run(async |f| {
            // Start on a page that loads nothing, at the full rail.
            sign_in_and_open(f, "/archive", "archive").await;
            f.set_view(1280, Theme::Light).await.unwrap();
            let page = f.page();
            page.send("Accessibility.enable", json!({})).await.unwrap();
            // Nothing has focus yet; the first Tab reaches the skip link, which is the first stop.
            press(&page, "Tab", "Tab", 9, None).await;
            assert_eq!(
                focused(&page).await,
                Some(("link".to_owned(), "Skip to content".to_owned()))
            );
            for (label, root) in SECTIONS {
                let mut tabs = 0;
                loop {
                    let here = focused(&page).await;
                    if here == Some(("link".to_owned(), label.to_owned())) {
                        break;
                    }
                    tabs += 1;
                    assert!(tabs <= 12, "Tab never reached the {label} link; last focus {here:?}");
                    press(&page, "Tab", "Tab", 9, None).await;
                }
                press(&page, "Enter", "Enter", 13, Some("\r")).await;
                // The section is current when the address bar shows it, the nav marks its link
                // `aria-current=page` and the route has settled.
                f.wait_for(&format!(
                    "location.pathname === '/{root}' && document.querySelector('nav.nav a[aria-current=\"page\"]')?.getAttribute('href') === '/{root}' && {}",
                    ready_is(root)
                ))
                .await
                .unwrap();
                assert_eq!(heading(&page).await.as_deref(), Some(label), "{root}");
            }
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

// ---- deep links ----

/// `fetch(path)` as the page sees it: status, content type and the body.
async fn fetched(f: &Fixture, path: &str) -> Value {
    // `fetch` of a relative URL needs a page with an origin; the login page is the first one a visitor gets.
    if f.page().evaluate("location.origin").await.unwrap() == "null" {
        f.open("/login").await.unwrap();
        f.wait_for(&ready_is("login")).await.unwrap();
    }
    f.page()
        .evaluate_awaited(&format!(
            "fetch({}).then(async (r) => ({{ status: r.status, type: r.headers.get('content-type'), text: await r.text() }}))",
            serde_json::to_string(path).unwrap()
        ))
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_deep_link_reload_of_every_root_returns_the_application_and_lands_on_the_route() {
    let roots = roots();
    assert!(roots.contains(&"login") && roots.len() >= 6, "{roots:?}");
    tokio::time::timeout(GUARD, async {
        let f = real_fixture().await;
        f.run(async |f| {
            // Signed out: every root is the application's index and ends on the login page; the root is kept
            // as the return route (the login root itself has none).
            let index = fetched(f, "/").await;
            assert_eq!(index["status"], 200);
            for root in &roots {
                for path in [format!("/{root}"), format!("/{root}/detail-1")] {
                    if *root == "login" && path.ends_with("detail-1") {
                        continue; // the login page takes no detail segment
                    }
                    let served = fetched(f, &path).await;
                    assert_eq!(served["status"], 200, "{path}");
                    assert!(served["type"].as_str().unwrap().starts_with("text/html"), "{path}: {served}");
                    assert_eq!(served["text"], index["text"], "{path} is the index");
                    f.open(&path).await.unwrap();
                    f.wait_for(&ready_is("login")).await.unwrap();
                    let landed = f
                        .page()
                        .evaluate("({ path: location.pathname, next: new URLSearchParams(location.search).get('next') })")
                        .await
                        .unwrap();
                    assert_eq!(landed["path"], "/login", "{path}");
                    if *root == "login" {
                        assert!(landed["next"].is_null(), "{path}: {landed}");
                    } else {
                        assert_eq!(landed["next"], path, "{path}: the return route is kept");
                    }
                }
            }
            // Signed in: the same links open the page, and a reload (`Page.reload`) opens it again.
            sign_in_and_open(f, "/live", "live").await;
            for root in roots.iter().filter(|r| **r != "login") {
                for path in [format!("/{root}"), format!("/{root}/detail-1")] {
                    f.open(&path).await.unwrap();
                    f.wait_for(&ready_is(root)).await.unwrap();
                    f.page().send("Page.reload", json!({})).await.unwrap();
                    f.wait_for(&format!("location.pathname === {} && {}", serde_json::to_string(&path).unwrap(), ready_is(root)))
                        .await
                        .unwrap();
                    let served = fetched(f, &path).await;
                    assert_eq!(served["text"], index["text"], "{path} is the index");
                }
            }
            // A signed-in user is taken off the login page to the default route.
            f.open("/login").await.unwrap();
            f.wait_for(&format!("location.pathname === '/live' && {}", ready_is("live")))
                .await
                .unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

// ---- CSS-only styling ----

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn styling_is_css_only_on_every_page() {
    tokio::time::timeout(GUARD, async {
        let f = real_fixture().await;
        // `run` ends with the layers' check: a `securitypolicyviolation` (a `style=` attribute in markup is
        // `style-src-attr`, a `<style>` element is `style-src-elem`) fails the test there.
        f.run(async |f| {
            let index = fetched(f, "/").await;
            let html = index["text"].as_str().unwrap().to_ascii_lowercase();
            assert!(
                !html.contains("<style") && !html.contains(" style="),
                "{html}"
            );
            let pages = [("/login", "login")];
            for (path, ready) in pages {
                f.open(path).await.unwrap();
                f.wait_for(&ready_is(ready)).await.unwrap();
                assert_css_only(f, path).await;
            }
            sign_in_and_open(f, "/live", "live").await;
            for root in roots().into_iter().filter(|r| *r != "login") {
                f.open(&format!("/{root}")).await.unwrap();
                f.wait_for(&ready_is(root)).await.unwrap();
                assert_css_only(f, root).await;
            }
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// The document holds no `<style>` element but the harness's own inspector sheet, and every other style
/// sheet is a linked file of the bundle.
async fn assert_css_only(f: &Fixture, what: &str) {
    let v = f
        .page()
        .evaluate(
            "(() => { const own = (s) => s.textContent.includes('--wl-e2e-sheet'); \
             const styles = [...document.querySelectorAll('style')].filter((s) => !own(s)).length; \
             const sheets = [...document.styleSheets].filter((s) => !(s.ownerNode && s.ownerNode.tagName === 'STYLE' && own(s.ownerNode))).map((s) => s.href); \
             return { styles, sheets, adopted: document.adoptedStyleSheets.length }; })()",
        )
        .await
        .unwrap();
    assert_eq!(v["styles"], 0, "{what}: a <style> element: {v}");
    assert_eq!(v["adopted"], 0, "{what}: an adopted sheet: {v}");
    let sheets = v["sheets"].as_array().unwrap();
    assert!(
        !sheets.is_empty(),
        "{what}: the bundle's stylesheet is linked: {v}"
    );
    for href in sheets {
        let href = href.as_str().unwrap_or_default();
        assert!(
            href.contains("/assets/app-")
                && std::path::Path::new(href)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("css")),
            "{what}: a sheet that is not the bundle's: {v}"
        );
    }
}

// ---- The top bar grows with its content (#535 r3) ----

/// The markup the app renders for `Environment::Staging` and for a failed sign-out, added through DOM APIs.
const ADD_BADGE_AND_ERROR: &str = "(() => { const h = document.querySelector('header.topbar'); const b = document.createElement('span'); b.className = 'env-badge'; b.textContent = 'STAGING'; h.querySelector('.brand').after(b); const e = document.createElement('span'); e.className = 'error'; e.setAttribute('role', 'alert'); e.textContent = 'Could not sign out. Try again.'; h.appendChild(e); return true; })()";

/// The live page is exactly as tall as the room under the top bar, however tall the bar is (a staging badge
/// and a failed sign-out wrap it onto more rows, at every width): the document never scrolls sideways or
/// down, and the page ends where the main area ends.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_live_page_fits_under_a_taller_top_bar_at_every_width() {
    tokio::time::timeout(GUARD, async {
        let f = real_fixture().await;
        f.run(async |f| {
            sign_in_and_open(f, "/live", "live").await;
            f.page().evaluate(ADD_BADGE_AND_ERROR).await.unwrap();
            let mut bad = Vec::new();
            for width in [320, 360, 599, 600, 700, 767, 768, 1099, 1100, 1280] {
                f.set_view(width, Theme::Light).await.unwrap();
                let m = f
                    .page()
                    .evaluate(
                        "(() => { const root = document.documentElement; const live = document.querySelector('.live').getBoundingClientRect(); const main = document.getElementById('main').getBoundingClientRect(); \
                         const bar = document.querySelector('header.topbar').getBoundingClientRect(); \
                         return { w: innerWidth, h: innerHeight, sw: root.scrollWidth, sh: root.scrollHeight, barH: bar.height, liveBottom: live.bottom, mainBottom: main.bottom }; })()",
                    )
                    .await
                    .unwrap();
                let n = |k: &str| m[k].as_f64().unwrap();
                if n("sw") > n("w") || n("sh") > n("h") + 0.5 || n("liveBottom") > n("mainBottom") + 0.5 {
                    bad.push(format!("{width}: {m}"));
                }
            }
            assert!(bad.is_empty(), "{bad:#?}");
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// The compact padding of the sign-out button on phones applies (it is declared after the base rule, so it
/// wins), and the base padding applies from 600 px.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_sign_out_button_is_compact_on_phones_only() {
    tokio::time::timeout(GUARD, async {
        let f = real_fixture().await;
        f.run(async |f| {
            sign_in_and_open(f, "/settings", "settings").await;
            for (width, left, top) in [(360, 8.0, 4.0), (599, 8.0, 4.0), (600, 12.0, 4.0), (1280, 12.0, 4.0)] {
                f.set_view(width, Theme::Light).await.unwrap();
                let pad = f
                    .page()
                    .evaluate("(() => { const s = getComputedStyle(document.querySelector('.topbar .logout')); return [parseFloat(s.paddingLeft), parseFloat(s.paddingTop)]; })()")
                    .await
                    .unwrap();
                assert_eq!(pad[0].as_f64().unwrap(), left, "{width}: {pad}");
                assert_eq!(pad[1].as_f64().unwrap(), top, "{width}: {pad}");
            }
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// The failed sign-out alert has a row of its own below the other items of the bar, at every width (never
/// squeezed beside them).
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_sign_out_error_has_its_own_row_below_the_bar_items() {
    tokio::time::timeout(GUARD, async {
        let f = real_fixture().await;
        f.run(async |f| {
            sign_in_and_open(f, "/settings", "settings").await;
            f.page().evaluate(ADD_BADGE_AND_ERROR).await.unwrap();
            for width in [320, 360, 599, 600, 700, 767, 768, 1099, 1100, 1280] {
                f.set_view(width, Theme::Light).await.unwrap();
                let v = f
                    .page()
                    .evaluate(
                        "(() => { const e = document.querySelector('.topbar .error').getBoundingClientRect(); \
                         const others = Array.from(document.querySelectorAll('header.topbar > *')).filter(k => !k.classList.contains('error') && getComputedStyle(k).display !== 'none'); \
                         return [e.top, Math.max(...others.map(k => k.getBoundingClientRect().bottom))]; })()",
                    )
                    .await
                    .unwrap();
                let (top, above) = (v[0].as_f64().unwrap(), v[1].as_f64().unwrap());
                assert!(top >= above - 0.5, "{width}: the error starts at {top}, the items end at {above}");
            }
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}
