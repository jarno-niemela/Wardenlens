//! ADR 0011 section 5 item 4 (#494): animations frozen in three layers, and a stability check behind them.
//!
//! - (a) reduced motion is emulated from the first document on;
//! - (b) the inspector style sheet stops CSS animations, transitions and the caret, once per document;
//! - (c) the Web Animations are finished or paused, and **at every shot** the page is asserted to hold no
//!   SMIL element (light DOM and every open shadow root, every camel-case name) and every `<svg>` pauses;
//! - the stability check: two shots 12 animation frames apart must be byte-identical.
//!
//! Needs a Chrome, so every test is `#[ignore]`d and run by `scripts/gate-ui`.

mod common;

use common::{GUARD, evaluate_promise, fixture, fixture_with_css};
use serde_json::json;
use wardenlens_e2e::Fixture;
use wardenlens_e2e::error::Error;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

const CSS: &str = "
@keyframes spin { from { transform: rotate(0deg); } to { transform: rotate(360deg); } }
.spin { width: 40px; height: 40px; background: #36c; animation: spin 1s linear infinite; }
.calm { width: 40px; height: 40px; background: #c63; animation: spin 1s linear infinite; }
@media (prefers-reduced-motion: reduce) { .calm { animation: none; } }
.fade { width: 40px; height: 40px; background: #3a6; transition: opacity 800ms; }
";

const BODY: &str = "<div id=\"spin\" class=\"spin\"></div><div id=\"calm\" class=\"calm\"></div><div id=\"fade\" class=\"fade\"></div><div id=\"box\"></div><input id=\"in\" type=\"text\">";

async fn page_fixture(script: &str) -> Fixture {
    fixture_with_css(BODY, script, CSS).await
}

async fn count(f: &Fixture, expr: &str) -> serde_json::Value {
    evaluate_promise(&f.page(), expr).await
}

/// Layer (a): reduced motion is on in the first document, before any sheet exists, so a page whose own CSS
/// has the `prefers-reduced-motion` rule does not animate (the UI has this rule). The page without the rule
/// (`.spin`) still does: only (b) stops that one.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn layer_a_reduced_motion_is_emulated_and_the_pages_own_rule_applies() {
    tokio::time::timeout(GUARD, async {
        let f = page_fixture("window.__x = 1;").await;
        // `navigate`, not `open`: no inspector sheet in this document.
        f.page().navigate(&f.server().url("/")).await.unwrap();
        assert_eq!(
            count(&f, "matchMedia('(prefers-reduced-motion: reduce)').matches").await,
            json!(true)
        );
        assert_eq!(
            count(
                &f,
                "getComputedStyle(document.getElementById('calm')).animationName"
            )
            .await,
            json!("none"),
            "the page's own reduced-motion rule did not apply"
        );
        assert_eq!(
            count(
                &f,
                "getComputedStyle(document.getElementById('spin')).animationName"
            )
            .await,
            json!("spin"),
            "control: a page with no such rule still animates before the sheet"
        );
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// Layer (b): after `open` the sheet is there, a CSS animation and transition do not run, and the caret is
/// transparent. A document without it (`navigate`) still animates, so the sheet is what did it.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn layer_b_the_inspector_sheet_stops_animations_transitions_and_the_caret() {
    tokio::time::timeout(GUARD, async {
        let f = page_fixture("window.__x = 1;").await;
        f.page().navigate(&f.server().url("/")).await.unwrap();
        let before = count(
            &f,
            "[getComputedStyle(document.getElementById('spin')).animationName, document.getAnimations().length, getComputedStyle(document.getElementById('in')).caretColor]",
        )
        .await;
        assert_eq!(before[0], json!("spin"));
        assert_eq!(before[1], json!(1));
        assert_ne!(before[2], json!("rgba(0, 0, 0, 0)"));
        f.open("/").await.unwrap();
        let after = count(
            &f,
            "(() => { const fade = document.getElementById('fade'); fade.style.setProperty('opacity', '0.1'); return [getComputedStyle(document.getElementById('spin')).animationName, document.getAnimations().length, getComputedStyle(document.getElementById('in')).caretColor, getComputedStyle(fade).transitionProperty, getComputedStyle(document.documentElement).getPropertyValue('--wl-e2e-sheet').trim()]; })()",
        )
        .await;
        assert_eq!(after[0], json!("none"), "the animation still runs");
        assert_eq!(after[1], json!(0), "a Web Animation is running: {after}");
        assert_eq!(after[2], json!("rgba(0, 0, 0, 0)"), "the caret still shows");
        assert_eq!(after[3], json!("none"), "the transition is still on");
        assert_eq!(after[4], json!("1"));
        // Idempotent: a second install in the same document changes nothing and does not fail.
        f.page().install_sheet().await.unwrap();
        f.page().install_sheet().await.unwrap();
        // A new document gets its own.
        f.open("/").await.unwrap();
        assert_eq!(
            count(&f, "getComputedStyle(document.getElementById('spin')).animationName").await,
            json!("none")
        );
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

const SCRIPT_ANIMATIONS: &str = "
const box = document.getElementById('box');
box.style.setProperty('width', '60px');
window.__infinite = box.animate([{ marginLeft: '0px' }, { marginLeft: '50px' }], { duration: 700, iterations: Infinity });
window.__finite = document.getElementById('fade').animate([{ opacity: 0 }, { opacity: 1 }], { duration: 800, fill: 'forwards' });
window.__delayed = document.getElementById('in').animate([{ opacity: 0.2 }, { opacity: 1 }], { duration: 900, delay: 300, iterations: 3, fill: 'both' });
";

/// Layer (c): `element.animate()` runs under (a) and (b), and `setPlaybackRate 0` alone leaves it moving
/// (M12); with the freeze every animation is finished (finite) or paused at 0 (infinite), and three shots 12
/// frames apart are identical.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn layer_c_script_animations_are_finished_or_paused_and_shots_are_identical() {
    tokio::time::timeout(GUARD, async {
        let f = page_fixture(SCRIPT_ANIMATIONS).await;
        f.open("/").await.unwrap();
        // Before the freeze they run.
        assert_eq!(
            count(&f, "document.getAnimations().map((a) => a.playState).join()").await,
            json!("running,running,running"),
        );
        f.page().freeze().await.unwrap();
        let after = count(
            &f,
            "[window.__infinite.playState, window.__infinite.currentTime, window.__finite.playState, window.__delayed.playState, document.getAnimations().every((a) => a.playState === 'finished' || a.playState === 'paused')]",
        )
        .await;
        assert_eq!(after[0], json!("paused"));
        assert_eq!(after[1], json!(0));
        assert_eq!(after[2], json!("finished"));
        // The delayed, three-iteration one has a finite end: finished.
        assert_eq!(after[3], json!("finished"));
        assert_eq!(after[4], json!(true));
        let a = f.shoot().await.unwrap();
        let b = f.shoot().await.unwrap();
        assert_eq!(&a[..8], PNG);
        assert_eq!(a, b, "two shots of the frozen page differ");
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// What the freeze asserts is the result, not that it tried: a page whose `Animation.prototype` methods do
/// nothing (a script that defeats the freeze) leaves its animations running, and that is reported with the
/// state, not passed.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn an_animation_the_freeze_could_not_stop_is_reported_with_its_state() {
    tokio::time::timeout(GUARD, async {
        let f = page_fixture(
            "Animation.prototype.pause = function () {}; Animation.prototype.finish = function () {}; document.getElementById('box').animate([{ marginLeft: '0px' }, { marginLeft: '50px' }], { duration: 700, iterations: Infinity });",
        )
        .await;
        f.open("/").await.unwrap();
        let err = f.page().freeze().await.unwrap_err();
        let msg = err.to_string();
        assert!(matches!(err, Error::PageNotFrozen { .. }), "{msg}");
        assert!(msg.contains("is running, not finished or paused"), "{msg}");
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// A new animation started after the freeze, before the next shot, is frozen by that shot's own freeze: the
/// sequence is freeze, shot, frames, shot, every time.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn an_animation_started_between_shots_is_frozen_by_the_next_shot() {
    tokio::time::timeout(GUARD, async {
        let f = page_fixture("window.__x = 1;").await;
        f.open("/").await.unwrap();
        f.shoot().await.unwrap();
        count(
            &f,
            "(window.__late = document.getElementById('box').animate([{ marginLeft: '0px' }, { marginLeft: '90px' }], { duration: 500, iterations: Infinity }), 1)",
        )
        .await;
        f.shoot().await.unwrap();
        assert_eq!(count(&f, "window.__late.playState").await, json!("paused"));
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// The walk of the SMIL check, one row per way the page can hold one (M17: the round 2 selector missed
/// camel-case names, `discard` and the open shadow root). Each fails the freeze and names the element. One
/// browser, one fresh host element per row.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn every_smil_element_in_the_light_dom_or_an_open_shadow_root_fails_the_freeze() {
    let names = [
        "animate",
        "animateTransform",
        "animateMotion",
        "set",
        "discard",
    ];
    let places = ["light", "shadow", "nested-shadow", "upper-case"];
    tokio::time::timeout(GUARD, async {
        let f = page_fixture("window.__x = 1;").await;
        f.open("/").await.unwrap();
        f.page().freeze().await.unwrap();
        for name in names {
            for place in places {
                let tag = if place == "upper-case" {
                    name.to_uppercase()
                } else {
                    name.to_owned()
                };
                count(
                    &f,
                    &format!(
                        r"(() => {{
  const NS = 'http://www.w3.org/2000/svg';
  const svgWith = (tag) => {{
    const svg = document.createElementNS(NS, 'svg');
    const rect = document.createElementNS(NS, 'rect');
    rect.appendChild(document.createElementNS(NS, tag));
    svg.appendChild(rect);
    return svg;
  }};
  const host = document.createElement('div');
  host.id = 'row';
  document.body.appendChild(host);
  const place = '{place}';
  if (place === 'light' || place === 'upper-case') {{
    host.appendChild(svgWith('{tag}'));
  }} else if (place === 'shadow') {{
    host.attachShadow({{ mode: 'open' }}).appendChild(svgWith('{tag}'));
  }} else {{
    const inner = document.createElement('div');
    host.attachShadow({{ mode: 'open' }}).appendChild(inner);
    inner.attachShadow({{ mode: 'open' }}).appendChild(svgWith('{tag}'));
  }}
  return 1;
}})()"
                    ),
                )
                .await;
                let err = f.page().freeze().await.unwrap_err();
                let msg = err.to_string();
                assert!(
                    matches!(err, Error::PageNotFrozen { .. }),
                    "{name} in {place}: {msg}"
                );
                assert!(msg.contains("SMIL element"), "{name} in {place}: {msg}");
                assert!(
                    msg.to_lowercase()
                        .contains(&format!("<{}>", name.to_lowercase())),
                    "{name} in {place}: {msg}"
                );
                count(&f, "(document.getElementById('row').remove(), 1)").await;
                // With the row gone the page is frozen again: the rows do not leak into each other.
                f.page().freeze().await.unwrap();
            }
        }
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// A page with an `<svg>` that has no SMIL, SMIL inside an inert `<template>`, and a plain page all pass:
/// the check is not "any svg".
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn an_svg_without_smil_and_smil_in_an_inert_template_pass_and_the_root_is_paused() {
    tokio::time::timeout(GUARD, async {
        let f = fixture(
            "<svg id=\"s\" width=\"40\" height=\"40\"><rect width=\"40\" height=\"40\"/></svg><template id=\"t\"><svg><animate attributeName=\"x\" dur=\"1s\" repeatCount=\"indefinite\"/></svg></template>",
            "window.__x = 1;",
        )
        .await;
        f.open("/").await.unwrap();
        f.page().freeze().await.unwrap();
        assert_eq!(
            count(&f, "document.getElementById('s').animationsPaused()").await,
            json!(true)
        );
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// A closed shadow root cannot be walked; the UI rule (iv) forbids one. What the freeze can say about it is
/// what it can see: nothing. This pins that the walk does not throw on one (and is not a claim that SMIL in
/// it is caught).
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_closed_shadow_root_does_not_break_the_walk() {
    tokio::time::timeout(GUARD, async {
        let f = fixture(
            "<div id=\"h\"></div>",
            "document.getElementById('h').attachShadow({ mode: 'closed' }).appendChild(document.createElement('p'));",
        )
        .await;
        f.open("/").await.unwrap();
        f.page().freeze().await.unwrap();
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// The generic net: a `requestAnimationFrame` canvas is invisible to every layer (UI rule (ii)), and two shots
/// 12 frames apart differ. The failure says so with the ADR's words and writes both shots.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_page_that_moves_by_other_means_fails_the_stability_check_and_both_shots_are_written() {
    tokio::time::timeout(GUARD, async {
        let f = fixture(
            "<canvas id=\"c\" width=\"60\" height=\"60\"></canvas>",
            "const g = document.getElementById('c').getContext('2d'); let n = 0; function draw() { n += 1; g.fillStyle = 'rgb(' + ((n * 37) % 256) + ',' + ((n * 11) % 256) + ',90)'; g.fillRect(0, 0, 60, 60); requestAnimationFrame(draw); } requestAnimationFrame(draw);",
        )
        .await;
        f.open("/").await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let err = f
            .page()
            .capture_static(dir.path(), "canvas")
            .await
            .unwrap_err();
        let msg = err.to_string();
        let Error::PageNotStatic { differing, .. } = &err else {
            panic!("{msg}");
        };
        assert!(*differing > 0, "{msg}");
        assert!(
            msg.contains(&format!(
                "page not static: two shots 12 frames apart differ ({differing} bytes)"
            )),
            "{msg}"
        );
        let a = std::fs::read(dir.path().join("canvas-a.png")).unwrap();
        let b = std::fs::read(dir.path().join("canvas-b.png")).unwrap();
        assert_eq!(&a[..8], PNG);
        assert_eq!(&b[..8], PNG);
        assert_ne!(a, b);
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// The same check passes on a static page and gives back shot B, a PNG; the `Fixture` form writes to
/// `<target>/e2e` only on a failure.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_static_page_passes_and_gives_back_a_png() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<p>static</p>", "window.__x = 1;").await;
        f.open("/").await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let png = f.page().capture_static(dir.path(), "s").await.unwrap();
        assert_eq!(&png[..8], PNG);
        assert!(png.len() > 100);
        assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// Scopes nested to `depth` open shadow roots, an infinite animation in the innermost.
fn nested_shadows(depth: u32) -> String {
    format!(
        "let host = document.getElementById('box'); for (let i = 0; i < {depth}; i += 1) {{ const next = document.createElement('div'); host.attachShadow({{ mode: 'open' }}).append(next); host = next; }} window.__inner = host.animate([{{ opacity: 1 }}, {{ opacity: 1 }}], {{ duration: 1000, iterations: Infinity }});"
    )
}

/// An animation in a shadow root inside a shadow root is paused at 0 (the walk is recursive), and a page nested
/// past the walk's depth bound is a reported failure, never a silent pass.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn nested_shadow_roots_are_walked_and_past_the_depth_bound_the_freeze_fails() {
    tokio::time::timeout(GUARD, async {
        let f = page_fixture(&nested_shadows(8)).await;
        f.open("/").await.unwrap();
        f.page().freeze().await.unwrap();
        assert_eq!(
            count(&f, "[window.__inner.playState, window.__inner.currentTime]").await,
            json!(["paused", 0])
        );
        f.finish().await.unwrap();
        let f = page_fixture(&nested_shadows(40)).await;
        f.open("/").await.unwrap();
        let err = f.page().freeze().await.unwrap_err();
        assert!(matches!(err, Error::PageNotFrozen { .. }), "{err}");
        assert!(err.to_string().contains("not fully checked"), "{err}");
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// The other two bounds of the walk are reported too, and a page just under them passes: shadow scopes (the
/// bound is 500 with the document) and elements (200 000; lowered to 300 here, because 200 000 elements under
/// the inspector's DOM events take minutes).
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn the_scope_and_element_bounds_of_the_walk_are_reported_and_a_page_under_them_passes() {
    tokio::time::timeout(GUARD, async {
        let scopes = |n: u32| {
            format!(
                "const b = document.getElementById('box'); for (let i = 0; i < {n}; i += 1) {{ b.append(document.createElement('div')); b.lastChild.attachShadow({{ mode: 'open' }}); }}"
            )
        };
        for (script, expect_ok, why) in [
            (scopes(498), true, "498 shadow scopes"),
            (scopes(600), false, "600 shadow scopes"),
        ] {
            let f = page_fixture(&script).await;
            f.open("/").await.unwrap();
            let r = f.page().freeze().await;
            if expect_ok {
                r.unwrap_or_else(|e| panic!("{why}: {e}"));
            } else {
                let e = r.unwrap_err();
                assert!(matches!(e, Error::PageNotFrozen { .. }), "{why}: {e}");
                assert!(e.to_string().contains("not fully checked"), "{why}: {e}");
            }
            f.finish().await.unwrap();
        }
        let f = page_fixture("window.__x = 1;").await;
        f.open("/").await.unwrap();
        // The page has well under 300 elements and over 5.
        f.page().freeze_bounded(300).await.unwrap();
        let e = f.page().freeze_bounded(5).await.unwrap_err();
        assert!(matches!(e, Error::PageNotFrozen { .. }), "{e}");
        assert!(e.to_string().contains("not fully checked"), "{e}");
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}
