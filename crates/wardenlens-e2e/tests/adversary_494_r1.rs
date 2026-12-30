//! Adversary round 1 for #494 (ADR 0011 section 5 items 4 and 6): animation layers, waits, the in-flight
//! set and the combined re-wait. Every test needs a Chrome, so each is `#[ignore]`d like the rest of the
//! harness's browser tests. No sleeps: every ordering is forced by a page-side condition or a counted frame.

mod common;

use std::time::Duration;

use common::{GUARD, evaluate_promise, fixture, fixture_with_css};
use serde_json::json;
use wardenlens_e2e::Theme;
use wardenlens_e2e::error::Error;

/// The page of `determinism_waits.rs`: sets `data-wl-ready` after its first fetch and two frames after every
/// change of layout or colour scheme.
const SHELL_LATER: &str = r"
const root = document.documentElement;
const dark = matchMedia('(prefers-color-scheme: dark)');
function render() { document.getElementById('w').textContent = innerWidth + ' ' + (dark.matches ? 'dark' : 'light'); }
function ready() { root.setAttribute('data-wl-ready', 'live'); }
function changed() {
  root.removeAttribute('data-wl-ready');
  requestAnimationFrame(() => requestAnimationFrame(() => { render(); ready(); }));
}
addEventListener('resize', changed);
dark.addEventListener('change', changed);
window.__loaded = fetch('/api/v1/session').then((r) => r.arrayBuffer().then(() => r.status), () => 0).then((s) => { render(); ready(); return s; });
";

/// The guard of a wait that must succeed: that of the harness's own waits, so a busy host is no failure (#898).
const SETTLES: Duration = Duration::from_secs(20);

const BODY: &str = "<p id=\"w\">?</p><div id=\"host\"></div><div id=\"box\"></div>";

const CSS: &str = "#box, #host { display: block; width: 60px; height: 30px; background: #36c; }";

/// Every Web Animation the page can make, in places `document.getAnimations()` might not list: an element in
/// an open shadow root (the ADR treats open shadow roots as allowed content: the SMIL walk covers them) and a
/// same-origin `about:blank` iframe. After a successful freeze each must be at rest, the infinite ones at 0;
/// otherwise `setPlaybackRate 0` leaves them wherever the clock happened to be (M12), and the shot depends on
/// timing.
const HIDDEN_ANIMATIONS: &str = r"
const host = document.getElementById('host');
const shadow = host.attachShadow({ mode: 'open' });
const inner = document.createElement('div');
inner.textContent = 'in shadow';
shadow.append(inner);
window.__shadowAnim = inner.animate([{ marginLeft: '0px' }, { marginLeft: '40px' }], { duration: 700, iterations: Infinity });
window.__frames = new Promise((resolve) => { let n = 20; (function f() { n -= 1; if (n <= 0) { resolve(true); } else { requestAnimationFrame(f); } })(); });
";

