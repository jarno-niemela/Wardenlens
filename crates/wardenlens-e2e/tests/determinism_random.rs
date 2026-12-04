//! ADR 0011 section 5 "Random" (#471): `Math.random`, `crypto.getRandomValues` and `crypto.randomUUID` are
//! one seeded generator per document, so a test draws the same values on every run.
//!
//! Needs a Chrome, so every test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{GUARD, evaluate_promise, fixture};
use serde_json::{Value, json};

/// A fixed draw: ten `Math.random` values, a 16-byte and a 6-byte (offset view) fill, three UUIDs.
const DRAW: &str = r"(() => {
  const out = {};
  out.random = [];
  for (let i = 0; i < 10; i++) { out.random.push(Math.random()); }
  const a = new Uint8Array(16);
  const r = crypto.getRandomValues(a);
  out.sameArray = r === a;
  out.bytes = Array.from(a);
  const buf = new Uint8Array(32);
  crypto.getRandomValues(new Uint8Array(buf.buffer, 8, 6));
  out.view = Array.from(buf);
  out.words = Array.from(crypto.getRandomValues(new Uint32Array(3)));
  out.uuids = [crypto.randomUUID(), crypto.randomUUID(), crypto.randomUUID()];
  return out;
})()";

/// The same draw after the page poisoned the intrinsics (a poison like `determinism_clock.rs`'s, plus what
/// the generator uses: `Math.imul`, the typed-array getters). The views are made before the poison, because
/// making them needs the poisoned getters; what is poisoned is what the shim itself would have to use.
fn draw_expression(poison: bool) -> String {
    // The poison is applied, then the draw runs in the same expression, so the draw sees the poison.
    if !poison {
        return DRAW.to_owned();
    }
    r"(() => {
  const nd = (get, set) => { const d = Object.create(null); d.get = get; d.set = set; d.configurable = true; return d; };
  const defineProperty = Object.defineProperty;
  const fill = (a) => crypto.getRandomValues(a);
  const a = new Uint8Array(16);
  const buf = new Uint8Array(32);
  const vw = new Uint8Array(buf.buffer, 8, 6);
  const u32 = new Uint32Array(3);
  // Own elements first: an assignment to an existing own element never reaches the poisoned setter.
  const random = new Array(10).fill(0);
  const bytes = new Array(16).fill(0);
  const view = new Array(32).fill(0);
  const mr = Math.random.bind(Math);
  const uuid = crypto.randomUUID.bind(crypto);
  const grv = crypto.getRandomValues.bind(crypto);
  for (const k of ['value', 'get', 'set', 'writable', 'enumerable', 'configurable']) {
    defineProperty(Object.prototype, k, nd(() => { throw new Error('poisoned ' + k); }, () => { throw new Error('poisoned set ' + k); }));
  }
  defineProperty(Array.prototype, 0, nd(() => { throw new Error('poisoned 0'); }, () => {}));
  Reflect.apply = () => { throw new Error('poisoned apply'); };
  Reflect.construct = () => { throw new Error('poisoned construct'); };
  Function.prototype.apply = () => { throw new Error('poisoned fn apply'); };
  Function.prototype.call = () => { throw new Error('poisoned fn call'); };
  Math.imul = () => 0;
  defineProperty(Object.getPrototypeOf(Uint8Array).prototype, 'length', nd(() => 0, () => {}));
  defineProperty(Object.getPrototypeOf(Uint8Array).prototype, 'buffer', nd(() => { throw new Error('poisoned buffer'); }, () => {}));
  for (let i = 0; i < 10; i++) { random[i] = mr(); }
  const r = fill(a);
  for (let i = 0; i < 16; i++) { bytes[i] = a[i]; }
  grv(vw);
  for (let i = 0; i < 32; i++) { view[i] = buf[i]; }
  const w = grv(u32);
  const words = [w[0], w[1], w[2]];
  const uuids = [uuid(), uuid(), uuid()];
  // Lift only the poison that would trip the test's own serialisation; the draw has been made.
  for (const k of ['value', 'get', 'set', 'writable', 'enumerable', 'configurable']) { delete Object.prototype[k]; }
  delete Array.prototype[0];
  return JSON.stringify({ random, sameArray: r === a, bytes, view, words, uuids });
})()"
        .to_owned()
}

async fn draw(f: &wardenlens_e2e::Fixture) -> Value {
    evaluate_promise(&f.page(), DRAW).await
}

fn is_v4_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    s.len() == 36
        && [8, 13, 18, 23].iter().all(|&i| b[i] == b'-')
        && b[14] == b'4'
        && matches!(b[19], b'8' | b'9' | b'a' | b'b')
        && s.bytes().enumerate().all(|(i, c)| {
            [8, 13, 18, 23].contains(&i) || c.is_ascii_digit() || (b'a'..=b'f').contains(&c)
        })
}

