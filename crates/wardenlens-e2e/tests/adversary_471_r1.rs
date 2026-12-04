//! Adversary round 1 of #471 (PR #502): sources of time and randomness the freeze may miss, the advance
//! path, fonts outside the bundled set, and the teardown runner under cancellation.
//!
//! Needs a Chrome, so every test is `#[ignore]`d and run by `scripts/gate-ui`.

mod common;

use std::time::Duration;

use common::{GUARD, evaluate_promise, fixture};
use serde_json::json;
use wardenlens_e2e::START_UNIX_MS;

const NOOP: &str = "window.__done = Promise.resolve(1);";

/// A same-origin `about:blank` iframe that is appended and read **in the same task**: its initial
/// document must already run the clock and the random shim.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_same_task_iframe_reads_the_frozen_clock_and_the_seeded_random() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<p>x</p>", NOOP).await;
        f.open("/").await.unwrap();
        let v = evaluate_promise(
            &f.page(),
            "(() => { const mk = () => { const e = document.createElement('iframe'); document.body.appendChild(e); return e.contentWindow; };
               const a = mk(); const b = mk();
               return { now: a.Date.now(), made: new a.Date().getTime(), file: new a.File([], 'x').lastModified,
                        ra: [a.Math.random(), a.Math.random()], rb: [b.Math.random(), b.Math.random()],
                        ua: a.crypto.randomUUID(), ub: b.crypto.randomUUID() }; })()",
        )
        .await;
        for k in ["now", "made", "file"] {
            assert_eq!(v[k], json!(START_UNIX_MS), "{k}: {v}");
        }
        assert_eq!(v["ra"], v["rb"], "each fresh document restarts the seed: {v}");
        assert_eq!(v["ua"], v["ub"], "{v}");
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// A `srcdoc` iframe is a new same-origin document: frozen too.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_srcdoc_iframe_reads_the_frozen_clock() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<p>x</p>", NOOP).await;
        f.open("/").await.unwrap();
        let v = evaluate_promise(
            &f.page(),
            "new Promise((res) => { const e = document.createElement('iframe'); e.srcdoc = '<p>s</p>';
               e.onload = () => { const w = e.contentWindow; res({ href: w.location.href, now: w.Date.now(), origin: w.performance.timeOrigin, r: [w.Math.random(), Math.random()] }); };
               document.body.appendChild(e); })",
        )
        .await;
        assert_eq!(v["href"], "about:srcdoc", "{v}");
        assert_eq!(v["now"], json!(START_UNIX_MS), "{v}");
        assert_eq!(v["origin"], json!(START_UNIX_MS), "{v}");
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// The serialisers of the frozen performance attributes: `performance.toJSON()` and
/// `performance.timing.toJSON()` read the native values, not the replaced accessors.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn the_json_of_performance_shows_the_frozen_origin() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<p>x</p>", NOOP).await;
        f.open("/").await.unwrap();
        let v = evaluate_promise(
            &f.page(),
            "({ origin: performance.toJSON().timeOrigin, navStart: performance.timing.toJSON().navigationStart,
                json: JSON.parse(JSON.stringify(performance)).timeOrigin })",
        )
        .await;
        assert_eq!(v["origin"], json!(START_UNIX_MS), "performance.toJSON(): {v}");
        assert_eq!(
            v["navStart"],
            json!(START_UNIX_MS),
            "performance.timing.toJSON(): {v}"
        );
        assert_eq!(v["json"], json!(START_UNIX_MS), "JSON.stringify(performance): {v}");
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// The other `performance.timing` fields are absolute Unix milliseconds too. Frozen `navigationStart`
/// with real `fetchStart` puts them ten months apart (or wherever the host's clock is).
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn performance_timing_fields_are_consistent_with_the_frozen_navigation_start() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<p>x</p>", NOOP).await;
        f.open("/").await.unwrap();
        let v = evaluate_promise(
            &f.page(),
            "new Promise((r) => { const go = () => { const t = performance.timing; r({ nav: t.navigationStart, fetch: t.fetchStart, dom: t.domContentLoadedEventEnd }); };
               if (document.readyState === 'complete') go(); else addEventListener('load', go); })",
        )
        .await;
        let nav = v["nav"].as_i64().unwrap();
        for k in ["fetch", "dom"] {
            let t = v[k].as_i64().unwrap();
            assert!(
                (nav..nav + 60_000).contains(&t),
                "timing.{k} = {t} is not within a minute after the frozen navigationStart {nav}: {v}"
            );
        }
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// `document.lastModified` is the current time when the response has no `Last-Modified`: a date the page
/// can render.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn document_last_modified_is_not_the_hosts_clock() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<p>x</p>", NOOP).await;
        f.open("/").await.unwrap();
        let v = evaluate_promise(
            &f.page(),
            "({ text: document.lastModified, ms: new Date(document.lastModified).getTime(), now: Date.now() })",
        )
        .await;
        let ms = v["ms"].as_i64().unwrap();
        let now = v["now"].as_i64().unwrap();
        assert!(
            (ms - now).abs() <= 1000,
            "document.lastModified {v} is neither the frozen instant nor near it"
        );
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// The re-run of the clock script on `advance` evaluates fresh in the current document: it must not depend
/// on intrinsics the page may have replaced by then (the first run's hygiene claim).
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn advance_moves_a_page_that_replaced_get_own_property_descriptor() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<p>x</p>", NOOP).await;
        f.open("/").await.unwrap();
        let page = f.page();
        // A polyfill-style replacement, not hostile: it still works, it just is not the original.
        evaluate_promise(
            &page,
            "(() => { const real = Object.getOwnPropertyDescriptor; Object.getOwnPropertyDescriptor = function (o, k) { const d = real(o, k); return d === undefined ? undefined : Object.assign({}, d); }; return true; })()",
        )
        .await;
        f.advance(Duration::from_secs(3600)).await.unwrap();
        let now = evaluate_promise(&page, "Date.now()").await;
        assert_eq!(
            now,
            json!(START_UNIX_MS + 3_600_000),
            "the current document did not follow advance"
        );
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// The same with `Symbol.for` replaced (as the PR's own POISON does) before the advance.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn advance_moves_a_page_that_replaced_symbol_for() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<p>x</p>", NOOP).await;
        f.open("/").await.unwrap();
        let page = f.page();
        evaluate_promise(
            &page,
            "(() => { const real = Symbol.for; Symbol.for = (k) => real('app.' + k); return true; })()",
        )
        .await;
        f.advance(Duration::from_secs(3600)).await.unwrap();
        let now = evaluate_promise(&page, "Date.now()").await;
        assert_eq!(
            now,
            json!(START_UNIX_MS + 3_600_000),
            "the current document did not follow advance"
        );
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// A `local()` source names a host font: with only the bundled fonts in the configuration, a face the
/// host has but the harness does not bundle must not load.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_local_font_face_cannot_reach_a_host_font() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<p>x</p>", NOOP).await;
        f.open("/").await.unwrap();
        let v = evaluate_promise(
            &f.page(),
            "(async () => { const out = {}; for (const n of ['DejaVu Sans', 'Liberation Serif', 'Noto Color Emoji', 'Liberation Sans']) {
                 try { await new FontFace('p' + n.length, `local(\"${n}\")`).load(); out[n] = 'loaded'; } catch (e) { out[n] = 'error'; } }
               return out; })()",
        )
        .await;
        assert_eq!(v["Liberation Sans"], "loaded", "control: a bundled face loads: {v}");
        for n in ["DejaVu Sans", "Liberation Serif", "Noto Color Emoji"] {
            assert_eq!(v[n], "error", "{n} is a host font: {v}");
        }
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// Emoji and CJK have no glyph in the bundled faces: the fallback must not reach a host font.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn emoji_and_cjk_fallback_uses_no_host_font() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<span id=\"t\">a \u{1F600} \u{4E2D} \u{05D0} \u{0E01}</span>", NOOP).await;
        f.open("/").await.unwrap();
        let s = f.page();
        for family in ["sans-serif", "system-ui", "emoji", "cursive", "fantasy", "math"] {
            s.evaluate(&format!(
                "(() => {{ const t = document.querySelector('#t'); t.style.fontFamily = {family:?}; return t.getBoundingClientRect().width; }})()"
            ))
            .await
            .unwrap();
            s.send("DOM.enable", json!({})).await.unwrap();
            s.send("CSS.enable", json!({})).await.unwrap();
            let doc = s.send("DOM.getDocument", json!({ "depth": 0 })).await.unwrap();
            let node = s
                .send(
                    "DOM.querySelector",
                    json!({ "nodeId": doc["root"]["nodeId"], "selector": "#t" }),
                )
                .await
                .unwrap();
            let fonts = s
                .send("CSS.getPlatformFontsForNode", json!({ "nodeId": node["nodeId"] }))
                .await
                .unwrap();
            for font in fonts["fonts"].as_array().unwrap() {
                let name = font["familyName"].as_str().unwrap();
                assert!(
                    name.starts_with("Liberation "),
                    "{family}: a host font was used: {fonts}"
                );
            }
        }
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// Running the browser must not write into the committed font directory (fontconfig 2.13 wrote `.uuid`
/// files beside the fonts).
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn the_bundled_font_directory_is_not_written() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fonts");
    let list = || {
        let mut v: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    };
    let before = list();
    tokio::time::timeout(GUARD, async {
        let f = fixture("<span>Hamburgefonstiv</span>", NOOP).await;
        f.open("/").await.unwrap();
        evaluate_promise(&f.page(), "document.body.getBoundingClientRect().width").await;
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
    assert_eq!(list(), before);
    assert_eq!(
        before,
        [
            "LICENSE",
            "LiberationMono-Bold.ttf",
            "LiberationMono-Regular.ttf",
            "LiberationSans-Bold.ttf",
            "LiberationSans-Regular.ttf",
            "README"
        ]
    );
}

/// A test whose hang guard fires while the body of `Fixture::run` is pending: the run future is dropped.
/// Chrome must still be gone (`Drop` kills it), so a cancelled test leaves no browser behind. The cancel
/// is a `select!` on a channel the body signals once the page is open (no clock picks the branch).
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_cancelled_run_leaves_no_chrome_running() {
    let f = tokio::time::timeout(
        GUARD,
        wardenlens_e2e::Fixture::start(
            wardenlens_e2e::World::new(),
            common::page("<p>x</p>", NOOP),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    let pid = f.browser().pid();
    let dir = f.browser().dir().to_path_buf();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let run = f.run(async move |f| {
        f.open("/").await.unwrap();
        tx.send(()).unwrap();
        std::future::pending::<()>().await;
    });
    let cancelled = tokio::time::timeout(GUARD, async {
        tokio::select! {
            _ = run => false,
            _ = rx => true,
        }
    })
    .await
    .unwrap();
    assert!(cancelled);
    // The pidfd kill in `Drop` is sent synchronously; the exit is the kernel's. A generous hang guard only.
    let began = std::time::Instant::now();
    let gone = loop {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        let proc_state = stat
            .rsplit(')')
            .next()
            .unwrap_or("")
            .trim_start()
            .chars()
            .next();
        if stat.is_empty() || proc_state == Some('Z') || proc_state == Some('X') {
            break true;
        }
        if began.elapsed() > GUARD {
            break false;
        }
        tokio::task::yield_now().await;
    };
    assert!(gone, "chrome {pid} still runs after the run was cancelled");
    // The directory is documented as left for the next run's cleanup: remove it here.
    let _ = std::fs::remove_dir_all(&dir);
}

/// A guard held across an `await` of the body whose `Drop` asserts it was finished, the usual way: not
/// while the thread is already panicking (so it never turns a failure into an abort).
struct MustFinish;

impl Drop for MustFinish {
    fn drop(&mut self) {
        assert!(std::thread::panicking(), "MustFinish dropped unfinished");
    }
}

/// The body panics while it holds such a guard. Without the runner the guard drops during the unwind and
/// stays quiet. With it, the end of the test must still run and the **first** panic must be the one that
/// is raised.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_body_local_dropped_after_the_panic_does_not_skip_the_teardown_or_replace_the_panic() {
    tokio::time::timeout(GUARD, async {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(None));
        let slot = seen.clone();
        let task = tokio::spawn(async move {
            let f = wardenlens_e2e::Fixture::start(
                wardenlens_e2e::World::new(),
                common::page("<p>x</p>", NOOP),
            )
            .await
            .unwrap();
            f.run(async move |f| {
                let _guard = MustFinish;
                f.open("/").await.unwrap();
                *slot.lock().unwrap() = Some((f.browser().dir().to_path_buf(), f.browser().pid()));
                panic!("the body failed");
            })
            .await
        });
        let join = task.await.unwrap_err();
        let (dir, pid) = seen.lock().unwrap().clone().unwrap();
        let dir_gone = !dir.exists();
        let _ = std::fs::remove_dir_all(&dir);
        let payload = join.into_panic();
        let msg = payload
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| payload.downcast_ref::<String>().cloned());
        assert_eq!(
            (msg.as_deref(), dir_gone),
            (Some("the body failed"), true),
            "(the raised panic, the browser directory deleted); chrome pid {pid}"
        );
    })
    .await
    .unwrap();
}

