//! ADR 0011 section 4 "Clock" (#471): the page's time is the fake clock's instant, from every source the
//! harness freezes, and it follows `Fixture::advance`. The self-test reads every frozen source and asserts
//! that each equals the instant. Also: `performance.now()` is not frozen, the zone and locale are UTC and
//! `en-US`, and `File`/`Date` cannot be got round through `.constructor`.
//!
//! Needs a Chrome, so every test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use std::time::Duration;

use common::{GUARD, evaluate_promise, fixture};
use serde_json::{Value, json};
use wardenlens_e2e::{START_UNIX_MS, Session};

/// Every frozen source, read in the document of `session` (or in the same-origin iframe the page makes), as
/// numbers and strings. One expression, so every value is read in the same task.
const PROBE: &str = r"(async () => {
  const out = {};
  out.dateNow = Date.now();
  out.newDate = new Date().getTime();
  out.dateCall = Date();
  out.dateCallParses = new Date(Date()).getTime();
  out.dateArgs = new Date(86400000).getTime();
  out.dateUndefinedArg = String(new Date(undefined).getTime());
  out.dateUtc = Date.UTC(2020, 0, 1);
  out.dateParse = Date.parse('2020-01-01T00:00:00Z');
  out.timeOrigin = performance.timeOrigin;
  out.lastModified = document.lastModified;
  out.timingFields = ['navigationStart', 'fetchStart', 'requestStart', 'responseEnd', 'domInteractive', 'domComplete', 'loadEventStart', 'loadEventEnd'].map((k) => performance.timing[k]);
  out.timingJson = JSON.parse(JSON.stringify(performance)).timing.navigationStart;
  out.perfToJson = performance.toJSON().timeOrigin;
  out.timingZeros = ['redirectStart', 'redirectEnd', 'secureConnectionStart'].map((k) => performance.timing[k]);
  out.navAfterJson = performance.timing.navigationStart;
  out.navigationStart = performance.timing.navigationStart;
  out.fileDefault = new File([], 'x').lastModified;
  out.fileUndefined = new File([], 'x', { lastModified: undefined }).lastModified;
  out.fileExplicit = new File([], 'x', { lastModified: 5, type: 'text/plain' }).lastModified;
  out.fileType = new File([], 'x', { type: 'text/plain' }).type;
  out.fileViaConstructor = new (new File([], 'x').constructor)([], 'y').lastModified;
  out.fileProtoConstructorIsFile = File.prototype.constructor === File;
  out.fileInstance = new File([], 'x') instanceof File;
  out.fileNeedsNew = (() => { try { File([], 'x'); return 'no error'; } catch (e) { return e.constructor === TypeError; } })();
  out.fileNeedsTwoArgs = (() => { try { new File([]); return 'no error'; } catch (e) { return e.constructor === TypeError; } })();
  out.dateProtoConstructorIsDate = Date.prototype.constructor === Date;
  out.dateInstanceConstructorIsDate = new Date().constructor === Date;
  out.dateProtoOfDate = Object.getPrototypeOf(Date) === Function.prototype;
  out.fileProtoOfFile = Object.getPrototypeOf(File) === Function.prototype;
  out.dateShape = [Date.name, Date.length, Date.now.name, Date.now.length, File.name, File.length];
  out.intlFormat = new Intl.DateTimeFormat('en-US', { dateStyle: 'medium', timeStyle: 'medium' }).format();
  out.intlFormatExplicit = new Intl.DateTimeFormat('en-US', { dateStyle: 'medium', timeStyle: 'medium' }).format(new Date(Date.now()));
  out.intlFormatDefault = new Intl.DateTimeFormat().format();
  out.intlFormatUndefined = new Intl.DateTimeFormat('en-US', { dateStyle: 'medium', timeStyle: 'medium' }).format(undefined);
  out.intlParts = new Intl.DateTimeFormat('en-US', { dateStyle: 'medium', timeStyle: 'medium' }).formatToParts().map((p) => p.value).join('');
  out.intlPartsExplicit = new Intl.DateTimeFormat('en-US', { dateStyle: 'medium', timeStyle: 'medium', timeZone: 'UTC' }).formatToParts(new Date(0)).map((p) => p.value).join('');
  out.intlFormatIsStable = (() => { const f = new Intl.DateTimeFormat(); return f.format === f.format; })();
  out.intlFormatOfDate = new Intl.DateTimeFormat('en-US', { timeZone: 'UTC' }).format(new Date(0));
  out.timeZone = Intl.DateTimeFormat().resolvedOptions().timeZone;
  out.locale = Intl.DateTimeFormat().resolvedOptions().locale;
  out.language = navigator.language;
  out.offset = new Date(0).getTimezoneOffset();
  out.hasTemporal = typeof Temporal === 'object';
  if (out.hasTemporal) {
    out.temporalInstant = Temporal.Now.instant().epochMilliseconds;
    out.temporalDateTime = Temporal.Now.plainDateTimeISO().toString();
    out.temporalDate = Temporal.Now.plainDateISO().toString();
    out.temporalTime = Temporal.Now.plainTimeISO().toString();
    out.temporalZoned = Temporal.Now.zonedDateTimeISO().epochMilliseconds;
    out.temporalZonedTokyo = Temporal.Now.zonedDateTimeISO('Asia/Tokyo').toString();
    out.temporalZone = Temporal.Now.timeZoneId();
  }
  // performance.now() is real: not negative, and it rises within a bounded poll after each of two animation
  // frames. The frozen sources do not move meanwhile. Why a poll: the first step, from the `Runtime.evaluate`
  // read to the next frame, can collapse under load to under the 0.1 ms the clock is coarsened to, so the
  // two readings are equal. (It is not two frame callbacks in one tick.) So each step waits for a frame and
  // then polls, at most 100 times (each `setTimeout(1)` turn is at least 1 ms, Chrome clamps nested ones to
  // 4 ms: a bound of about 0.4 s a step, far above the 0.1 ms tick, and a frozen clock fails well inside the
  // 20 s CDP command timeout). A poll that runs out returns `prev`, so a clock that never rises is `false`.
  // This proves the clock rises within a bounded poll after each frame, NOT strictly increasing across
  // two frames: a clock whose ticks are coarser than a frame but finer than the poll window (at least
  // 100 x 1 ms, about 100 ms; about 0.4 s at Chrome's 4 ms nested-timer clamp) passes. A clock with a 1 s
  // step passes only by chance, when a tick boundary falls inside both windows, and is otherwise reported.
  // That is acceptable here: this test pins that the harness did not freeze `performance.now`, and the `wait.js` deadlines still work, they are pinned by
  // `determinism_waits`. The `requestAnimationFrame` await is therefore not killable (removing it changes
  // nothing the poll proves); it stays so the reading is taken after a frame, as the page's own code does.
  const advance = async (prev) => {
    await new Promise((r) => requestAnimationFrame(r));
    for (let i = 0; i < 100; i++) {
      const t = performance.now();
      if (t > prev) return t;
      await new Promise((r) => setTimeout(r, 1));
    }
    return prev;
  };
  const p0 = performance.now();
  const p1 = await advance(p0);
  const p2 = await advance(p1);
  out.perfNow = [p0 >= 0, p1 > p0, p2 > p1];
  out.dateNowAfterFrames = Date.now();
  out.timeOriginAfterFrames = performance.timeOrigin;
  return out;
})()";