fn shape_is_right(d: &Value) {
    let random: Vec<f64> = d["random"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_f64().unwrap())
        .collect();
    assert_eq!(random.len(), 10);
    assert!(random.iter().all(|r| (0.0..1.0).contains(r)), "{random:?}");
    let mut sorted = random.clone();
    sorted.sort_by(f64::total_cmp);
    sorted.dedup();
    assert_eq!(sorted.len(), 10, "ten different values: {random:?}");
    assert_eq!(d["sameArray"], true, "getRandomValues returns its argument");
    let bytes: Vec<u64> = d["bytes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().unwrap())
        .collect();
    assert_eq!(bytes.len(), 16);
    assert!(bytes.iter().any(|b| *b != 0), "{bytes:?}");
    // The fill of a view touches exactly the view: bytes 8..14 of 32.
    let view: Vec<u64> = d["view"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().unwrap())
        .collect();
    assert_eq!(view.len(), 32);
    for (i, b) in view.iter().enumerate() {
        if !(8..14).contains(&i) {
            assert_eq!(*b, 0, "byte {i} is outside the view");
        }
    }
    assert!(view[8..14].iter().any(|b| *b != 0), "{view:?}");
    let uuids: Vec<&str> = d["uuids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(uuids.iter().all(|u| is_v4_uuid(u)), "{uuids:?}");
    assert!(
        uuids[0] != uuids[1] && uuids[1] != uuids[2] && uuids[0] != uuids[2],
        "{uuids:?}"
    );
}

/// The first values of the seeded generator: **pinned**, because the screenshots of a page that shows a
/// random value depend on them. Changing the algorithm or the seed changes this and every such baseline.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn the_seeded_sequence_is_pinned() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<p>x</p>", "window.__done = Promise.resolve(1);").await;
        f.open("/").await.unwrap();
        let d = draw(&f).await;
        shape_is_right(&d);
        assert_eq!(d, expected_draw(), "the seeded sequence changed");
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// Deterministic per test: two different Chromes, and a second document of the same browser, draw exactly
/// the same values.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn two_browsers_and_two_documents_draw_the_same_values() {
    tokio::time::timeout(GUARD, async {
        let a = fixture("<p>x</p>", "window.__done = Promise.resolve(1);").await;
        a.open("/").await.unwrap();
        let first = draw(&a).await;
        a.open("/").await.unwrap();
        let second = draw(&a).await;
        a.finish().await.unwrap();
        let b = fixture("<p>x</p>", "window.__done = Promise.resolve(1);").await;
        b.open("/").await.unwrap();
        let third = draw(&b).await;
        b.finish().await.unwrap();
        assert_eq!(first, second, "a new document starts from the seed again");
        assert_eq!(first, third, "another browser draws the same");
        shape_is_right(&first);
    })
    .await
    .unwrap();
}

/// The generator continues across draws within one document (two draws differ), and the draw is not
/// affected by what a page does to the intrinsics after the document started.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_page_that_poisons_the_intrinsics_gets_the_same_values() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<p>x</p>", "window.__done = Promise.resolve(1);").await;
        f.open("/").await.unwrap();
        let again = draw(&f).await;
        let continued = draw(&f).await;
        assert_ne!(again, continued, "a second draw continues the sequence");
        f.open("/").await.unwrap();
        let text = evaluate_promise(&f.page(), &draw_expression(true)).await;
        let poisoned: Value = serde_json::from_str(text.as_str().unwrap()).unwrap();
        assert_eq!(poisoned, again);
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// The natives' own errors are kept: a non-integer array, a quota overflow, a wrong receiver and a
/// non-array argument throw what Chrome throws, and consume nothing from the sequence.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn the_native_argument_errors_are_kept() {
    tokio::time::timeout(GUARD, async {
        let f = fixture("<p>x</p>", "window.__done = Promise.resolve(1);").await;
        f.open("/").await.unwrap();
        let r = evaluate_promise(
            &f.page(),
            r"(() => {
              const name = (fn) => { try { fn(); return 'no error'; } catch (e) { return e.name; } };
              return {
                float: name(() => crypto.getRandomValues(new Float32Array(2))),
                dataView: name(() => crypto.getRandomValues(new DataView(new ArrayBuffer(4)))),
                quota: name(() => crypto.getRandomValues(new Uint8Array(65537))),
                max: name(() => crypto.getRandomValues(new Uint8Array(65536))),
                notArray: name(() => crypto.getRandomValues({})),
                noArgument: name(() => crypto.getRandomValues()),
                receiver: name(() => crypto.getRandomValues.call({}, new Uint8Array(1))),
                uuidReceiver: name(() => crypto.randomUUID.call({})),
                shape: [crypto.getRandomValues.name, crypto.getRandomValues.length, crypto.randomUUID.name, crypto.randomUUID.length, Math.random.name, Math.random.length],
              };
            })()",
        )
        .await;
        assert_eq!(
            r,
            json!({
                "float": "TypeMismatchError",
                "dataView": "TypeMismatchError",
                "quota": "QuotaExceededError",
                "max": "no error",
                "notArray": "TypeError",
                "noArgument": "TypeError",
                "receiver": "TypeError",
                "uuidReceiver": "TypeError",
                "shape": ["getRandomValues", 1, "randomUUID", 0, "random", 0]
            })
        );
        f.finish().await.unwrap();
    })
    .await
    .unwrap();
}

/// The draw of the seed [`RANDOM_SEED`](wardenlens_e2e) = 0x5741524E (`clock.rs`), measured.
fn expected_draw() -> Value {
    serde_json::from_str(
        r#"{
  "random": [0.13820281420392333, 0.680550626965763, 0.0278800821835139, 0.5159612355149913, 0.06176419509888498,
             0.9460889456499376, 0.9734680457155582, 0.12737324333475408, 0.837668082028158, 0.6284996697619496],
  "sameArray": true,
  "bytes": [183, 166, 64, 187, 53, 15, 191, 33, 121, 228, 107, 14, 54, 170, 240, 232],
  "view": [0, 0, 0, 0, 0, 0, 0, 0, 109, 147, 126, 250, 151, 125, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
  "words": [4134355869, 3727078494, 2632563783],
  "uuids": ["176ce13a-1b73-4149-9a26-c18dd9d0b64d", "aee6b15e-4d79-4668-bca5-e120d4e3bbd9", "1cfb5420-171d-4bce-a2d6-5e7bcb5dff93"]
}"#,
    )
    .unwrap()
}
