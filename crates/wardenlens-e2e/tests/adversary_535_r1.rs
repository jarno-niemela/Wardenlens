//! Adversary round 1 for #535: the phone shell no longer overflows sideways, but at what cost to the top bar,
//! and at which widths and top-bar states. Every measurement reads the DOM after `set_view`, never a clock.
//!
//! Needs a Chrome and a built bundle (`scripts/ui-build`), so every test is `#[ignore]`d. Loopback only.

#![expect(
    clippy::unwrap_used,
    reason = "helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::GUARD;
use serde_json::Value;
use wardenlens_e2e::{Fixture, Theme, World, password};

const USER: &str = "viewer-1";

fn ready_is(value: &str) -> String {
    format!(
        "document.documentElement.getAttribute('data-wl-ready') === {}",
        serde_json::to_string(value).unwrap()
    )
}

async fn start() -> Fixture {
    let world = World::new()
        .with_user(USER, wardenlens_core::user::Role::Viewer)
        .unwrap();
    Fixture::start(world, wardenlens_e2e::dist::load_default().unwrap())
        .await
        .unwrap()
}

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
    f.wait_for(&ready_is("live")).await.unwrap();
    f.open(path).await.unwrap();
    f.wait_for(&ready_is(ready)).await.unwrap();
}

/// Overflow facts of the whole document, the tab bar and every child of the top bar.
const MEASURE: &str = "(() => { \
  const bar = document.querySelector('header.topbar').getBoundingClientRect(); \
  const kids = Array.from(document.querySelectorAll('header.topbar > *')).filter(e => getComputedStyle(e).display !== 'none').map(e => { const r = e.getBoundingClientRect(); return { cls: e.className, text: e.textContent, top: r.top, bottom: r.bottom, left: r.left, right: r.right, sw: e.scrollWidth, cw: e.clientWidth }; }); \
  const tabs = Array.from(document.querySelectorAll('nav.nav a')).map(a => { const r = a.getBoundingClientRect(); const l = a.querySelector('.label'); return { left: r.left, right: r.right, lsw: l.scrollWidth, lcw: l.clientWidth }; }); \
  return { w: innerWidth, sw: document.documentElement.scrollWidth, bodysw: document.body.scrollWidth, barTop: bar.top, barBottom: bar.bottom, barRight: bar.right, kids, tabs }; })()";

async fn measure(f: &Fixture, width: u32, theme: Theme) -> Value {
    f.set_view(width, theme).await.unwrap();
    f.page().evaluate(MEASURE).await.unwrap()
}

fn no_sideways_overflow(m: &Value, what: &str) -> Vec<String> {
    let mut bad = Vec::new();
    let w = m["w"].as_f64().unwrap();
    if m["sw"].as_f64().unwrap() > w {
        bad.push(format!("{what}: document scrollWidth {} > {w}", m["sw"]));
    }
    for t in m["tabs"].as_array().unwrap() {
        if t["left"].as_f64().unwrap() < -0.5 || t["right"].as_f64().unwrap() > w + 0.5 {
            bad.push(format!("{what}: tab outside the viewport {t}"));
        }
    }
    for k in m["kids"].as_array().unwrap() {
        if k["right"].as_f64().unwrap() > w + 0.5 {
            bad.push(format!("{what}: top-bar item past the right edge {k}"));
        }
    }
    bad
}