/// The same, read inside a same-origin `about:blank` iframe the page creates, and in one that was created
/// before an `advance`.
const IFRAME_SETUP: &str = "(() => { const f = document.createElement('iframe'); f.id = 'f1'; document.body.appendChild(f); return true; })()";
const IFRAME_PROBE: &str = "(() => { const w = document.querySelector('#f1').contentWindow; return { dateNow: w.Date.now(), newDate: new w.Date().getTime(), timeOrigin: w.performance.timeOrigin, file: new w.File([], 'x').lastModified, fileCtor: new (new w.File([], 'x').constructor)([], 'y').lastModified }; })()";

fn text_at(ms: i64) -> (&'static str, &'static str, &'static str, &'static str) {
    // The instants these tests use: START (2026-01-15T12:00:00Z) and START + 1 h and + 1 day 2 h 3 min 4 s.
    match ms {
        1_768_478_400_000 => (
            "Thu Jan 15 2026 12:00:00 GMT+0000 (Coordinated Universal Time)",
            "Jan 15, 2026, 12:00:00 PM",
            "2026-01-15T12:00:00",
            "01/15/2026 12:00:00",
        ),
        1_768_482_000_000 => (
            "Thu Jan 15 2026 13:00:00 GMT+0000 (Coordinated Universal Time)",
            "Jan 15, 2026, 1:00:00 PM",
            "2026-01-15T13:00:00",
            "01/15/2026 13:00:00",
        ),
        other => panic!("no expected text for {other}"),
    }
}

