//! Adversary round 2 for #494: the freeze's scope walk (open shadow roots, same-origin iframes, caps), the
//! freeze before shot B and the unknown-view probe of `set_view`. Every test needs a Chrome, so each is
//! `#[ignore]`d like the rest of the harness's browser tests. No sleeps: orderings come from counted frames.

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use std::time::Duration;

use common::{GUARD, evaluate_promise, fixture, fixture_with_css};
use serde_json::{Value, json};
use wardenlens_e2e::Theme;
use wardenlens_e2e::error::Error;

/// The guard of a wait that must succeed: that of the harness's own waits, so a busy host is no failure (#898).
const SETTLES: Duration = Duration::from_secs(20);

const BODY: &str = "<p id=\"w\">?</p><div id=\"host\"></div><div id=\"box\"></div>";

const CSS: &str = "#box, #host { display: block; width: 60px; height: 30px; background: #36c; }";

/// Twenty counted frames, so that an animation's time is not 0 when the freeze runs.
const FRAMES: &str = "window.__frames = new Promise((resolve) => { let n = 20; (function f() { n -= 1; if (n <= 0) { resolve(true); } else { requestAnimationFrame(f); } })(); });";

/// Opens a page whose script ends by putting the animation under test in `window.__a`, lets 20 frames pass,
/// freezes and returns the freeze's result with `[playState, currentTime]` of `window.__a` afterwards.
async fn freeze_with(script: &str) -> (Result<(), Error>, Value) {
    let f = fixture_with_css(BODY, &format!("{script}\n{FRAMES}"), CSS).await;
    f.open("/").await.unwrap();
    evaluate_promise(&f.page(), "window.__frames").await;
    let r = f.page().freeze().await;
    let s = evaluate_promise(&f.page(), "[window.__a.playState, window.__a.currentTime]").await;
    f.finish().await.unwrap();
    (r, s)
}

/// After a freeze that passed, the animation must be at rest at a time that does not depend on when the
/// freeze ran (paused at 0, or finished).
fn assert_rest_or_reported(r: Result<(), Error>, s: &Value) {
    match r {
        Err(Error::PageNotFrozen { problems }) => assert_ne!(problems.len(), 0),
        Err(e) => panic!("{e}"),
        Ok(()) => {
            assert!(
                s[0] == json!("finished") || (s[0] == json!("paused") && s[1] == json!(0)),
                "the freeze passed, but the animation is {s}"
            );
        }
    }
}

/// An iframe inside an open shadow root: both scopes the walk opens, nested.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn an_animation_in_an_iframe_inside_a_shadow_root_is_at_rest_or_reported() {
    tokio::time::timeout(GUARD, async {
        let (r, s) = freeze_with(
            r"
const shadow = document.getElementById('host').attachShadow({ mode: 'open' });
const frame = document.createElement('iframe');
shadow.append(frame);
const d = frame.contentDocument;
const el = d.createElement('div');
el.textContent = 'x';
d.body.append(el);
window.__a = el.animate([{ marginLeft: '0px' }, { marginLeft: '40px' }], { duration: 700, iterations: Infinity });
",
        )
        .await;
        assert_rest_or_reported(r, &s);
    })
    .await
    .unwrap();
}

/// An element in a same-origin iframe animated on the **parent's** timeline (`new Animation(effect,
/// document.timeline)`, or an animated element adopted into the iframe). `document.getAnimations()` of the
/// parent filters by the target's tree scope, and the iframe document's lists only its own timelines, so
/// neither scope lists it, yet it renders.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn an_iframe_element_animated_on_the_parents_timeline_is_at_rest_or_reported() {
    tokio::time::timeout(GUARD, async {
        let (r, s) = freeze_with(
            r"
const frame = document.createElement('iframe');
document.body.append(frame);
const d = frame.contentDocument;
const el = d.createElement('div');
el.textContent = 'x';
d.body.append(el);
const effect = new KeyframeEffect(el, [{ marginLeft: '0px' }, { marginLeft: '40px' }], { duration: 700, iterations: Infinity });
window.__a = new Animation(effect, document.timeline);
window.__a.play();
",
        )
        .await;
        assert_rest_or_reported(r, &s);
    })
    .await
    .unwrap();
}