/// The phone widths a real device has, from the narrowest in use to the breakpoint and the tablet band.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle"]
async fn no_phone_or_tablet_width_overflows_sideways() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in_and_open(f, "/settings", "settings").await;
            let mut bad = Vec::new();
            for width in [
                320, 344, 360, 375, 390, 412, 430, 480, 540, 599, 600, 700, 767,
            ] {
                for theme in [Theme::Light, Theme::Dark] {
                    let m = measure(f, width, theme).await;
                    bad.extend(no_sideways_overflow(&m, &format!("{width} {theme:?}")));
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

/// The brand and the camera-health slot are what the top bar is for: at 360 px they are readable, not cut to
/// an ellipsis. Controller ruling (#535 r2): the user slot is hidden below 600 px (Settings is still empty, #327 will show the user,
/// and the slot's `title` holds it) and shown in full from 600 px, so this test's former user-slot assertion
/// at 360 became that pair of assertions.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle"]
async fn brand_and_slots_are_not_truncated_at_every_width() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in_and_open(f, "/settings", "settings").await;
            let mut bad = Vec::new();
            for theme in [Theme::Light, Theme::Dark] {
                for width in [320, 360, 599, 600, 768, 1280] {
                    let m = measure(f, width, theme).await;
                    let kids = m["kids"].as_array().unwrap();
                    let user_shown = kids
                        .iter()
                        .any(|k| k["cls"].as_str().unwrap().contains("user"));
                    if user_shown != (width >= 600) {
                        bad.push(format!("{width} {theme:?}: user slot shown = {user_shown}"));
                    }
                    for k in kids {
                        let cls = k["cls"].as_str().unwrap();
                        if (cls.contains("brand") || cls.contains("slot"))
                            && k["sw"].as_f64().unwrap() > k["cw"].as_f64().unwrap()
                        {
                            bad.push(format!("{width} {theme:?}: truncated {k}"));
                        }
                    }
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

/// Every visible top-bar control lies inside the 3rem bar: a button that wraps to two lines grows past the
/// bar's bottom border and over the page.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle"]
async fn at_360_the_top_bar_controls_stay_inside_the_bar() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in_and_open(f, "/settings", "settings").await;
            let mut bad = Vec::new();
            for theme in [Theme::Light, Theme::Dark] {
                let m = measure(f, 360, theme).await;
                let (top, bottom) = (
                    m["barTop"].as_f64().unwrap(),
                    m["barBottom"].as_f64().unwrap(),
                );
                for k in m["kids"].as_array().unwrap() {
                    if k["top"].as_f64().unwrap() < top - 0.5
                        || k["bottom"].as_f64().unwrap() > bottom + 0.5
                    {
                        bad.push(format!("{theme:?}: bar [{top}, {bottom}] item {k}"));
                    }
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

/// The top bar in the states the app renders beyond the matrix's: the STAGING badge (`Environment::Staging`)
/// and the failed sign-out alert. The same markup the app emits is added through DOM APIs (no `style=`).
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle"]
async fn at_360_a_staging_badge_and_a_logout_error_do_not_overflow_sideways() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in_and_open(f, "/settings", "settings").await;
            f.page()
                .evaluate(
                    "(() => { const h = document.querySelector('header.topbar'); \
                     const b = document.createElement('span'); b.className = 'env-badge'; b.id = 'env-badge'; b.textContent = 'STAGING'; \
                     h.querySelector('.brand').after(b); \
                     const e = document.createElement('span'); e.className = 'error'; e.id = 'logout-error'; e.setAttribute('role', 'alert'); e.textContent = 'Could not sign out. Try again.'; \
                     h.appendChild(e); return true; })()",
                )
                .await
                .unwrap();
            let mut bad = Vec::new();
            for width in [320, 360, 412] {
                for theme in [Theme::Light, Theme::Dark] {
                    let m = measure(f, width, theme).await;
                    bad.extend(no_sideways_overflow(&m, &format!("{width} {theme:?}")));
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

/// The failed sign-out alert alone (no badge), the state a production user sees after a failed sign-out. The same markup the app emits is added through DOM APIs (no `style=`).
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle"]
async fn at_360_the_failed_sign_out_alert_alone_does_not_overflow_sideways() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in_and_open(f, "/settings", "settings").await;
            f.page()
                .evaluate(
                    "(() => { const h = document.querySelector('header.topbar'); \
                     const e = document.createElement('span'); e.className = 'error'; e.id = 'logout-error'; e.setAttribute('role', 'alert'); e.textContent = 'Could not sign out. Try again.'; \
                     h.appendChild(e); return true; })()",
                )
                .await
                .unwrap();
            let mut bad = Vec::new();
            for width in [320, 360, 412] {
                for theme in [Theme::Light, Theme::Dark] {
                    let m = measure(f, width, theme).await;
                    bad.extend(no_sideways_overflow(&m, &format!("{width} {theme:?}")));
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

/// The STAGING badge alone (`Environment::Staging`), the normal state of every staging deployment. The same markup the app emits is added through DOM APIs (no `style=`).
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle"]
async fn at_360_the_staging_badge_alone_does_not_overflow_sideways() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in_and_open(f, "/settings", "settings").await;
            f.page()
                .evaluate(
                    "(() => { const h = document.querySelector('header.topbar'); const b = document.createElement('span'); b.className = 'env-badge'; b.id = 'env-badge'; b.textContent = 'STAGING'; h.querySelector('.brand').after(b); return true; })()",
                )
                .await
                .unwrap();
            let mut bad = Vec::new();
            for width in [320, 360, 412] {
                for theme in [Theme::Light, Theme::Dark] {
                    let m = measure(f, width, theme).await;
                    bad.extend(no_sideways_overflow(&m, &format!("{width} {theme:?}")));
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

/// A long user name (the longest `Username::parse` accepts is far wider than a phone) is cut, never widens
/// the shell.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle"]
async fn at_360_a_long_user_name_does_not_overflow_sideways() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in_and_open(f, "/settings", "settings").await;
            f.page()
                .evaluate("(() => { document.getElementById('session-user').textContent = 'a'.repeat(32); return true; })()")
                .await
                .unwrap();
            let mut bad = Vec::new();
            for theme in [Theme::Light, Theme::Dark] {
                let m = measure(f, 360, theme).await;
                bad.extend(no_sideways_overflow(&m, &format!("360 {theme:?}")));
            }
            assert!(bad.is_empty(), "{bad:#?}");
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}
