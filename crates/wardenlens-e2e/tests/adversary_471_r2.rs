//! Adversary round 2 of #471 (PR #502): the offset-frozen `performance.timing`, its serialisers, and the
//! stale-identifier retry of the clock's replacement, against a real Chrome.
//!
//! Needs a Chrome, so every test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    reason = "helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use std::time::Duration;

use common::{GUARD, evaluate_promise, fixture};
use serde_json::{Value, json};
use wardenlens_e2e::START_UNIX_MS;

const NOOP: &str = "window.__done = Promise.resolve(1);";

/// Every absolute field of `performance.timing` (enumerated from the prototype, not a fixed list) of a
/// document: name to value.
const ALL_TIMING: &str = "(w) => { const t = w.performance.timing; const out = {};
   for (const k of Object.getOwnPropertyNames(Object.getPrototypeOf(t))) { const v = t[k]; if (typeof v === 'number') out[k] = v; }
   return out; }";

fn check_timing(v: &Value, nav: i64, what: &str) {
    let obj = v.as_object().unwrap();
    assert!(obj.len() >= 21, "{what}: too few fields: {v}");
    assert_eq!(v["navigationStart"], json!(nav), "{what}: {v}");
    for (k, t) in obj {
        let t = t.as_i64().unwrap();
        assert!(
            t == 0 || (nav..nav.saturating_add(60_000)).contains(&t),
            "{what}: timing.{k} = {t} is neither 0 nor within a minute after navigationStart {nav}: {v}"
        );
    }
}

/// Every field Chrome has on `PerformanceTiming.prototype` follows the instant, after the load and after
/// an advance (the replaced list is fixed; Chrome's is not).
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn every_timing_field_follows_the_instant_before_and_after_an_advance() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<p>x</p>", NOOP).await;
        f.open("/").await.unwrap();
        let page = f.page();
        let read = format!(
            "new Promise((r) => {{ const go = () => r(({ALL_TIMING})(window));
               if (document.readyState === 'complete') setTimeout(go, 0); else addEventListener('load', () => setTimeout(go, 0)); }})"
        );
        let v = evaluate_promise(&page, &read).await;
        check_timing(&v, START_UNIX_MS, "after load");
        f.advance(Duration::from_secs(3600)).await.unwrap();
        let v = evaluate_promise(&page, &read).await;
        check_timing(&v, START_UNIX_MS + 3_600_000, "after advance");
        let j = evaluate_promise(&page, "performance.toJSON().timing").await;
        check_timing(&j, START_UNIX_MS + 3_600_000, "performance.toJSON() after advance");
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// The initial `about:blank` document of an iframe (made and read in one task) and a `srcdoc` one:
/// `navigationStart` is still the instant and no field is the instant plus an absolute time.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn an_about_blank_iframes_timing_is_frozen_and_consistent() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<p>x</p>", NOOP).await;
        f.open("/").await.unwrap();
        let v = evaluate_promise(
            &f.page(),
            &format!(
                "(() => {{ const e = document.createElement('iframe'); document.body.appendChild(e); const w = e.contentWindow;
                   return {{ origin: w.performance.timeOrigin, t: ({ALL_TIMING})(w), j: w.performance.timing.toJSON() }}; }})()"
            ),
        )
        .await;
        assert_eq!(v["origin"], json!(START_UNIX_MS), "{v}");
        check_timing(&v["t"], START_UNIX_MS, "about:blank iframe");
        check_timing(&v["j"], START_UNIX_MS, "about:blank iframe toJSON");
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// Measurement: Chrome refuses the removal of a registration that is already gone (`-32000 Script not
/// found`). The harness's retry of a stale identifier depends on it.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn chrome_refuses_the_second_removal_of_a_registration() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<p>x</p>", NOOP).await;
        f.open("/").await.unwrap();
        let page = f.page();
        let added = page
            .send(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": "void 0;" }),
            )
            .await
            .unwrap();
        let id = added["identifier"].clone();
        let first = page
            .send(
                "Page.removeScriptToEvaluateOnNewDocument",
                json!({ "identifier": id }),
            )
            .await;
        let second = page
            .send(
                "Page.removeScriptToEvaluateOnNewDocument",
                json!({ "identifier": id }),
            )
            .await;
        f.finish().await.unwrap();
        assert!(first.is_ok(), "{first:?}");
        let e = second.unwrap_err().to_string();
        assert!(
            e.contains("Script not found"),
            "the second removal of {id}: {e}"
        );
    })
    .await
    .unwrap();
}