/// An infinite Web Animation on an element inside an **open** shadow root is brought to rest by the freeze,
/// or the freeze reports it. A `paused` state at `currentTime` 0 is what the ADR's recipe gives.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn an_infinite_animation_in_an_open_shadow_root_is_paused_at_zero_or_reported() {
    tokio::time::timeout(GUARD, async {
        let f = fixture_with_css(BODY, HIDDEN_ANIMATIONS, CSS).await;
        f.open("/").await.unwrap();
        // Let it run for 20 frames, so its time is not 0.
        evaluate_promise(&f.page(), "window.__frames").await;
        let listed = evaluate_promise(
            &f.page(),
            "document.getAnimations().includes(window.__shadowAnim)",
        )
        .await;
        match f.page().freeze().await {
            Err(Error::PageNotFrozen { problems }) => {
                // Reported: acceptable.
                assert_ne!(problems.len(), 0);
            }
            Err(e) => panic!("{e}"),
            Ok(()) => {
                let s = evaluate_promise(
                    &f.page(),
                    "[window.__shadowAnim.playState, window.__shadowAnim.currentTime]",
                )
                .await;
                assert!(
                    s[0] == json!("paused") || s[0] == json!("finished"),
                    "the freeze succeeded, but the shadow-root animation is {s} (listed by document.getAnimations: {listed})"
                );
                assert_eq!(
                    s[1],
                    json!(0),
                    "the freeze succeeded, but the infinite animation rests at a time that depends on timing: {s}"
                );
            }
        }
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// The same for a same-origin `about:blank` iframe the page fills by script (no navigation, so the CSP's
/// `default-src 'none'` does not stop it): its animations are not in the top document's `getAnimations()`.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn an_infinite_animation_in_a_same_origin_iframe_is_paused_at_zero_or_reported() {
    tokio::time::timeout(GUARD, async {
        let script = r"
const frame = document.createElement('iframe');
document.body.append(frame);
const d = frame.contentDocument;
const el = d.createElement('div');
el.textContent = 'in frame';
d.body.append(el);
window.__frameAnim = el.animate([{ marginLeft: '0px' }, { marginLeft: '40px' }], { duration: 700, iterations: Infinity });
window.__frames = new Promise((resolve) => { let n = 20; (function f() { n -= 1; if (n <= 0) { resolve(true); } else { requestAnimationFrame(f); } })(); });
";
        let f = fixture_with_css(BODY, script, CSS).await;
        f.open("/").await.unwrap();
        evaluate_promise(&f.page(), "window.__frames").await;
        match f.page().freeze().await {
            Err(Error::PageNotFrozen { problems }) => assert_ne!(problems.len(), 0),
            Err(e) => panic!("{e}"),
            Ok(()) => {
                let s = evaluate_promise(
                    &f.page(),
                    "[window.__frameAnim.playState, window.__frameAnim.currentTime]",
                )
                .await;
                assert!(
                    s[0] == json!("paused") || s[0] == json!("finished"),
                    "the freeze succeeded, but the iframe's animation is {s}"
                );
                assert_eq!(s[1], json!(0), "rests at a timing-dependent time: {s}");
            }
        }
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// A SMIL element inside a same-origin iframe: the walk covers the light DOM and open shadow roots of the
/// top document only, so the freeze must still say "the page holds a SMIL element".
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn smil_inside_a_same_origin_iframe_fails_the_freeze() {
    tokio::time::timeout(GUARD, async {
        let script = r"
const NS = 'http://www.w3.org/2000/svg';
const frame = document.createElement('iframe');
document.body.append(frame);
const d = frame.contentDocument;
const svg = d.createElementNS(NS, 'svg');
const rect = d.createElementNS(NS, 'rect');
rect.setAttribute('width', '10'); rect.setAttribute('height', '10');
const anim = d.createElementNS(NS, 'animate');
anim.setAttribute('attributeName', 'x'); anim.setAttribute('from', '0'); anim.setAttribute('to', '50');
anim.setAttribute('dur', '1s'); anim.setAttribute('repeatCount', 'indefinite');
rect.append(anim); svg.append(rect); d.body.append(svg);
";
        let f = fixture_with_css(BODY, script, CSS).await;
        f.open("/").await.unwrap();
        let err = f.page().freeze().await;
        assert!(
            matches!(err, Err(Error::PageNotFrozen { .. })),
            "a running SMIL animation in an iframe passed the freeze: {err:?}"
        );
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// "The freeze asserts at every shot": `capture_static` takes two shots. A Web Animation the page starts
/// after the freeze (here when it sees its sentinel paused) is still running at shot B. Its first keyframe is
/// the element's own state, so the two shots agree and nothing else catches it.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn an_animation_started_after_the_freeze_is_not_running_at_shot_b() {
    tokio::time::timeout(GUARD, async {
        let script = r"
const box = document.getElementById('box');
const sentinel = box.animate([{ opacity: 1 }, { opacity: 1 }], { duration: 1000, iterations: Infinity });
window.__late = null;
(function watch() {
  if (sentinel.playState === 'paused' && window.__late === null) {
    window.__late = box.animate([{ marginLeft: '0px' }, { marginLeft: '0px' }], { duration: 1000, iterations: Infinity });
  }
  requestAnimationFrame(watch);
})();
";
        let f = fixture_with_css(BODY, script, CSS).await;
        f.open("/").await.unwrap();
        f.shoot().await.unwrap();
        let s = evaluate_promise(
            &f.page(),
            "window.__late === null ? 'none' : window.__late.playState",
        )
        .await;
        assert!(
            s == json!("paused") || s == json!("finished"),
            "shot B was taken with an animation {s}"
        );
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// The view is kept per browser across a navigation (Emulation persists in the target): the same view after
/// `open` skips the removal, and the new document is at that width and scheme and settles.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn the_same_view_after_a_navigation_settles_and_the_new_document_has_it() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<p id=\"w\">?</p>", SHELL_LATER).await;
        f.open("/").await.unwrap();
        f.set_view(900, Theme::Dark).await.unwrap();
        f.open("/").await.unwrap();
        f.set_view(900, Theme::Dark).await.unwrap();
        let s = evaluate_promise(
            &f.page(),
            "[innerWidth, matchMedia('(prefers-color-scheme: dark)').matches, matchMedia('(prefers-reduced-motion: reduce)').matches, document.documentElement.getAttribute('data-wl-ready'), document.getElementById('w').textContent]",
        )
        .await;
        assert_eq!(s, json!([900, true, true, "live", "900 dark"]));
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// A `set_view` whose harness-side view is unknown (`None`: before the first call, or after a change that
/// failed half way, which the ADR says "is redone, never skipped") while the page is already at exactly that
/// view: the removal is sent, the Emulation calls change nothing, no `resize` and no `change` fire, and the
/// page never sets the attribute again. This is the no-change step of #469, reached through the redo path.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_first_view_equal_to_the_current_one_does_not_hang() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<p id=\"w\">?</p>", SHELL_LATER).await;
        f.open("/").await.unwrap();
        f.wait_for("document.documentElement.hasAttribute('data-wl-ready')")
            .await
            .unwrap();
        // Bring the window to 1000 x 800 light **behind the harness's back** (as a test helper that sends
        // Emulation itself, or a previous fixture state would), then wait for the page to settle.
        f.page()
            .send(
                "Emulation.setDeviceMetricsOverride",
                json!({ "width": 1000, "height": 800, "deviceScaleFactor": 1, "mobile": false }),
            )
            .await
            .unwrap();
        // The page renders its text and sets the attribute together, two frames after the `resize`: once
        // the text says 1000, the page's reaction to this change is over and no `resize` is pending.
        f.wait_for("document.getElementById('w').textContent === '1000 light' && document.documentElement.hasAttribute('data-wl-ready')")
            .await
            .unwrap();
        let r = f
            .page()
            .set_view_within(1000, Theme::Light, SETTLES)
            .await;
        assert!(r.is_ok(), "{r:?}");
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// Prints the window's size before any `set_view` (diagnostic for the test above: whether the default is
/// already 800 high, which would make the first `set_view` at the default width hang without any help).
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_first_view_at_the_default_width_settles() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<p id=\"w\">?</p>", SHELL_LATER).await;
        f.open("/").await.unwrap();
        let s = evaluate_promise(&f.page(), "[innerWidth, innerHeight]").await;
        let w = u32::try_from(s[0].as_u64().unwrap()).unwrap();
        let r = f.page().set_view_within(w, Theme::Light, SETTLES).await;
        assert!(r.is_ok(), "default {s}: {r:?}");
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// A request the page starts one frame after it says it is ready (inside the K = 3 window) is seen: the loop
/// does not end before it, and ends with it finished.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_request_started_one_frame_after_ready_holds_the_loop() {
    tokio::time::timeout(GUARD, async {
        let script = r"
const root = document.documentElement;
window.__started = 0;
window.__finished = 0;
function changed() {
  root.setAttribute('data-wl-ready', 'live');
  requestAnimationFrame(() => requestAnimationFrame(() => {
    window.__started += 1;
    fetch('/api/v1/session?late=' + window.__started).then((r) => r.arrayBuffer()).then(() => { window.__finished += 1; }, () => { window.__finished += 1; });
  }));
}
addEventListener('resize', changed);
root.setAttribute('data-wl-ready', 'live');
";
        let f = fixture("<p id=\"w\">?</p>", script).await;
        f.open("/").await.unwrap();
        for (i, width) in [700_u32, 900, 640, 1200, 500].into_iter().enumerate() {
            f.set_view(width, Theme::Light).await.unwrap();
            let s = evaluate_promise(&f.page(), "window.__started").await;
            assert_eq!(s, json!(i + 1), "the loop ended before the late request started");
            assert!(
                f.browser().layers().requests_in_flight().is_empty(),
                "{:?}",
                f.browser().layers().requests_in_flight()
            );
        }
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// Requests of kinds that end in unusual ways leave the in-flight set: a memory-cached image inserted again,
/// `data:` and `blob:` images, an aborted fetch, a 404 and an `EventSource` (an
/// excluded type) on a route that answers an error. After they are done the page settles.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn unusual_request_endings_leave_nothing_in_flight() {
    tokio::time::timeout(GUARD, async {
        let script = r"
const css = document.querySelector('link[rel=stylesheet]').href;
const img = (src) => new Promise((resolve) => { const i = document.createElement('img'); i.onload = i.onerror = () => resolve(src.slice(0, 20)); i.src = src; document.body.append(i); });
const ctl = new AbortController();
const aborted = fetch('/api/v1/session?abort=1', { signal: ctl.signal }).then(() => 'ok', () => 'aborted');
ctl.abort();
const blob = URL.createObjectURL(new Blob(['x'], { type: 'image/png' }));
const es = new Promise((resolve) => { const e = new EventSource('/api/v1/session?es=1'); e.onerror = () => { e.close(); resolve('es'); }; });
window.__all = Promise.all([
  img(css), img(css).then(() => img(css)),
  img('data:image/gif;base64,R0lGODlhAQABAAAAACw='),
  img(blob),
  aborted,
  fetch('/no/such/thing').then((r) => r.arrayBuffer()).then(() => '404', () => '404x'),
  es,
]).then((v) => { document.documentElement.setAttribute('data-wl-ready', 'x'); return v; });
";
        let f = fixture("<p id=\"w\">?</p>", script).await;
        f.open("/").await.unwrap();
        let v = evaluate_promise(&f.page(), "window.__all").await;
        assert_eq!((&v[4], &v[5], &v[6]), (&json!("aborted"), &json!("404"), &json!("es")), "{v}");
        let r = f
            .page()
            .set_view_within(700, Theme::Light, Duration::from_secs(5))
            .await;
        // It cannot settle: the page has no handler that sets the attribute again. Set it here.
        drop(r);
        evaluate_promise(
            &f.page(),
            "(document.documentElement.setAttribute('data-wl-ready', 'x'), 1)",
        )
        .await;
        let r = f
            .page()
            .set_view_within(700, Theme::Light, SETTLES)
            .await;
        assert!(
            r.is_ok(),
            "{r:?}; in flight: {:?}",
            f.browser().layers().requests_in_flight()
        );
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// A fetch the page never reads stays in the set (measured in #494); the wait is bounded by its guard and the
/// failure names the URL, it does not hang.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_request_that_never_finishes_is_bounded_by_the_guard_and_named() {
    tokio::time::timeout(GUARD, async {
        let script = r"
document.documentElement.setAttribute('data-wl-ready', 'x');
addEventListener('resize', () => document.documentElement.setAttribute('data-wl-ready', 'x'));
window.__held = fetch('/api/v1/session?never-read=1').then((r) => r.status);
";
        let f = fixture("<p id=\"w\">?</p>", script).await;
        f.open("/").await.unwrap();
        evaluate_promise(&f.page(), "window.__held").await;
        let started = std::time::Instant::now();
        let err = f
            .page()
            .set_view_within(700, Theme::Light, Duration::from_secs(2))
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(matches!(err, Error::WaitTimeout { .. }), "{msg}");
        assert!(msg.contains("never-read=1"), "{msg}");
        // Its own guard and not the usual one of 20 s ended it.
        assert!(started.elapsed() < SETTLES, "{msg}");
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// Only the theme changes: no `resize`, but the scheme's `change` re-sets the attribute; only the width
/// changes: the `resize` does. Both settle and both are applied.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn one_of_width_or_theme_changing_alone_settles_and_applies() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<p id=\"w\">?</p>", SHELL_LATER).await;
        f.open("/").await.unwrap();
        let steps = [
            (900, Theme::Light),
            (900, Theme::Dark),
            (901, Theme::Dark),
            (901, Theme::Light),
            (360, Theme::Light),
            (360, Theme::Dark),
        ];
        for (w, t) in steps {
            f.page()
                .set_view_within(w, t, SETTLES)
                .await
                .unwrap_or_else(|e| panic!("{w} {}: {e}", t.as_str()));
            let s = evaluate_promise(&f.page(), "document.getElementById('w').textContent").await;
            assert_eq!(s, json!(format!("{w} {}", t.as_str())));
        }
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// Reduced motion is honoured in every document the page makes: a same-origin iframe sees it too, and a
/// theme change (which replaces the whole list of features) keeps it.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn reduced_motion_holds_in_an_iframe_and_after_theme_changes() {
    tokio::time::timeout(GUARD, async {
        let script = format!(
            "{SHELL_LATER}\nconst fr = document.createElement('iframe'); document.body.append(fr); window.__fr = fr;"
        );
        let f = fixture("<p id=\"w\">?</p>", &script).await;
        f.open("/").await.unwrap();
        for t in [Theme::Dark, Theme::Light, Theme::Dark] {
            f.set_view(800, t).await.unwrap();
            let s = evaluate_promise(
                &f.page(),
                "[matchMedia('(prefers-reduced-motion: reduce)').matches, window.__fr.contentWindow.matchMedia('(prefers-reduced-motion: reduce)').matches, window.__fr.contentWindow.matchMedia('(prefers-color-scheme: dark)').matches]",
            )
            .await;
            assert_eq!(s, json!([true, true, t == Theme::Dark]));
        }
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// `wait_for` racing a DOM change: the condition is true for one microtask burst and false again before the
/// next frame. `wait_for` may resolve on the mutation (it saw it true): the API promises only "it held at a
/// check". The opposite race matters: a condition that becomes true and stays true while a change is made on
/// every frame is seen. Here the text changes every frame for 12 frames and then stays; the wait for the final
/// text resolves.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn wait_for_sees_the_final_state_of_a_page_that_changes_every_frame() {
    tokio::time::timeout(GUARD, async {
        let script = r"
window.__go = () => { let n = 0; (function f() { n += 1; document.getElementById('w').textContent = 'n' + n; if (n < 12) { requestAnimationFrame(f); } })(); return 1; };
";
        let f = fixture("<p id=\"w\">?</p>", script).await;
        f.open("/").await.unwrap();
        evaluate_promise(&f.page(), "window.__go()").await;
        f.wait_for("document.getElementById('w').textContent === 'n12'")
            .await
            .unwrap();
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// A condition with a trailing line comment (a test author's note) is a valid JavaScript expression; the
/// template must not turn it into a syntax error.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_condition_ending_in_a_line_comment_still_works() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<p id=\"w\">?</p>", "window.__x = 1;").await;
        f.open("/").await.unwrap();
        let r = f
            .page()
            .wait_for_within("window.__x === 1 // the page set it", SETTLES)
            .await;
        assert!(r.is_ok(), "{r:?}");
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// The consequence of the shadow-root gap for a baseline: the same page frozen after 10 and after 30 frames
/// gives two different shot B's, each of which passes the stability check. The same animation in the light
/// DOM (the control) gives the same bytes both times, because the freeze puts it at 0.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_shadow_root_animation_makes_the_shot_depend_on_when_it_was_taken() {
    async fn shot_after(place: &str, frames: u32) -> Vec<u8> {
        let script = format!(
            r"
const host = document.getElementById('host');
let target = document.getElementById('box');
if ('{place}' === 'shadow') {{
  const shadow = host.attachShadow({{ mode: 'open' }});
  target = document.createElement('div');
  target.textContent = 'moving';
  shadow.append(target);
}}
target.animate([{{ marginLeft: '0px' }}, {{ marginLeft: '200px' }}], {{ duration: 2000, iterations: Infinity }});
window.__frames = new Promise((resolve) => {{ let n = {frames}; (function f() {{ n -= 1; if (n <= 0) {{ resolve(true); }} else {{ requestAnimationFrame(f); }} }})(); }});
"
        );
        let f = fixture_with_css(BODY, &script, CSS).await;
        f.open("/").await.unwrap();
        evaluate_promise(&f.page(), "window.__frames").await;
        let png = f.shoot().await.unwrap();
        f.finish().await.unwrap();
        png
    }
    tokio::time::timeout(GUARD, async {
        let light_early = shot_after("light", 10).await;
        let light_late = shot_after("light", 40).await;
        assert!(light_early == light_late, "control: the light-DOM animation is put at 0");
        let shadow_early = shot_after("shadow", 10).await;
        let shadow_late = shot_after("shadow", 40).await;
        assert!(
            shadow_early == shadow_late,
            "the same page frozen at another moment gave another picture: the shadow-root animation was not reset"
        );
    })
    .await
    .unwrap();
}

/// The edges of the width range: 1 and `MAX_WIDTH` and their neighbours each raise a `resize`, settle and
/// are applied (a width Chrome clamped would raise none and hang).
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn the_edges_of_the_width_range_settle_and_apply() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<p id=\"w\">?</p>", SHELL_LATER).await;
        f.open("/").await.unwrap();
        for w in [
            2_u32,
            1,
            wardenlens_e2e::MAX_WIDTH,
            wardenlens_e2e::MAX_WIDTH - 1,
        ] {
            f.page()
                .set_view_within(w, Theme::Light, SETTLES)
                .await
                .unwrap_or_else(|e| panic!("{w}: {e}"));
            let s = evaluate_promise(&f.page(), "innerWidth").await;
            assert_eq!(s, json!(w));
        }
        for w in [0_u32, wardenlens_e2e::MAX_WIDTH + 1] {
            let e = f.set_view(w, Theme::Light).await.unwrap_err();
            assert!(matches!(e, Error::Settle(_)), "{w}: {e}");
        }
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}
