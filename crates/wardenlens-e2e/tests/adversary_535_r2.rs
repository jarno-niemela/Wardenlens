//! Adversary round 2 for #535: the phone fix turned the top bar into `flex-wrap` below 600 px only, kept the
//! brand, health, toggle and sign-out unshrinkable at every width, and hid the user slot on phones. These
//! tests attack the widths and states that fix does not cover. Every measurement reads the DOM after
//! `set_view`, never a clock. Needs Chrome and `scripts/ui-build`, so every test is `#[ignore]`d. Loopback only.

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

/// The same markup the app renders for `Environment::Staging` and for a failed sign-out, added through DOM
/// APIs (no `style=`).
const ADD_BADGE: &str = "(() => { const h = document.querySelector('header.topbar'); const b = document.createElement('span'); b.className = 'env-badge'; b.id = 'env-badge'; b.textContent = 'STAGING'; h.querySelector('.brand').after(b); return true; })()";
const ADD_ERROR: &str = "(() => { const h = document.querySelector('header.topbar'); const e = document.createElement('span'); e.className = 'error'; e.id = 'logout-error'; e.setAttribute('role', 'alert'); e.textContent = 'Could not sign out. Try again.'; h.appendChild(e); return true; })()";

const MEASURE: &str = "(() => { \
  const bar = document.querySelector('header.topbar').getBoundingClientRect(); \
  const kids = Array.from(document.querySelectorAll('header.topbar > *')).filter(e => getComputedStyle(e).display !== 'none').map(e => { const r = e.getBoundingClientRect(); return { cls: e.className, text: e.textContent, top: r.top, bottom: r.bottom, left: r.left, right: r.right, sw: e.scrollWidth, cw: e.clientWidth }; }); \
  return { w: innerWidth, sw: document.documentElement.scrollWidth, barTop: bar.top, barBottom: bar.bottom, barLeft: bar.left, barRight: bar.right, kids }; })()";

async fn measure(f: &Fixture, width: u32, theme: Theme) -> Value {
    f.set_view(width, theme).await.unwrap();
    f.page().evaluate(MEASURE).await.unwrap()
}

/// Sideways overflow of the document, and every visible top-bar item inside the bar's rect.
fn bar_holds(m: &Value, what: &str) -> Vec<String> {
    let mut bad = Vec::new();
    let n = |k: &str| m[k].as_f64().unwrap();
    if n("sw") > n("w") {
        bad.push(format!(
            "{what}: document scrollWidth {} > {}",
            m["sw"], m["w"]
        ));
    }
    for k in m["kids"].as_array().unwrap() {
        let e = |key: &str| k[key].as_f64().unwrap();
        if e("left") < n("barLeft") - 0.5
            || e("right") > n("barRight") + 0.5
            || e("top") < n("barTop") - 0.5
            || e("bottom") > n("barBottom") + 0.5
        {
            bad.push(format!(
                "{what}: item outside the bar [{}, {}, {}, {}]: {k}",
                m["barLeft"], m["barTop"], m["barRight"], m["barBottom"]
            ));
        }
    }
    bad
}

const TABLET_AND_UP: [u32; 7] = [600, 700, 767, 768, 900, 1099, 1280];