/// The `performance.timing` fields of `p`.
fn assert_timing_at(p: &Value, ms: i64, who: &str) {
    // Every `performance.timing` field is the instant plus the real offset: the first is the instant, the
    // others are not before it and within a minute of it (0 is a field the browser has not set yet).
    let fields: Vec<i64> = p["timingFields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_i64().unwrap())
        .collect();
    assert_eq!(fields.first(), Some(&ms), "{who}: navigationStart");
    // A plain HTTP page with no redirect and no TLS: these were never set, and stay 0 (a
    // frozen instant must not turn "not available" into a date).
    assert_eq!(
        p["timingZeros"],
        json!([0, 0, 0]),
        "{who}: fields the browser did not set"
    );
    for (i, t) in fields.iter().enumerate() {
        assert!(
            *t == 0 || (ms..=ms.saturating_add(60_000)).contains(t),
            "{who}: timing field {i} = {t}"
        );
    }
}

/// Asserts that every frozen source of `p` is the instant `ms`.
fn assert_frozen_at(p: &Value, ms: i64, who: &str) {
    let (date_text, intl_text, plain, last_modified) = text_at(ms);
    // CDP answers an integral double as a JSON integer: the comparison is exact.
    let n = |k: &str| p[k].clone();
    let ms_f = json!(ms);
    for k in [
        "dateNow",
        "newDate",
        "dateCallParses",
        "timeOrigin",
        "navigationStart",
        "fileDefault",
        "fileUndefined",
        "fileViaConstructor",
        "dateNowAfterFrames",
        "timeOriginAfterFrames",
    ] {
        assert_eq!(n(k), ms_f, "{who}: {k}");
    }
    assert_eq!(p["dateCall"], date_text, "{who}: Date()");
    assert_eq!(
        p["lastModified"], last_modified,
        "{who}: document.lastModified"
    );
    assert_eq!(
        p["timingJson"], ms_f,
        "{who}: JSON.stringify(performance).timing"
    );
    assert_eq!(
        p["perfToJson"], ms_f,
        "{who}: performance.toJSON().timeOrigin"
    );
    assert_eq!(
        p["navAfterJson"], ms_f,
        "{who}: serialising performance must not change what the live timing object says"
    );
    assert_timing_at(p, ms, who);
    for k in [
        "intlFormat",
        "intlFormatExplicit",
        "intlFormatUndefined",
        "intlParts",
    ] {
        assert_eq!(p[k], intl_text, "{who}: {k}");
    }
    assert_eq!(p["intlFormatDefault"], "1/15/2026", "{who}: Intl default");
    // `Temporal` ships in the Chrome this harness requires; a Chrome without it must not pass silently.
    assert_eq!(p["hasTemporal"], true, "{who}: this Chrome has no Temporal");
    {
        assert_eq!(n("temporalInstant"), ms_f, "{who}: Temporal.Now.instant");
        assert_eq!(
            n("temporalZoned"),
            ms_f,
            "{who}: Temporal.Now.zonedDateTimeISO"
        );
        assert_eq!(p["temporalDateTime"], plain, "{who}: plainDateTimeISO");
        assert_eq!(p["temporalDate"], "2026-01-15", "{who}: plainDateISO");
        assert_eq!(
            p["temporalTime"],
            &plain["2026-01-15T".len()..],
            "{who}: plainTimeISO"
        );
        assert_eq!(
            p["temporalZonedTokyo"],
            format!(
                "{}+09:00[Asia/Tokyo]",
                plain.replace("T12", "T21").replace("T13", "T22")
            ),
            "{who}: an explicit zone"
        );
        assert_eq!(p["temporalZone"], "UTC", "{who}: timeZoneId");
    }
}

/// The clock script is hygienic: a page that poisons the intrinsics before it reads time (descriptor
/// keys on `Object.prototype`, an index setter on `Array.prototype`, `Reflect`, `Function.prototype`,
/// `WeakMap`, `Symbol.for`, `Object.defineProperty`) cannot make a frozen source show another instant. The
/// poison runs **after** the document started, so it can only hit what the script did not capture.
const POISON: &str = r"(() => {
  // Null-prototyped descriptors: this script's own `defineProperty` calls must survive its own poison.
  const nd = (get, set) => { const d = Object.create(null); d.get = get; d.set = set; d.configurable = true; return d; };
  const defineProperty = Object.defineProperty;
  for (const k of ['value', 'get', 'set', 'writable', 'enumerable', 'configurable']) {
    defineProperty(Object.prototype, k, nd(() => { throw new Error('poisoned ' + k); }, () => { throw new Error('poisoned set ' + k); }));
  }
  defineProperty(Array.prototype, 0, nd(() => { throw new Error('poisoned 0'); }, () => {}));
  Reflect.apply = () => { throw new Error('poisoned apply'); };
  Reflect.construct = () => { throw new Error('poisoned construct'); };
  Function.prototype.apply = () => { throw new Error('poisoned fn apply'); };
  Function.prototype.call = () => { throw new Error('poisoned fn call'); };
  Function.prototype.bind = () => { throw new Error('poisoned fn bind'); };
  Object.defineProperty = () => { throw new Error('poisoned defineProperty'); };
  Object.getOwnPropertyDescriptor = () => { throw new Error('poisoned gopd'); };
  Object.create = () => { throw new Error('poisoned create'); };
  WeakMap.prototype.get = () => { throw new Error('poisoned wm'); };
  WeakMap.prototype.set = () => { throw new Error('poisoned wm'); };
  Symbol.for = () => { throw new Error('poisoned Symbol.for'); };
  Array.prototype.push = () => { throw new Error('poisoned push'); };
  return true;
})()";

