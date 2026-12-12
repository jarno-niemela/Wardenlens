//! Adversary round 1 for #641, kept by #644: the `perfNow` probe of `determinism_clock.rs` waits a frame and then
//! polls `performance.now` with `setTimeout(1)`, a bounded number of times, until it rises. These tests run the **real**
//! probe (sliced out of that file's source, so a change to it is what is tested) against pages that replace
//! `performance.now` with a broken clock, and check that the probe still reports it. Loopback only, no
//! sleeps: every wait is a promise in the page.
//!
//! Needs a Chrome, so every test is `#[ignore]`d and run by `scripts/gate-ui`.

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
    // The text up to the terminator, which is `})()` followed by the closing quote and `;`.
    from_probe
        .get(..probe.len().saturating_add("})()".len()))
        .unwrap()
}

/// Runs the real probe in a page whose own script (it runs after the harness's clock script) installs
/// `clock`, and returns its `perfNow` triple.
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

/// The slice is the probe: it is an async IIFE and it ends with the `perfNow` triple.
#[test]
fn adv641_the_sliced_probe_is_the_whole_probe() {
    let p = probe_source();
    assert!(p.starts_with("(async () => {"), "{p}");
    assert!(p.ends_with("})()"), "{p}");
    assert!(
        p.contains("out.perfNow = [p0 >= 0, p1 > p0, p2 > p1];"),
        "{p}"
    );
}

/// A real `performance.now` passes the probe (control for the broken clocks below).
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv641_the_probe_passes_a_real_performance_now() {
    tokio::time::timeout(GUARD, async {
        assert_eq!(perf_now_with("").await, json!([true, true, true]));
    })
    .await
    .unwrap();
}

/// A frozen `performance.now` is reported: the bounded poll ends and both steps are false.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv641_the_probe_reports_a_frozen_performance_now() {
    tokio::time::timeout(GUARD, async {
        let got = perf_now_with("performance.now = () => 5;").await;
        assert_eq!(got, json!([true, false, false]));
    })
    .await
    .unwrap();
}

/// A `performance.now` that runs backwards (each read is lower than the last) is reported, however long it
/// is polled.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv641_the_probe_reports_a_backwards_performance_now() {
    tokio::time::timeout(GUARD, async {
        let got = perf_now_with("let v = 1e9; performance.now = () => (v -= 1);").await;
        assert_eq!(got, json!([true, false, false]));
    })
    .await
    .unwrap();
}

/// A `performance.now` that is negative is reported by the first element, whatever the rest does.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv641_the_probe_reports_a_negative_performance_now() {
    tokio::time::timeout(GUARD, async {
        let got = perf_now_with(
            "const real = performance.now.bind(performance); performance.now = () => real() - 1e9;",
        )
        .await;
        assert_eq!(got, json!([false, true, true]));
    })
    .await
    .unwrap();
}

/// A `performance.now` that rises once and then freezes is reported by the second step.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv641_the_probe_reports_a_clock_that_rises_once_then_freezes() {
    tokio::time::timeout(GUARD, async {
        let got = perf_now_with("let n = 0; performance.now = () => (n++ === 0 ? 5 : 6);").await;
        assert_eq!(got, json!([true, true, false]));
    })
    .await
    .unwrap();
}

/// A clock whose only different reading is the 102nd. The probe reads once for `p0` (read 1) and once per
/// poll, so with a bound of 100 step one reads 2..=101 (all 5) and runs out, and step two's first read is the 102nd
/// (6): `[true, false, true]`. An exhausted poll returns `prev`, not a fresh reading: a fresh reading would
/// be that 6 and give `[true, true, false]`. Kills "an exhausted poll returns a fresh reading", a bound of
/// 101 or more (the 6 lands in step one) and the old 2000. This test pins the bound of 100 from above.
/// Bounds 51-100 survive it (step two still reaches read 102), bounds of 50 or less are killed. The
/// `adv_644_r1` test pins the bound from below.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn adv641_the_probe_reports_a_clock_that_rises_only_after_the_poll_bound() {
    tokio::time::timeout(GUARD, async {
        let got = perf_now_with("let n = 0; performance.now = () => (++n === 102 ? 6 : 5);").await;
        assert_eq!(got, json!([true, false, true]));
    })
    .await
    .unwrap();
}