/// The failed sign-out alert at the tablet widths, where the bar does not wrap and its row is a fixed 3rem:
/// the alert must neither push the bar wider than the viewport nor wrap out of the bar.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle"]
async fn from_600_the_failed_sign_out_alert_stays_inside_the_bar() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in_and_open(f, "/settings", "settings").await;
            f.page().evaluate(ADD_ERROR).await.unwrap();
            let mut bad = Vec::new();
            for width in TABLET_AND_UP {
                for theme in [Theme::Light, Theme::Dark] {
                    let m = measure(f, width, theme).await;
                    bad.extend(bar_holds(&m, &format!("{width} {theme:?}")));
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

/// A staging deployment whose sign-out failed, at the tablet widths.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle"]
async fn from_600_a_staging_badge_and_a_failed_sign_out_stay_inside_the_bar() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in_and_open(f, "/settings", "settings").await;
            f.page().evaluate(ADD_BADGE).await.unwrap();
            f.page().evaluate(ADD_ERROR).await.unwrap();
            let mut bad = Vec::new();
            for width in TABLET_AND_UP {
                let m = measure(f, width, Theme::Light).await;
                bad.extend(bar_holds(&m, &format!("{width}")));
            }
            assert!(bad.is_empty(), "{bad:#?}");
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// The staging badge alone at the tablet widths (every staging deployment).
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle"]
async fn from_600_the_staging_badge_stays_inside_the_bar() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in_and_open(f, "/settings", "settings").await;
            f.page().evaluate(ADD_BADGE).await.unwrap();
            let mut bad = Vec::new();
            for width in TABLET_AND_UP {
                let m = measure(f, width, Theme::Light).await;
                bad.extend(bar_holds(&m, &format!("{width}")));
            }
            assert!(bad.is_empty(), "{bad:#?}");
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// On a phone the top bar may grow to two rows (badge, alert, 320 px): every item still lies inside the
/// bar and the page below starts under it.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle"]
async fn on_a_phone_the_wrapped_bar_holds_its_items() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in_and_open(f, "/settings", "settings").await;
            f.page().evaluate(ADD_BADGE).await.unwrap();
            f.page().evaluate(ADD_ERROR).await.unwrap();
            let mut bad = Vec::new();
            for width in [320, 360, 412, 599] {
                for theme in [Theme::Light, Theme::Dark] {
                    let m = measure(f, width, theme).await;
                    bad.extend(bar_holds(&m, &format!("{width} {theme:?}")));
                    let main_top: f64 = f
                        .page()
                        .evaluate("document.getElementById('main').getBoundingClientRect().top")
                        .await
                        .unwrap()
                        .as_f64()
                        .unwrap();
                    if main_top < m["barBottom"].as_f64().unwrap() - 0.5 {
                        bad.push(format!(
                            "{width} {theme:?}: main {main_top} under the bar {m}"
                        ));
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

/// Every tab label fits its tab at the narrowest phone (a label wider than its tab spills over the next one;
/// `scrollWidth` of the document does not see that).
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle"]
async fn at_320_every_tab_label_fits_its_tab() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in_and_open(f, "/settings", "settings").await;
            let mut bad = Vec::new();
            for width in [320, 360] {
                f.set_view(width, Theme::Light).await.unwrap();
                let tabs = f
                    .page()
                    .evaluate("Array.from(document.querySelectorAll('nav.nav a')).map(a => { const r = a.getBoundingClientRect(); const l = a.querySelector('.label').getBoundingClientRect(); return [a.textContent, r.left, r.right, l.left, l.right]; })")
                    .await
                    .unwrap();
                for t in tabs.as_array().unwrap() {
                    let v = |i: usize| t[i].as_f64().unwrap();
                    if v(3) < v(1) - 0.5 || v(4) > v(2) + 0.5 {
                        bad.push(format!("{width}: label spills out of its tab {t}"));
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

/// The live page (the default route, #305 CSS) at the phone widths: no sideways scroll, tabs on screen.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle"]
async fn the_live_page_does_not_overflow_sideways_on_a_phone() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in_and_open(f, "/live", "live").await;
            let mut bad = Vec::new();
            for width in [320, 360, 599] {
                for theme in [Theme::Light, Theme::Dark] {
                    let m = measure(f, width, theme).await;
                    bad.extend(bar_holds(&m, &format!("{width} {theme:?}")));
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

/// The theme toggle's accessible name follows the choice and contains the visible text (WCAG 2.5.3, label in
/// name) through a full cycle on a phone, where only the value is visible.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle"]
async fn the_theme_toggle_name_follows_every_choice_on_a_phone() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in_and_open(f, "/settings", "settings").await;
            f.set_view(360, Theme::Light).await.unwrap();
            let mut seen = Vec::new();
            for _ in 0..4 {
                let v = f
                    .page()
                    .evaluate("(() => { const b = document.querySelector('.topbar .theme-toggle'); return [b.getAttribute('aria-label'), b.innerText.trim()]; })()")
                    .await
                    .unwrap();
                seen.push(v.clone());
                let (label, shown) = (v[0].as_str().unwrap().to_owned(), v[1].as_str().unwrap().to_owned());
                assert_eq!(label, format!("Theme: {shown}"), "{seen:?}");
                f.page()
                    .evaluate("(() => { document.querySelector('.topbar .theme-toggle').click(); return true; })()")
                    .await
                    .unwrap();
            }
            let names: Vec<_> = seen.iter().map(|v| v[1].as_str().unwrap().to_owned()).collect();
            assert_eq!(names, ["auto", "dark", "light", "auto"], "{seen:?}");
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}
