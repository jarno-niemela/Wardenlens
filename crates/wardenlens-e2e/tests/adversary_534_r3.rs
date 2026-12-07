//! Adversary round 3 for #534 (the one-frame `pushState` workaround in Root): clicks on the current section
//! after back and forward, a long walk of clicks, backs and forwards checked against a model of the browser's
//! history, and the guard's login round trip. The assertions read `location` and `history.length`, each read three
//! animation frames after the step so that a late (workaround) push is counted.
//!
//! Needs a Chrome and a built bundle (`scripts/ui-build`), so every test is `#[ignore]`d. Loopback only.

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "the history model's small counters; helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::GUARD;
use serde_json::json;
use wardenlens_e2e::{Fixture, World, password};

const USER: &str = "viewer-1";
const ROOTS: [&str; 5] = ["live", "recent", "archive", "cameras", "settings"];

fn ready_is(value: &str) -> String {
    format!(
        "document.documentElement.getAttribute('data-wl-ready') === {}",
        serde_json::to_string(value).unwrap()
    )
}

async fn fill_login_and_submit(f: &Fixture) {
    let set = format!(
        "(() => {{ const set = (id, v) => {{ const e = document.getElementById(id); e.value = v; e.dispatchEvent(new Event('input', {{ bubbles: true }})); }}; set('login-username', {}); set('login-password', {}); document.getElementById('login-form').requestSubmit(); return true; }})()",
        serde_json::to_string(USER).unwrap(),
        serde_json::to_string(password()).unwrap()
    );
    f.page().evaluate(&set).await.unwrap();
}

async fn sign_in(f: &Fixture) {
    f.open("/login").await.unwrap();
    f.wait_for(&ready_is("login")).await.unwrap();
    fill_login_and_submit(f).await;
    shown(f, "live").await;
}

fn link(root: &str) -> String {
    format!("document.querySelector('nav.nav a[href=\"/{root}\"]')")
}

async fn start() -> Fixture {
    let world = World::new()
        .with_user(USER, wardenlens_core::user::Role::Viewer)
        .unwrap();
    Fixture::start(world, wardenlens_e2e::dist::load_default().unwrap())
        .await
        .unwrap()
}

async fn click(f: &Fixture, root: &str) {
    f.page()
        .evaluate(&format!("{}.click()", link(root)))
        .await
        .unwrap();
}

async fn shown(f: &Fixture, root: &str) {
    f.wait_for(&format!(
        "location.pathname === {} && {} && {}.getAttribute('aria-current') === 'page'",
        json!(format!("/{root}")),
        ready_is(root),
        link(root)
    ))
    .await
    .unwrap_or_else(|e| panic!("/{root} never shown with its address bar: {e}"));
}

/// `history.length`, read three animation frames from now (the workaround pushes one frame after the path changes).
async fn settled_history_length(f: &Fixture) -> u64 {
    f.page()
        .evaluate_awaited(
            "new Promise(r => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(() => r(history.length)))))",
        )
        .await
        .unwrap()
        .as_u64()
        .unwrap()
}

