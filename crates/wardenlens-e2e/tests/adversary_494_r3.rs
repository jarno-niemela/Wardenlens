//! Adversary round 3 for #494: unreadable frames failing the freeze (reached through every scope kind), the
//! playbackRate-0 fallback, and the exact edges of the scope and element bounds. Every test needs a Chrome, so
//! each is `#[ignore]`d like the rest of the harness's browser tests. No sleeps: orderings come from counted
//! frames and load promises.

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{GUARD, evaluate_promise, fixture_with_css};
use serde_json::{Value, json};
use wardenlens_e2e::error::Error;

const BODY: &str = "<p id=\"w\">?</p><div id=\"host\"></div><div id=\"box\"></div>";

const CSS: &str = "#box, #host { display: block; width: 60px; height: 30px; background: #36c; }";

/// Twenty counted frames, so that an animation's time is not 0 when the freeze runs.
const FRAMES: &str = "window.__frames = new Promise((resolve) => { let n = 20; (function f() { n -= 1; if (n <= 0) { resolve(true); } else { requestAnimationFrame(f); } })(); });";

/// Opens the page, awaits `window.__loaded` (if the script sets it) and the 20 frames, freezes and returns
/// the freeze's result with `probe` evaluated afterwards.
async fn freeze_then(script: &str, probe: &str) -> (Result<(), Error>, Value) {
    let f = fixture_with_css(
        BODY,
        &format!("window.__loaded = Promise.resolve(true);\n{script}\n{FRAMES}"),
        CSS,
    )
    .await;
    f.open("/").await.unwrap();
    evaluate_promise(&f.page(), "window.__loaded").await;
    evaluate_promise(&f.page(), "window.__frames").await;
    let r = f.page().freeze().await;
    let s = evaluate_promise(&f.page(), probe).await;
    f.finish().await.unwrap();
    (r, s)
}

fn assert_unreadable_reported(r: &Result<(), Error>, why: &str) {
    match r {
        Err(e @ Error::PageNotFrozen { .. }) => {
            assert!(e.to_string().contains("cannot be read"), "{why}: {e}");
        }
        other => panic!("{why}: an unreadable frame was not reported: {other:?}"),
    }
}

const SANDBOXED_SMIL: &str = r#"
function sandboxed() {
  const frame = document.createElement('iframe');
  frame.setAttribute('sandbox', '');
  frame.srcdoc = '<svg width="100" height="20"><rect width="10" height="10"><animate attributeName="x" from="0" to="90" dur="1s" repeatCount="indefinite"/></rect></svg>';
  window.__loaded = new Promise((resolve) => frame.addEventListener('load', () => resolve(true)));
  return frame;
}
"#;

/// A sandboxed `srcdoc` frame inside an open shadow root: the walk reaches the shadow scope, and the frame in
/// it must be reported like one in the document.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn an_unreadable_frame_inside_a_shadow_root_fails_the_freeze() {
    tokio::time::timeout(GUARD, async {
        let (r, s) = freeze_then(
            &format!(
                "{SANDBOXED_SMIL}\nconst f = sandboxed(); document.getElementById('host').attachShadow({{ mode: 'open' }}).append(f);"
            ),
            "document.getElementById('host').shadowRoot.querySelector('iframe').contentDocument === null",
        )
        .await;
        assert_eq!(s, json!(true), "precondition: the frame is unreadable");
        assert_unreadable_reported(&r, "frame in a shadow root");
    })
    .await
    .unwrap();
}

/// A sandboxed `srcdoc` frame inside a readable same-origin iframe: the nested document is a scope, and the
/// frame in it must be reported.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn an_unreadable_frame_inside_a_readable_iframe_fails_the_freeze() {
    tokio::time::timeout(GUARD, async {
        let (r, s) = freeze_then(
            &format!(
                "{SANDBOXED_SMIL}\nconst outer = document.createElement('iframe'); document.body.append(outer); const f = sandboxed(); outer.contentDocument.body.append(f);"
            ),
            "document.querySelector('iframe').contentDocument.querySelector('iframe').contentDocument === null",
        )
        .await;
        assert_eq!(s, json!(true), "precondition: the inner frame is unreadable");
        assert_unreadable_reported(&r, "frame in a readable iframe");
    })
    .await
    .unwrap();
}

/// A `srcdoc` frame sandboxed **with** `allow-same-origin` is readable, so it is walked: its SMIL is found and
/// named (not a vague "cannot be read").
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn smil_in_a_same_origin_sandboxed_frame_is_named() {
    tokio::time::timeout(GUARD, async {
        let (r, s) = freeze_then(
            &format!(
                "{SANDBOXED_SMIL}\nconst f = sandboxed(); f.setAttribute('sandbox', 'allow-same-origin'); document.body.append(f);"
            ),
            "document.querySelector('iframe').contentDocument !== null",
        )
        .await;
        assert_eq!(s, json!(true), "precondition: the frame is readable");
        match r {
            Err(e @ Error::PageNotFrozen { .. }) => {
                assert!(e.to_string().contains("SMIL"), "{e}");
            }
            other => panic!("SMIL in a readable sandboxed frame passed: {other:?}"),
        }
    })
    .await
    .unwrap();
}