/// The same reached without a constructor: the element is animated in the parent and then moved into the
/// iframe's document; the animation keeps the parent's timeline.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn an_animated_element_moved_into_an_iframe_is_at_rest_or_reported() {
    tokio::time::timeout(GUARD, async {
        let (r, s) = freeze_with(
            r"
const frame = document.createElement('iframe');
document.body.append(frame);
const el = document.createElement('div');
el.textContent = 'x';
document.body.append(el);
window.__a = el.animate([{ marginLeft: '0px' }, { marginLeft: '40px' }], { duration: 700, iterations: Infinity });
frame.contentDocument.body.append(el);
",
        )
        .await;
        assert_rest_or_reported(r, &s);
    })
    .await
    .unwrap();
}

/// The depth cap: 20 nested open shadow roots (over the 16 levels the walk goes) with an infinite animation at
/// the bottom. Over the cap is a reported failure, never a silent pass.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn an_animation_below_the_depth_cap_is_reported() {
    tokio::time::timeout(GUARD, async {
        let (r, s) = freeze_with(
            r"
let at = document.getElementById('host');
for (let i = 0; i < 20; i += 1) {
  const shadow = at.attachShadow({ mode: 'open' });
  const next = document.createElement('div');
  shadow.append(next);
  at = next;
}
at.textContent = 'deep';
window.__a = at.animate([{ marginLeft: '0px' }, { marginLeft: '40px' }], { duration: 700, iterations: Infinity });
",
        )
        .await;
        assert_rest_or_reported(r, &s);
    })
    .await
    .unwrap();
}

/// The scope-count cap: 600 sibling shadow roots, the animation in the last.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn an_animation_past_the_scope_cap_is_reported() {
    tokio::time::timeout(GUARD, async {
        let (r, s) = freeze_with(
            r"
let last = null;
for (let i = 0; i < 600; i += 1) {
  const h = document.createElement('span');
  document.body.append(h);
  const inner = document.createElement('span');
  inner.textContent = '.';
  h.attachShadow({ mode: 'open' }).append(inner);
  last = inner;
}
window.__a = last.animate([{ marginLeft: '0px' }, { marginLeft: '40px' }], { duration: 700, iterations: Infinity });
",
        )
        .await;
        assert_rest_or_reported(r, &s);
    })
    .await
    .unwrap();
}

/// A sandboxed `srcdoc` iframe (no `allow-same-origin`): the production CSP admits `about:srcdoc` frames,
/// SMIL is not script so the CSP does not stop it, and the frame's document is not readable from the parent.
/// The freeze cannot check it, so it must say so; a silent pass lets a SMIL animation run under a passing
/// "no SMIL element" assertion.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn smil_in_an_unreadable_srcdoc_frame_is_not_a_silent_pass() {
    tokio::time::timeout(GUARD, async {
        let script = r#"
const frame = document.createElement('iframe');
frame.setAttribute('sandbox', '');
frame.srcdoc = '<svg width="100" height="20"><rect width="10" height="10"><animate attributeName="x" from="0" to="90" dur="1s" repeatCount="indefinite"/></rect></svg>';
window.__loaded = new Promise((resolve) => frame.addEventListener('load', () => resolve(true)));
document.body.append(frame);
"#;
        let f = fixture_with_css(BODY, script, CSS).await;
        f.open("/").await.unwrap();
        evaluate_promise(&f.page(), "window.__loaded").await;
        // The frame rendered (it is not blocked by the CSP), and the parent cannot read it.
        let readable = evaluate_promise(
            &f.page(),
            "document.querySelector('iframe').contentDocument === null",
        )
        .await;
        assert_eq!(readable, json!(true), "precondition: the frame is unreadable");
        let r = f.page().freeze().await;
        f.finish().await.unwrap();
        assert!(
            matches!(r, Err(Error::PageNotFrozen { .. })),
            "a frame the freeze cannot read (holding SMIL) passed the freeze: {r:?}"
        );
    })
    .await
    .unwrap();
}