/// A navigation that runs concurrently with `advance`: whatever the interleaving, once both are done the
/// new document shows the new instant (the add-then-remove order), and a later reload agrees.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_navigation_concurrent_with_advance_ends_at_the_new_instant() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<p>x</p>", NOOP).await;
        f.open("/").await.unwrap();
        let (nav, adv) = tokio::join!(f.open("/?n=1"), f.advance(Duration::from_secs(3600)));
        nav.unwrap();
        adv.unwrap();
        let moved = json!(START_UNIX_MS + 3_600_000);
        let page = f.page();
        assert_eq!(evaluate_promise(&page, "Date.now()").await, moved);
        assert_eq!(
            evaluate_promise(&page, "performance.timeOrigin").await,
            moved
        );
        f.open("/?n=2").await.unwrap();
        assert_eq!(evaluate_promise(&page, "Date.now()").await, moved);
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// Many advances (the script identifiers pass 9 -> 10 and beyond): each one is seen by the current
/// document, a new document and an iframe made before it.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn twelve_advances_are_each_followed_by_the_page_a_reload_and_a_frame() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<p>x</p>", NOOP).await;
        f.open("/").await.unwrap();
        let page = f.page();
        let mk = "(() => { const e = document.createElement('iframe'); e.id = 'f'; document.body.appendChild(e); return true; })()";
        evaluate_promise(&page, mk).await;
        for i in 1..=12_i64 {
            f.advance(Duration::from_millis(1)).await.unwrap();
            let want = json!(START_UNIX_MS + i);
            let v = evaluate_promise(
                &page,
                "({ now: Date.now(), frame: document.querySelector('#f').contentWindow.Date.now() })",
            )
            .await;
            assert_eq!((v["now"].clone(), v["frame"].clone()), (want.clone(), want.clone()), "advance {i}");
            if i % 4 == 0 {
                f.open("/").await.unwrap();
                assert_eq!(evaluate_promise(&page, "Date.now()").await, want, "reload after {i}");
                evaluate_promise(&page, mk).await;
            }
        }
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}