/// 30 unreadable frames: more than the 20 problems the freeze lists; it still fails and says how many more.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn many_unreadable_frames_are_counted_past_the_listed_problems() {
    tokio::time::timeout(GUARD, async {
        let (r, _) = freeze_then(
            &format!(
                "{SANDBOXED_SMIL}\nconst all = []; for (let i = 0; i < 30; i += 1) {{ const f = sandboxed(); all.push(window.__loaded); document.body.append(f); }} window.__loaded = Promise.all(all);"
            ),
            "true",
        )
        .await;
        match r {
            Err(e @ Error::PageNotFrozen { .. }) => {
                assert!(e.to_string().contains("and 10 more"), "{e}");
            }
            other => panic!("30 unreadable frames passed: {other:?}"),
        }
    })
    .await
    .unwrap();
}

/// The playbackRate-0 fallback with a **pending** rate (`updatePlaybackRate(0)`): the effective rate is 0, so
/// `finish()` throws. The freeze passes, and the animation is at its end, paused (deterministic).
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_pending_playback_rate_zero_is_brought_to_its_end() {
    tokio::time::timeout(GUARD, async {
        let (r, s) = freeze_then(
            "window.__a = document.getElementById('box').animate([{ opacity: 0.2 }, { opacity: 0.8 }], { duration: 1000, fill: 'both' }); window.__a.updatePlaybackRate(0);",
            "[window.__a.playState, window.__a.currentTime]",
        )
        .await;
        r.unwrap_or_else(|e| panic!("{e} ({s})"));
        assert!(
            s == json!(["paused", 1000]) || s[0] == json!("finished"),
            "the animation is {s}"
        );
    })
    .await
    .unwrap();
}

/// The fallback on a constructed animation with a delay, an end delay, two alternating iterations and rate
/// 0: it must end paused at the effect's end time (delays included), or finished.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_delayed_alternating_animation_at_rate_zero_rests_at_its_end_time() {
    tokio::time::timeout(GUARD, async {
        let (r, s) = freeze_then(
            "const e = new KeyframeEffect(document.getElementById('box'), [{ opacity: 0.2 }, { opacity: 0.8 }], { duration: 1000, delay: 200, endDelay: 300, iterations: 2, direction: 'alternate', fill: 'both' }); window.__a = new Animation(e, document.timeline); window.__a.play(); window.__a.playbackRate = 0;",
            "[window.__a.playState, window.__a.currentTime, window.__a.effect.getComputedTiming().endTime]",
        )
        .await;
        r.unwrap_or_else(|e| panic!("{e} ({s})"));
        assert!(
            (s[0] == json!("paused") && s[1] == s[2]) || s[0] == json!("finished"),
            "the animation is {s}"
        );
    })
    .await
    .unwrap();
}

/// A playbackRate-0 finite animation in a same-origin iframe and in a shadow root: each scope applies the
/// same fallback.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn rate_zero_animations_in_other_scopes_do_not_fail_the_freeze() {
    tokio::time::timeout(GUARD, async {
        let (r, s) = freeze_then(
            r"
const frame = document.createElement('iframe');
document.body.append(frame);
const d = frame.contentDocument;
const el = d.createElement('div');
el.textContent = 'x';
d.body.append(el);
window.__a = el.animate([{ opacity: 0.2 }, { opacity: 0.8 }], { duration: 1000, fill: 'both' });
window.__a.playbackRate = 0;
const inner = document.createElement('span');
inner.textContent = 's';
document.getElementById('host').attachShadow({ mode: 'open' }).append(inner);
window.__b = inner.animate([{ opacity: 0.2 }, { opacity: 0.8 }], { duration: 1000, fill: 'both' });
window.__b.playbackRate = 0;
",
            "[window.__a.playState, window.__b.playState]",
        )
        .await;
        r.unwrap_or_else(|e| panic!("{e} ({s})"));
    })
    .await
    .unwrap();
}

/// The scope bound at its edge: the document plus 499 shadow roots is exactly 500 scopes (passes); one more
/// is over (fails).
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn the_scope_bound_is_exactly_five_hundred() {
    tokio::time::timeout(GUARD, async {
        for (n, ok) in [(499, true), (500, false)] {
            let script = format!(
                "const b = document.getElementById('box'); for (let i = 0; i < {n}; i += 1) {{ b.append(document.createElement('div')); b.lastChild.attachShadow({{ mode: 'open' }}); }}"
            );
            let (r, _) = freeze_then(&script, "true").await;
            assert_eq!(r.is_ok(), ok, "{n} shadow roots: {r:?}");
        }
    })
    .await
    .unwrap();
}

/// The element bound at its edge: the page's own element count passes, one less fails.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn the_element_bound_is_exact() {
    tokio::time::timeout(GUARD, async {
        let f = fixture_with_css(BODY, "window.__x = 1;", CSS).await;
        f.open("/").await.unwrap();
        let n = evaluate_promise(&f.page(), "document.getElementsByTagName('*').length")
            .await
            .as_u64()
            .unwrap();
        let n = u32::try_from(n).unwrap();
        f.page().freeze_bounded(n).await.unwrap();
        let e = f.page().freeze_bounded(n - 1).await.unwrap_err();
        assert!(matches!(e, Error::PageNotFrozen { .. }), "{e}");
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}