/// A late animation in an iframe after shot A: the freeze before shot B reaches it.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn an_iframe_animation_started_after_shot_a_is_at_rest_at_shot_b() {
    tokio::time::timeout(GUARD, async {
        let script = r"
const frame = document.createElement('iframe');
document.body.append(frame);
const d = frame.contentDocument;
const el = d.createElement('div');
el.textContent = 'x';
d.body.append(el);
const box = document.getElementById('box');
const sentinel = box.animate([{ opacity: 1 }, { opacity: 1 }], { duration: 1000, iterations: Infinity });
window.__late = null;
(function watch() {
  if (sentinel.playState === 'paused' && window.__late === null) {
    window.__late = el.animate([{ marginLeft: '0px' }, { marginLeft: '0px' }], { duration: 1000, iterations: Infinity });
  }
  requestAnimationFrame(watch);
})();
";
        let f = fixture_with_css(BODY, script, CSS).await;
        f.open("/").await.unwrap();
        f.shoot().await.unwrap();
        let s = evaluate_promise(
            &f.page(),
            "window.__late === null ? 'none' : [window.__late.playState, window.__late.currentTime]",
        )
        .await;
        assert!(
            s == json!(["paused", 0]) || s[0] == json!("finished"),
            "shot B was taken with the iframe animation {s}"
        );
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// The page holds a static animation the page itself stopped with `playbackRate = 0` (a finite one):
/// `finish()` throws on it. The page is static, so the freeze should not fail it as "could not be brought
/// to rest". (Fail-closed, so a false failure, not a silent pass.)
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_finite_animation_at_playback_rate_zero_does_not_fail_the_freeze() {
    tokio::time::timeout(GUARD, async {
        let (r, s) = freeze_with(
            r"
window.__a = document.getElementById('box').animate([{ opacity: 0.5 }, { opacity: 0.5 }], { duration: 1000, fill: 'both' });
window.__a.playbackRate = 0;
",
        )
        .await;
        assert!(r.is_ok(), "a static page failed the freeze: {r:?} ({s})");
    })
    .await
    .unwrap();
}

/// The unknown-view probe trusts `innerWidth`, `innerHeight` and the colour scheme only. A page put at 1000 x
/// 800 by an Emulation with another device scale factor is "already there" to the probe, the
/// `setDeviceMetricsOverride` of the ADR (scale factor 1) is skipped, and the shot is not 1000 px wide.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_first_view_skipped_by_the_probe_still_shoots_at_scale_one() {
    tokio::time::timeout(GUARD, async {
        let f = fixture(
            "<p id=\"w\">?</p>",
            "document.documentElement.setAttribute('data-wl-ready', 'live'); addEventListener('resize', () => document.documentElement.setAttribute('data-wl-ready', 'live'));",
        )
        .await;
        f.open("/").await.unwrap();
        f.page()
            .send(
                "Emulation.setDeviceMetricsOverride",
                json!({ "width": 1000, "height": 800, "deviceScaleFactor": 2, "mobile": false }),
            )
            .await
            .unwrap();
        f.wait_for("innerWidth === 1000 && innerHeight === 800")
            .await
            .unwrap();
        f.page()
            .set_view_within(1000, Theme::Light, SETTLES)
            .await
            .unwrap();
        let png = f.shoot().await.unwrap();
        f.finish().await.unwrap();
        // PNG IHDR: width at bytes 16..20, big endian.
        let width = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
        assert_eq!(width, 1000, "the shot is {width} px wide at a 1000 px view");
    })
    .await
    .unwrap();
}

/// The same probe and reduced motion: a media list that lost `prefers-reduced-motion` (a call that replaced
/// the list) is not restored when the probe says the page is already at the view.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_first_view_skipped_by_the_probe_still_has_reduced_motion() {
    tokio::time::timeout(GUARD, async {
        let f = fixture(
            "<p id=\"w\">?</p>",
            "document.documentElement.setAttribute('data-wl-ready', 'live'); addEventListener('resize', () => document.documentElement.setAttribute('data-wl-ready', 'live'));",
        )
        .await;
        f.open("/").await.unwrap();
        f.page()
            .send(
                "Emulation.setDeviceMetricsOverride",
                json!({ "width": 1000, "height": 800, "deviceScaleFactor": 1, "mobile": false }),
            )
            .await
            .unwrap();
        f.page()
            .send(
                "Emulation.setEmulatedMedia",
                json!({ "media": "", "features": [{ "name": "prefers-color-scheme", "value": "light" }] }),
            )
            .await
            .unwrap();
        f.wait_for("innerWidth === 1000 && innerHeight === 800")
            .await
            .unwrap();
        f.page()
            .set_view_within(1000, Theme::Light, SETTLES)
            .await
            .unwrap();
        let s = evaluate_promise(
            &f.page(),
            "matchMedia('(prefers-reduced-motion: reduce)').matches",
        )
        .await;
        f.finish().await.unwrap();
        assert_eq!(s, json!(true), "set_view left reduced motion off");
    })
    .await
    .unwrap();
}