/// Everything that is not a source of the instant: the replacements behave as the originals.
fn assert_replacements_behave(p: &Value, who: &str) {
    assert_eq!(p["dateArgs"], 86_400_000, "{who}: new Date(n)");
    assert_eq!(
        p["dateUndefinedArg"], "NaN",
        "{who}: new Date(undefined) is invalid, not now"
    );
    assert_eq!(p["dateUtc"], 1_577_836_800_000_i64, "{who}: Date.UTC");
    assert_eq!(p["dateParse"], 1_577_836_800_000_i64, "{who}: Date.parse");
    assert_eq!(
        p["fileExplicit"], 5,
        "{who}: an explicit lastModified is kept"
    );
    assert_eq!(
        p["fileType"], "text/plain",
        "{who}: the other options pass through"
    );
    for k in [
        "fileProtoConstructorIsFile",
        "fileInstance",
        "fileNeedsNew",
        "fileNeedsTwoArgs",
        "dateProtoConstructorIsDate",
        "dateInstanceConstructorIsDate",
        "dateProtoOfDate",
        "fileProtoOfFile",
        "intlFormatIsStable",
    ] {
        assert_eq!(p[k], true, "{who}: {k}");
    }
    assert_eq!(
        p["dateShape"],
        json!(["Date", 7, "now", 0, "File", 2]),
        "{who}"
    );
    assert_eq!(
        p["intlPartsExplicit"], "Jan 1, 1970, 12:00:00 AM",
        "{who}: formatToParts with an explicit date"
    );
    assert_eq!(
        p["intlFormatOfDate"], "1/1/1970",
        "{who}: an explicit date is formatted as given"
    );
    assert_eq!(p["timeZone"], "UTC", "{who}");
    assert_eq!(p["locale"], "en-US", "{who}");
    assert_eq!(p["language"], "en-US", "{who}");
    assert_eq!(p["offset"], 0, "{who}");
    assert_eq!(
        p["perfNow"],
        json!([true, true, true]),
        "{who}: performance.now moves"
    );
}

async fn probe(s: &Session) -> Value {
    evaluate_promise(s, PROBE).await
}

async fn iframe_probe(s: &Session) -> Value {
    evaluate_promise(s, IFRAME_PROBE).await
}

