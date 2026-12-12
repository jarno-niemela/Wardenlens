//! Adversary round 1 for #644: the `perfNow` probe of `determinism_clock.rs` (bound of 100 `setTimeout(1)` polls
//! after each frame, `prev` on exhaustion). These run the **real** probe, sliced out of that file's source,
//! against pages whose clock advances only when a timer the page set fires. That makes "time passes" a count of
//! timer turns, so what the poll's `setTimeout` contributes is tested without a real clock picking a branch.
//!
//! Needs a Chrome, so every browser test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{GUARD, evaluate_promise, fixture};
use serde_json::{Value, json};

/// The source of the test under attack: the probe is taken from it, not copied.
const CLOCK_TESTS: &str = include_str!("determinism_clock.rs");

/// The `PROBE` expression of `determinism_clock.rs`, exactly as that file has it.
fn probe_source() -> &'static str {
    let (_, from_probe) = CLOCK_TESTS.split_once("const PROBE: &str = r\"").unwrap();
    let (probe, _) = from_probe.split_once("})()\";").unwrap();
    from_probe
        .get(..probe.len().saturating_add("})()".len()))
        .unwrap()
}

/// A page script that counts the timer callbacks run through `window.setTimeout` and makes `performance.now`
/// return `floor(turns / per_step)`: the clock moves only when `per_step` timer turns have passed, never on
/// an animation frame or a microtask.
fn timer_driven_clock(per_step: u32) -> String {
    format!(
        "let turns = 0; const realSetTimeout = window.setTimeout.bind(window); \
         window.setTimeout = (f, ms) => realSetTimeout(() => {{ turns += 1; f(); }}, ms); \
         performance.now = () => Math.floor(turns / {per_step});"
    )
}

/// Runs the real probe in a page whose own script installs `clock`, and returns its `perfNow` triple.
async fn perf_now_with(clock: &str) -> Value {
    let f = fixture(
        "<p>x</p>",
        &format!("{clock}\nwindow.__done = Promise.resolve(1);"),
    )
    .await;
    f.open("/").await.unwrap();
    let page = f.page();
    let p = evaluate_promise(&page, probe_source()).await;
    f.finish().await.unwrap();
    p.get("perfNow").unwrap().clone()
}

/// A clock that moves one unit per timer turn (and not on a frame) is a moving clock, and the probe must
/// pass it. Kills removing the `setTimeout` await from the poll (a synchronous poll reads the same value 100
/// times: `[true, false, false]`), and replacing it with a microtask: the mechanism that makes the #641 fix
/// hold under load, which the real-clock test kills only when a frame collapses to under 0.1 ms.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv644_the_probe_passes_a_clock_that_moves_only_on_timer_turns() {
    tokio::time::timeout(GUARD, async {
        let got = perf_now_with(&timer_driven_clock(1)).await;
        assert_eq!(got, json!([true, true, true]));
    })
    .await
    .unwrap();
}

/// A clock that moves once every 99 timer turns: step one rises on its 100th poll (after 99 turns), step two
/// likewise. With the bound of 100 the probe passes it; with a bound of 99 step one runs out
/// (`[true, false, true]`). Pins the bound from below; `..._rises_only_after_the_poll_bound` in
/// `adversary_641_r1.rs` pins it from above, so together the bound is exactly 100.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv644_the_probe_tolerates_a_clock_that_needs_the_whole_poll_bound() {
    tokio::time::timeout(GUARD, async {
        let got = perf_now_with(&timer_driven_clock(99)).await;
        assert_eq!(got, json!([true, true, true]));
    })
    .await
    .unwrap();
}

/// One turn short of the bound: a clock that moves once every 100 timer turns is not seen in step one (100
/// polls read turns 0..=99), so the probe reports it. Shows the bound is a bound in timer turns, not in
/// reads: with the 101 reads of an off-by-one loop the first step would pass.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv644_the_probe_reports_a_clock_that_needs_one_turn_more_than_the_bound() {
    tokio::time::timeout(GUARD, async {
        let got = perf_now_with(&timer_driven_clock(100)).await;
        // Step one: reads turns 0..=99, all 0, runs out, p1 = p0 = 0. Step two: reads turns 99..=198, rises at
        // turn 100 to 1 > 0.
        assert_eq!(got, json!([true, false, true]));
    })
    .await
    .unwrap();
}