/// The unreadable SMIL frame must not make a baseline depend on when it was taken. The freeze fails closed on
/// it, so `shoot()` at both points returns `Err(PageNotFrozen)` naming the unreadable frame (ruling, #494 round
/// 3). Were both shots ever to succeed, the same page shot after 10 and after 60 frames must give the same bytes.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn smil_in_an_unreadable_srcdoc_frame_is_refused_rather_than_shot_time_dependent() {
    async fn shot_after(frames: u32) -> Result<Vec<u8>, Error> {
        let script = format!(
            r#"
const frame = document.createElement('iframe');
frame.setAttribute('sandbox', '');
frame.srcdoc = '<svg width="200" height="40"><rect width="20" height="20" fill="red"><animate attributeName="x" from="0" to="180" dur="3s" repeatCount="indefinite"/></rect></svg>';
window.__loaded = new Promise((resolve) => frame.addEventListener('load', () => resolve(true)));
document.body.append(frame);
window.__frames = window.__loaded.then(() => new Promise((resolve) => {{ let n = {frames}; (function f() {{ n -= 1; if (n <= 0) {{ resolve(true); }} else {{ requestAnimationFrame(f); }} }})(); }}));
"#
        );
        let f = fixture_with_css(BODY, &script, CSS).await;
        f.open("/").await.unwrap();
        evaluate_promise(&f.page(), "window.__frames").await;
        let png = f.shoot().await;
        f.finish().await.unwrap();
        png
    }
    tokio::time::timeout(GUARD, async {
        let (early, late) = (shot_after(10).await, shot_after(60).await);
        let (early, late) = match (early, late) {
            (Err(a), Err(b)) => {
                for e in [&a, &b] {
                    assert!(matches!(e, Error::PageNotFrozen { .. }), "{e}");
                    assert!(e.to_string().contains("document cannot be read"), "{e}");
                }
                return;
            }
            (Ok(a), Ok(b)) => (a, b),
            (a, b) => panic!("one shot was refused and the other was not: {a:?} / {b:?}"),
        };
        assert!(
            early == late,
            "the same page frozen at another moment gave another picture ({} vs {} bytes)",
            early.len(),
            late.len()
        );
    })
    .await
    .unwrap();
}