fn assert_iframe_at(p: &Value, ms: i64, who: &str) {
    for k in ["dateNow", "newDate", "timeOrigin", "file", "fileCtor"] {
        assert_eq!(p[k], json!(ms), "{who} iframe: {k}");
    }
}

/// The self-test: at the start instant, every frozen source equals it, in the page and in a same-origin
/// iframe.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn every_frozen_source_equals_the_instant() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<p id=\"p\">x</p>", "window.__done = Promise.resolve(1);").await;
        f.open("/").await.unwrap();
        let page = f.page();
        let p = probe(&page).await;
        assert_frozen_at(&p, START_UNIX_MS, "the page");
        assert_replacements_behave(&p, "the page");
        evaluate_promise(&page, IFRAME_SETUP).await;
        assert_iframe_at(&iframe_probe(&page).await, START_UNIX_MS, "the page's");
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// `Fixture::advance` moves the page with the world: the current document, a document that is loaded
/// afterwards (the replaced init script, not the stale one) and a frame created before the advance.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn the_page_clock_follows_advance_in_the_current_document_a_new_one_and_a_frame() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<p id=\"p\">x</p>", "window.__done = Promise.resolve(1);").await;
        f.open("/").await.unwrap();
        let page = f.page();
        evaluate_promise(&page, IFRAME_SETUP).await;
        assert_eq!(f.world().now().as_unix_millis(), START_UNIX_MS);

        f.advance(Duration::from_secs(3600)).await.unwrap();
        let moved = START_UNIX_MS + 3_600_000;
        assert_eq!(f.world().now().as_unix_millis(), moved);
        let p = probe(&page).await;
        assert_frozen_at(&p, moved, "the current document after advance");
        assert_replacements_behave(&p, "the current document after advance");
        assert_iframe_at(&iframe_probe(&page).await, moved, "the current document's");

        // A new document runs the replaced script: the new instant, not the old one, and not both.
        f.open("/").await.unwrap();
        let p = probe(&page).await;
        assert_frozen_at(&p, moved, "a document loaded after advance");
        evaluate_promise(&page, IFRAME_SETUP).await;
        assert_iframe_at(&iframe_probe(&page).await, moved, "the new document's");
        // (That a zero advance sends no command is pinned by `clock::tests::an_unchanged_instant_sends_nothing`.)
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// A page that poisons the intrinsics cannot move a frozen source: the script captured what it uses at the
/// start of the document.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_page_that_poisons_the_intrinsics_cannot_move_the_clock() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<p id=\"p\">x</p>", "window.__done = Promise.resolve(1);").await;
        f.open("/").await.unwrap();
        let page = f.page();
        evaluate_promise(&page, IFRAME_SETUP).await;
        evaluate_promise(&page, POISON).await;
        // The probe itself uses `Array.prototype.map`/`join` and object literals: only what poison it
        // cannot survive is left out, so it reads the sources directly.
        let direct = evaluate_promise(
            &page,
            "({ now: Date.now(), made: new Date().getTime(), origin: performance.timeOrigin, file: new File([], 'x').lastModified, fileCtor: new (new File([], 'x').constructor)([], 'y').lastModified, intl: new Intl.DateTimeFormat('en-US', { timeZone: 'UTC' }).format() })",
        )
        .await;
        for k in ["now", "made", "origin", "file", "fileCtor"] {
            assert_eq!(direct[k], json!(START_UNIX_MS), "{k}");
        }
        assert_eq!(direct["intl"], "1/15/2026");
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// A world that was advanced before the browser started: the page starts at the world's instant, not at
/// the start constant.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_page_starts_at_the_worlds_instant_when_the_world_was_advanced_first() {
    tokio::time::timeout(GUARD, async {
        let world = wardenlens_e2e::World::new();
        world.advance(Duration::from_secs(3600));
        let f = wardenlens_e2e::Fixture::start(
            world,
            common::page("<p>x</p>", "window.__done = Promise.resolve(1);"),
        )
        .await
        .unwrap();
        f.open("/").await.unwrap();
        let p = probe(&f.page()).await;
        assert_frozen_at(&p, START_UNIX_MS + 3_600_000, "a page of an advanced world");
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}