async fn path(f: &Fixture) -> String {
    f.page()
        .evaluate("location.pathname")
        .await
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

/// After back then forward, clicking the section already shown (its link is `aria-current`) must not add a
/// history entry: a same-URL link navigation replaces in a browser, and the router does not push it either when
/// its stack is in step. Then back must leave the section.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #553 wires gate-ui"]
async fn after_back_and_forward_clicking_the_current_section_adds_no_history_entry() {
    tokio::time::timeout(GUARD, async {
        start()
            .await
            .run(async |f| {
                sign_in(f).await;
                click(f, "archive").await;
                shown(f, "archive").await;
                f.page().evaluate("history.back()").await.unwrap();
                shown(f, "live").await;
                f.page().evaluate("history.forward()").await.unwrap();
                shown(f, "archive").await;
                let before = settled_history_length(f).await;
                click(f, "archive").await;
                shown(f, "archive").await;
                let after = settled_history_length(f).await;
                assert_eq!(
                    after,
                    before,
                    "clicking the current section after back+forward added {} history entries",
                    after.saturating_sub(before)
                );
                f.page().evaluate("history.back()").await.unwrap();
                shown(f, "live").await;
            })
            .await
            .unwrap();
    })
    .await
    .unwrap();
}

/// Same as above with no back and forward at all: clicking the current section adds no entry (control).
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #553 wires gate-ui"]
async fn clicking_the_current_section_adds_no_history_entry() {
    tokio::time::timeout(GUARD, async {
        start()
            .await
            .run(async |f| {
                sign_in(f).await;
                click(f, "archive").await;
                shown(f, "archive").await;
                let before = settled_history_length(f).await;
                click(f, "archive").await;
                shown(f, "archive").await;
                assert_eq!(settled_history_length(f).await, before);
            })
            .await
            .unwrap();
    })
    .await
    .unwrap();
}

#[derive(Debug, Clone, Copy)]
enum Step {
    Click(&'static str),
    Back,
    Forward,
}

/// The browser's session history as a user expects it: a click on another section truncates the forward entries
/// and pushes one; a click on the shown section changes nothing; back and forward move the index.
struct Model {
    entries: Vec<&'static str>,
    index: usize,
}

impl Model {
    fn current(&self) -> &'static str {
        self.entries[self.index]
    }
    fn apply(&mut self, step: Step) {
        match step {
            Step::Click(root) if root == self.current() => {}
            Step::Click(root) => {
                self.entries.truncate(self.index + 1);
                self.entries.push(root);
                self.index += 1;
            }
            Step::Back => self.index -= 1,
            Step::Forward => self.index += 1,
        }
    }
}

/// A deterministic walk (an LCG, no clock): every step is checked against [`Model`] for the address bar, the
/// shown section and `history.length`. Back is never taken past the first signed-in entry.
fn walk(len: usize, mut seed: u64, other_sections_only: bool) -> Vec<Step> {
    let mut model = Model {
        entries: vec!["live"],
        index: 0,
    };
    let mut steps = Vec::with_capacity(len);
    while steps.len() < len {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let pick = (seed >> 33) % 10;
        let step = match pick {
            0..=2 if model.index > 0 => Step::Back,
            3..=4 if model.index + 1 < model.entries.len() => Step::Forward,
            _ => {
                let root = ROOTS[usize::try_from((seed >> 40) % 5).unwrap()];
                if other_sections_only && root == model.current() {
                    continue;
                }
                Step::Click(root)
            }
        };
        model.apply(step);
        steps.push(step);
    }
    steps
}

async fn check_walk(seed: u64, other_sections_only: bool) {
    tokio::time::timeout(GUARD * 3, async {
        start()
            .await
            .run(async |f| {
                sign_in(f).await;
                let base = settled_history_length(f).await;
                let mut model = Model {
                    entries: vec!["live"],
                    index: 0,
                };
                for (n, step) in walk(30, seed, other_sections_only).into_iter().enumerate() {
                    match step {
                        Step::Click(root) => click(f, root).await,
                        Step::Back => {
                            f.page().evaluate("history.back()").await.unwrap();
                        }
                        Step::Forward => {
                            f.page().evaluate("history.forward()").await.unwrap();
                        }
                    }
                    model.apply(step);
                    let want = model.current();
                    f.wait_for(&format!(
                        "location.pathname === {} && {} && {}.getAttribute('aria-current') === 'page'",
                        json!(format!("/{want}")),
                        ready_is(want),
                        link(want)
                    ))
                    .await
                    .unwrap_or_else(|e| {
                        panic!("seed {seed} step {n} {step:?}: expected /{want} (model {:?} @ {}): {e}", model.entries, model.index)
                    });
                    let len = settled_history_length(f).await;
                    let want_len = base - 1 + u64::try_from(model.entries.len()).unwrap();
                    assert_eq!(
                        len, want_len,
                        "seed {seed} step {n} {step:?}: history.length {len}, model wants {want_len} (model {:?} @ {}, shown {})",
                        model.entries, model.index, path(f).await
                    );
                }
            })
            .await
            .unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #553 wires gate-ui"]
async fn a_long_walk_of_clicks_backs_and_forwards_matches_the_history_model_seed_1() {
    check_walk(1, false).await;
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #553 wires gate-ui"]
async fn a_long_walk_of_clicks_backs_and_forwards_matches_the_history_model_seed_534() {
    check_walk(534, false).await;
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #553 wires gate-ui"]
async fn a_long_walk_of_clicks_backs_and_forwards_matches_the_history_model_seed_77() {
    check_walk(77, false).await;
}

/// Anonymous at a section: the guard replaces it with login (and `?next=`), signing in replaces login with the
/// section. No entry is added on the way (the workaround must not push on the guard's replaces), and the
/// address bar has no query left.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #553 wires gate-ui"]
async fn the_login_round_trip_through_next_adds_no_history_entry() {
    tokio::time::timeout(GUARD, async {
        start()
            .await
            .run(async |f| {
                f.open("/archive").await.unwrap();
                f.wait_for(&format!(
                    "{} && location.pathname === '/login' && location.search === '?next=%2Farchive'",
                    ready_is("login")
                ))
                .await
                .unwrap();
                let before = settled_history_length(f).await;
                fill_login_and_submit(f).await;
                shown(f, "archive").await;
                f.wait_for("location.search === ''").await.unwrap();
                assert_eq!(settled_history_length(f).await, before);
                // Then a click and back return to the section, not to login.
                click(f, "cameras").await;
                shown(f, "cameras").await;
                assert_eq!(settled_history_length(f).await, before + 1);
                f.page().evaluate("history.back()").await.unwrap();
                shown(f, "archive").await;
            })
            .await
            .unwrap();
    })
    .await
    .unwrap();
}

/// The walks above with clicks on the shown section left out: only link navigations to another path, back and
/// forward. Every step must match the model.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #553 wires gate-ui"]
async fn a_long_walk_without_clicks_on_the_shown_section_matches_the_history_model() {
    for seed in [1, 77, 534, 2024, 9] {
        check_walk(seed, true).await;
    }
}
