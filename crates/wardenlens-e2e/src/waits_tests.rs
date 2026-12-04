//! Unit tests of `waits`, against a fake Chrome that answers what it is scripted to and records what it is
//! sent. What the waits do in a page is measured in Chrome (`tests/determinism_waits.rs`).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::*;
use crate::cdp::Cdp;
use crate::layers::Layers;
use crate::testkit::{Peer, ok, scripted_peer};

/// What one probe of the loop answers, and the state of the in-flight set when it does.
#[derive(Debug, Clone, Copy)]
struct Probe {
    ready: bool,
    fonts: bool,
    busy: bool,
}

const GOOD: Probe = Probe {
    ready: true,
    fonts: true,
    busy: false,
};
const NO_READY: Probe = Probe {
    ready: false,
    ..GOOD
};
const NO_FONTS: Probe = Probe {
    fonts: false,
    ..GOOD
};
const BUSY: Probe = Probe { busy: true, ..GOOD };

/// How the fake page answers.
struct Script {
    /// The probes in order; once they are used up every further probe is [`GOOD`].
    probes: Vec<Probe>,
    /// Leave the removal of the readiness attribute unanswered: the test answers it.
    hold_removal: bool,
    /// A method that fails with a protocol error.
    fail: Option<&'static str>,
    /// What the page says its size and scheme are (`None`: nothing known).
    page_view: Option<Value>,
    /// What `wait_for` answers (the value of the `Runtime.evaluate` result).
    wait_answer: Value,
}

impl Default for Script {
    fn default() -> Self {
        Self {
            probes: Vec::new(),
            hold_removal: false,
            fail: None,
            page_view: None,
            wait_answer: json!({"ok": true}),
        }
    }
}

struct Rig {
    cdp: Cdp,
    peer: Peer,
    layers: Layers,
    page: Session,
}

fn expression(cmd: &Value) -> &str {
    cmd["params"]["expression"].as_str().unwrap_or("")
}

fn is_removal(cmd: &Value) -> bool {
    cmd["method"] == "Runtime.evaluate" && expression(cmd).contains("removeAttribute")
}

fn is_view_probe(cmd: &Value) -> bool {
    cmd["method"] == "Runtime.evaluate" && expression(cmd).contains("innerWidth")
}

fn is_probe(cmd: &Value) -> bool {
    cmd["method"] == "Runtime.evaluate" && expression(cmd).contains("hasAttribute")
}

fn is_fonts_ready(cmd: &Value) -> bool {
    cmd["method"] == "Runtime.evaluate" && expression(cmd).contains("document.fonts.ready")
}

fn rig(script: Script) -> Rig {
    let layers = Layers::new();
    let probes = Arc::new(Mutex::new(VecDeque::from(script.probes)));
    let seen = Arc::new(Mutex::new(0_u32));
    let l = layers.clone();
    let (cdp, peer) = scripted_peer(move |cmd| {
        let method = cmd["method"].as_str().unwrap_or("");
        if script.fail == Some(method) {
            return vec![
                json!({"id": cmd["id"], "error": {"code": -32000, "message": "scripted failure"}}),
            ];
        }
        if is_removal(cmd) {
            if script.hold_removal {
                return vec![];
            }
            return vec![ok(cmd, &json!({"result": {"type": "undefined"}}))];
        }
        if is_view_probe(cmd) {
            return vec![ok(
                cmd,
                &json!({"result": {"value": script.page_view.clone().unwrap_or(Value::Null)}}),
            )];
        }
        if is_probe(cmd) {
            let probe = probes.lock().unwrap().pop_front().unwrap_or(GOOD);
            let mut n = seen.lock().unwrap();
            *n += 1;
            if probe.busy {
                l.in_flight()
                    .will_be_sent("S1", &format!("r{n}"), "http://h/busy", "Fetch");
            } else {
                l.in_flight().forget_session("S1");
            }
            return vec![ok(
                cmd,
                &json!({"result": {"value": {"ready": probe.ready, "fonts": probe.fonts}}}),
            )];
        }
        if is_fonts_ready(cmd) {
            return vec![ok(cmd, &json!({"result": {"value": true}}))];
        }
        if cmd["method"] == "Runtime.evaluate" && expression(cmd).contains("MutationObserver") {
            return vec![ok(cmd, &json!({"result": {"value": script.wait_answer}}))];
        }
        vec![ok(cmd, &json!({}))]
    });
    let page = Session::for_page(cdp.clone(), "S1".to_owned(), layers.clone());
    Rig {
        cdp,
        peer,
        layers,
        page,
    }
}

impl Rig {
    fn count(&self, pred: impl Fn(&Value) -> bool) -> usize {
        self.peer.commands().iter().filter(|c| pred(c)).count()
    }

    fn removals(&self) -> usize {
        self.count(is_removal)
    }

    fn probes(&self) -> usize {
        self.count(is_probe)
    }

    fn emulations(&self) -> usize {
        self.count(|c| c["method"] == "Emulation.setDeviceMetricsOverride")
    }

    fn done(self) {
        self.peer.finish(&self.cdp);
    }
}

// ---- the expression of a wait ----

#[test]
fn the_wait_template_has_each_marker_exactly_once() {
    assert_eq!(WAIT.matches(MS_MARKER).count(), 1);
    assert_eq!(WAIT.matches(COND_MARKER).count(), 1);
}

#[test]
fn the_condition_and_the_deadline_go_in_and_the_markers_come_out() {
    let src = wait_source("window.x === 1", Duration::from_millis(1234));
    assert!(src.contains("!!(window.x === 1\n"), "{src}");
    assert!(src.contains("performance.now() + 1234;"), "{src}");
    assert!(!src.contains(MS_MARKER) && !src.contains(COND_MARKER));
}

#[test]
fn a_condition_that_looks_like_a_marker_is_not_substituted_again() {
    let src = wait_source("a /*MS*/0/*END*/ b", Duration::from_millis(7));
    assert!(
        src.contains("!!(a /*MS*/0/*END*/ b\n"),
        "the condition was altered"
    );
    assert!(src.contains("performance.now() + 7;"));
}

/// The three triggers of ADR 0011 section 5 item 6, present in the page-side text: now, a mutation, an
/// animation frame. (What they do in a page is `tests/determinism_waits.rs`.)
#[test]
fn the_wait_checks_now_on_mutations_and_on_every_frame() {
    assert!(WAIT.contains("new MutationObserver(function () { step(); })"));
    assert!(WAIT.contains("requestAnimationFrame(frame)"));
    assert!(WAIT.contains("    step();\n    if (!done) { requestAnimationFrame(frame); }"));
    assert!(!WAIT.contains("setTimeout") && !WAIT.contains("setInterval"));
}

// ---- wait_for ----

#[tokio::test]
async fn a_condition_that_holds_resolves() {
    let r = rig(Script::default());
    r.page.wait_for("window.__done === true").await.unwrap();
    let cmds = r.peer.commands_of("Runtime.evaluate");
    assert_eq!(cmds.len(), 1);
    assert_eq!(cmds[0]["params"]["awaitPromise"], true);
    assert_eq!(cmds[0]["params"]["returnByValue"], true);
    assert!(expression(&cmds[0]).contains("window.__done === true"));
    r.done();
}

#[tokio::test]
async fn a_condition_that_does_not_hold_fails_with_what_is_in_flight_and_its_last_exception() {
    let r = rig(Script {
        wait_answer: json!({"ok": false, "last": "TypeError: x\u{1b}[31m is null"}),
        ..Script::default()
    });
    r.layers
        .in_flight()
        .will_be_sent("S1", "1", "http://h/slow", "Fetch");
    r.layers
        .in_flight()
        .will_be_sent("S1", "2", "http://h/other", "XHR");
    let err = r.page.wait_for("window.x.y").await.unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, Error::WaitTimeout { .. }), "{msg}");
    assert!(msg.contains("wait_for(window.x.y)"), "{msg}");
    assert!(msg.contains("within 20 s"), "{msg}");
    assert!(
        msg.contains("requests still in flight: http://h/slow, http://h/other"),
        "{msg}"
    );
    assert!(msg.contains("last exception: TypeError: x"), "{msg}");
    assert!(
        !msg.contains('\u{1b}'),
        "peer text reached the message raw: {msg:?}"
    );
    r.done();
}

#[tokio::test]
async fn a_wait_that_fails_with_nothing_in_flight_says_so() {
    let r = rig(Script {
        wait_answer: json!({"ok": false, "last": ""}),
        ..Script::default()
    });
    let msg = r.page.wait_for("false").await.unwrap_err().to_string();
    assert!(msg.contains("no request is in flight"), "{msg}");
    assert!(!msg.contains("last exception"), "{msg}");
    r.done();
}

/// A page that never answers is cut off by the harness, a little after the page-side deadline.
#[tokio::test(start_paused = true)]
async fn a_page_that_never_answers_is_cut_off_and_reported_as_a_wait_timeout() {
    let (cdp, peer) = scripted_peer(|_| vec![]);
    let page = Session::for_page(cdp.clone(), "S1".to_owned(), Layers::new());
    let err = page
        .wait_for_within("false", Duration::from_secs(3))
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, Error::WaitTimeout { secs: 3, .. }), "{msg}");
    assert!(msg.contains("the page did not answer"), "{msg}");
    peer.finish(&cdp);
}

#[tokio::test]
async fn a_condition_that_does_not_compile_is_a_protocol_error_not_a_timeout() {
    let (cdp, peer) = scripted_peer(|cmd| {
        vec![ok(
            cmd,
            &json!({"exceptionDetails": {"text": "Uncaught SyntaxError"}}),
        )]
    });
    let page = Session::for_page(cdp.clone(), "S1".to_owned(), Layers::new());
    let err = page.wait_for("1 +").await.unwrap_err();
    assert!(matches!(err, Error::Protocol(_)), "{err}");
    peer.finish(&cdp);
}

#[tokio::test]
async fn a_connection_error_is_not_turned_into_a_wait_timeout() {
    let (cdp, peer) = scripted_peer(|cmd| {
        vec![json!({"id": cmd["id"], "error": {"code": -32000, "message": "Cannot find context"}})]
    });
    let page = Session::for_page(cdp.clone(), "S1".to_owned(), Layers::new());
    let err = page.wait_for("true").await.unwrap_err();
    assert!(matches!(err, Error::Remote { .. }), "{err}");
    peer.finish(&cdp);
}

// ---- the combined re-wait: order ----

/// The removal is the first command, and **the Emulation calls wait for its reply** (M26). The peer keeps the
/// removal unanswered; a ping sent after it reaches the peer behind every frame the client had queued, so when
/// the ping is answered no Emulation command may have been received yet.
#[tokio::test]
async fn the_emulation_calls_wait_for_the_reply_to_the_removal() {
    let mut r = rig(Script {
        hold_removal: true,
        ..Script::default()
    });
    let page = r.page.clone();
    let task = tokio::spawn(async move { page.set_view(1000, Theme::Dark).await });
    // The first command asks the page where it is (the harness's own view is unknown); then the removal.
    let sent = r.peer.expect("Runtime.evaluate", 2).await;
    assert!(is_view_probe(&sent[0]), "{}", sent[0]);
    let removal = sent[1].clone();
    assert!(
        is_removal(&removal),
        "the second command is the removal: {removal}"
    );
    r.cdp.send(None, "Ping", json!({})).await.unwrap();
    assert_eq!(
        r.emulations(),
        0,
        "Emulation.setDeviceMetricsOverride was sent before the removal was answered"
    );
    assert_eq!(r.count(|c| c["method"] == "Emulation.setEmulatedMedia"), 0);
    r.peer
        .push(&ok(&removal, &json!({"result": {"type": "undefined"}})));
    task.await.unwrap().unwrap();
    // The order the peer saw: removal, metrics, media, then the loop.
    let order: Vec<String> = r
        .peer
        .commands()
        .iter()
        .filter(|c| c["method"] != "Ping")
        .map(|c| {
            if is_view_probe(c) {
                "view".to_owned()
            } else if is_removal(c) {
                "removal".to_owned()
            } else if is_probe(c) {
                "probe".to_owned()
            } else if is_fonts_ready(c) {
                "fonts".to_owned()
            } else {
                c["method"].as_str().unwrap().to_owned()
            }
        })
        .collect();
    assert_eq!(
        order,
        [
            "view",
            "removal",
            "Emulation.setDeviceMetricsOverride",
            "Emulation.setEmulatedMedia",
            "probe",
            "probe",
            "probe",
            "fonts"
        ]
    );
    r.done();
}

#[tokio::test]
async fn the_emulation_carries_the_width_the_height_800_the_theme_and_reduced_motion() {
    let r = rig(Script::default());
    r.page.set_view(1280, Theme::Dark).await.unwrap();
    let metrics = r.peer.commands_of("Emulation.setDeviceMetricsOverride");
    assert_eq!(
        metrics[0]["params"],
        json!({"width": 1280, "height": 800, "deviceScaleFactor": 1, "mobile": false})
    );
    let media = r.peer.commands_of("Emulation.setEmulatedMedia");
    assert_eq!(
        media[0]["params"],
        json!({"media": "", "features": [
            {"name": "prefers-color-scheme", "value": "dark"},
            {"name": "prefers-reduced-motion", "value": "reduce"},
        ]})
    );
    r.page.set_view(1281, Theme::Light).await.unwrap();
    let media = r.peer.commands_of("Emulation.setEmulatedMedia");
    assert_eq!(media[1]["params"]["features"][0]["value"], "light");
    assert_eq!(media[1]["params"]["features"][1]["value"], "reduce");
    r.done();
}

// ---- the combined re-wait: a step that changes nothing skips the removal (#469) ----

/// Each step as `(width, theme, whether it changes the view)`: the removal and the Emulation calls happen
/// exactly for the steps that change something, and a step that changes neither sends none of them.
#[tokio::test]
async fn a_step_that_changes_neither_width_nor_theme_removes_nothing_and_emulates_nothing() {
    let steps = [
        (800, Theme::Light, true),
        (800, Theme::Light, false),
        (801, Theme::Light, true),
        (801, Theme::Light, false),
        (801, Theme::Dark, true),
        (801, Theme::Dark, false),
        (800, Theme::Dark, true),
        (800, Theme::Light, true),
        (800, Theme::Light, false),
    ];
    let r = rig(Script::default());
    let mut changes = 0;
    for (i, (width, theme, changes_view)) in steps.into_iter().enumerate() {
        r.page.set_view(width, theme).await.unwrap();
        if changes_view {
            changes += 1;
        }
        assert_eq!(r.removals(), changes, "step {i}: removals");
        assert_eq!(r.emulations(), changes, "step {i}: metrics");
        assert_eq!(
            r.count(|c| c["method"] == "Emulation.setEmulatedMedia"),
            changes,
            "step {i}: media"
        );
        // The loop runs every time: a step that skips the removal still waits to settle.
        assert_eq!(r.probes(), (i + 1) * 3, "step {i}: probes");
        assert_eq!(r.count(is_fonts_ready), i + 1, "step {i}: fonts.ready");
    }
    r.done();
}

/// A change that failed half way is not remembered as applied: the same call, repeated, starts again from
/// the removal.
#[tokio::test]
async fn a_change_that_failed_is_redone_and_not_skipped() {
    for failing in [
        "Emulation.setDeviceMetricsOverride",
        "Emulation.setEmulatedMedia",
    ] {
        let r = rig(Script {
            fail: Some(failing),
            ..Script::default()
        });
        assert!(
            matches!(
                r.page.set_view(900, Theme::Light).await,
                Err(Error::Remote { .. })
            ),
            "{failing}"
        );
        assert_eq!(r.layers.view(), None, "{failing}");
        assert_eq!(r.removals(), 1);
        assert_eq!(r.probes(), 0, "no loop after a failed change: {failing}");
        // Again: the removal is sent again.
        let _second = r.page.set_view(900, Theme::Light).await;
        assert_eq!(r.removals(), 2, "{failing}: the failed change was skipped");
        r.done();
    }
}

#[tokio::test]
async fn a_failed_removal_leaves_the_view_unknown() {
    let r = rig(Script {
        fail: Some("Runtime.evaluate"),
        ..Script::default()
    });
    r.layers.set_view(Some((900, Theme::Light)));
    assert!(r.page.set_view(901, Theme::Light).await.is_err());
    assert_eq!(r.layers.view(), None);
    assert_eq!(
        r.emulations(),
        0,
        "nothing is emulated after a failed removal"
    );
    r.done();
}

#[tokio::test]
async fn the_view_is_recorded_once_the_change_is_complete() {
    let r = rig(Script::default());
    assert_eq!(r.layers.view(), None);
    r.page.set_view(640, Theme::Dark).await.unwrap();
    assert_eq!(r.layers.view(), Some((640, Theme::Dark)));
    r.done();
}

// ---- the loop: K = 3 consecutive iterations of all three conditions ----

/// `(script, probes used)`: the loop ends after exactly three consecutive good iterations, and a bad one in
/// between starts the count again. One row per way an iteration can be bad.
#[tokio::test]
async fn the_loop_ends_after_three_consecutive_good_iterations_and_any_bad_one_resets_the_count() {
    let rows: Vec<(&str, Vec<Probe>, usize)> = vec![
        ("three good", vec![GOOD, GOOD, GOOD], 3),
        ("no ready, then three", vec![NO_READY, GOOD, GOOD, GOOD], 4),
        (
            "two good then no ready",
            vec![GOOD, GOOD, NO_READY, GOOD, GOOD, GOOD],
            6,
        ),
        (
            "two good then no fonts",
            vec![GOOD, GOOD, NO_FONTS, GOOD, GOOD, GOOD],
            6,
        ),
        (
            "two good then busy",
            vec![GOOD, GOOD, BUSY, GOOD, GOOD, GOOD],
            6,
        ),
        ("one good then busy", vec![GOOD, BUSY, GOOD, GOOD, GOOD], 5),
        (
            "alternating bad never completes until it stops",
            vec![GOOD, NO_READY, GOOD, NO_FONTS, GOOD, BUSY, GOOD, GOOD, GOOD],
            9,
        ),
        ("busy at the start", vec![BUSY, BUSY, GOOD, GOOD, GOOD], 5),
    ];
    for (name, probes, used) in rows {
        let r = rig(Script {
            probes,
            ..Script::default()
        });
        r.page.set_view(800, Theme::Light).await.unwrap();
        assert_eq!(r.probes(), used, "{name}");
        // The font promise is awaited once, after the loop, and last.
        assert_eq!(r.count(is_fonts_ready), 1, "{name}");
        let cmds = r.peer.commands_of("Runtime.evaluate");
        assert!(
            is_fonts_ready(cmds.last().unwrap()),
            "{name}: fonts.ready is last"
        );
        r.done();
    }
}

#[tokio::test]
async fn an_iteration_is_one_animation_frame_and_one_round_trip() {
    let r = rig(Script::default());
    r.page.set_view(800, Theme::Light).await.unwrap();
    for probe in r.peer.commands().iter().filter(|c| is_probe(c)) {
        assert_eq!(probe["params"]["awaitPromise"], true);
        let e = expression(probe);
        assert!(e.contains("requestAnimationFrame"), "{e}");
        assert!(e.contains("data-wl-ready"), "{e}");
        assert!(e.contains("document.fonts.status === 'loaded'"), "{e}");
    }
    assert!(remove_ready_source().contains("removeAttribute('data-wl-ready')"));
    r.done();
}

/// A request in flight only for the iteration of one probe is the one that counts: the set is read after the
/// answer, so what the answer's own round trip delivered is seen.
#[tokio::test]
async fn the_in_flight_set_is_read_after_the_answer_of_each_probe() {
    let r = rig(Script {
        probes: vec![BUSY, GOOD, GOOD, GOOD],
        ..Script::default()
    });
    r.page.set_view(800, Theme::Light).await.unwrap();
    assert_eq!(r.probes(), 4);
    r.done();
}

// ---- the loop: the guard and its message ----

type Row<'a> = (Seen, &'a [String], &'a [&'a str], &'a [&'a str]);

/// The message of a settle that ran out of time, with no clock in the test: what is named is what the last
/// probe found missing, and only that.
#[test]
fn a_page_that_never_settles_fails_naming_each_missing_condition() {
    let seen = |ready, fonts| Seen {
        probed: true,
        ready,
        fonts,
    };
    let busy = vec!["http://h/busy".to_owned()];
    let rows: [Row<'_>; 5] = [
        (
            seen(false, true),
            &[],
            &["`data-wl-ready` is not on <html>"],
            &["fonts.status", "in flight"],
        ),
        (
            seen(true, false),
            &[],
            &["`document.fonts.status` is not `loaded`"],
            &["data-wl-ready", "in flight"],
        ),
        (
            seen(true, true),
            &busy,
            &["requests still in flight: http://h/busy"],
            &["data-wl-ready", "fonts.status"],
        ),
        (
            seen(false, false),
            &busy,
            &[
                "`data-wl-ready` is not on <html>",
                "fonts.status",
                "in flight",
            ],
            &[],
        ),
        (
            Seen::default(),
            &[],
            &["no probe was answered"],
            &["data-wl-ready", "fonts.status", "in flight"],
        ),
    ];
    for (s, flight, named, not_named) in rows {
        let err = settle_timeout(800, Theme::Dark, Duration::from_secs(20), s, flight);
        let msg = err.to_string();
        assert!(matches!(err, Error::WaitTimeout { secs: 20, .. }), "{msg}");
        assert!(msg.contains("the page settling at 800 px, dark"), "{msg}");
        for n in named {
            assert!(msg.contains(n), "{n} missing from {msg}");
        }
        for n in not_named {
            assert!(!msg.contains(n), "{n} should not be in {msg}");
        }
    }
}

/// The real loop under a real guard: with a page that is never ready, the settle ends in a `WaitTimeout`, never
/// a hang and never an `Ok`. Which condition it names depends on how many probes fit in the guard, so only the
/// variant is asserted here (the names are `settle_timeout`'s test).
#[tokio::test]
async fn a_loop_that_never_settles_ends_in_a_wait_timeout() {
    let r = rig(Script {
        probes: vec![NO_READY; 100_000],
        ..Script::default()
    });
    let err = r
        .page
        .set_view_within(800, Theme::Dark, Duration::from_millis(200))
        .await
        .unwrap_err();
    assert!(matches!(err, Error::WaitTimeout { .. }), "{err}");
    r.done();
}

/// The guard is real and short here, because the fake page answers the removal and the Emulation calls from
/// another thread (a paused clock would run past them); the outcome is the same whatever the speed.
#[tokio::test]
async fn a_page_that_answers_no_probe_is_reported_as_such() {
    let (cdp, peer) = scripted_peer(|cmd| {
        if is_probe(cmd) {
            vec![]
        } else {
            vec![ok(cmd, &json!({"result": {"type": "undefined"}}))]
        }
    });
    let page = Session::for_page(cdp.clone(), "S1".to_owned(), Layers::new());
    let err = page
        .set_view_within(800, Theme::Light, Duration::from_millis(100))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("no probe was answered"), "{err}");
    peer.finish(&cdp);
}

// ---- the arguments ----

#[tokio::test]
async fn a_width_outside_one_to_the_maximum_is_refused_before_anything_is_sent() {
    let r = rig(Script::default());
    for width in [0, MAX_WIDTH + 1, u32::MAX] {
        let err = r.page.set_view(width, Theme::Light).await.unwrap_err();
        assert!(matches!(err, Error::Settle(_)), "{width}: {err}");
        assert!(err.to_string().contains(&width.to_string()), "{err}");
    }
    assert!(r.peer.commands().is_empty());
    // The ends themselves are accepted.
    r.page.set_view(1, Theme::Light).await.unwrap();
    r.page.set_view(MAX_WIDTH, Theme::Light).await.unwrap();
    assert_eq!(r.emulations(), 2);
    r.done();
}

#[tokio::test]
async fn a_session_that_is_not_the_adopted_page_cannot_be_settled() {
    let (cdp, peer) = scripted_peer(|cmd| vec![ok(cmd, &json!({}))]);
    let other = Session::new(cdp.clone(), "S2".to_owned());
    let err = other.set_view(800, Theme::Light).await.unwrap_err();
    assert!(matches!(err, Error::Settle(_)), "{err}");
    assert!(err.to_string().contains("no layers"), "{err}");
    assert!(peer.commands().is_empty());
    peer.finish(&cdp);
}

#[test]
fn the_theme_names_are_the_media_values() {
    assert_eq!(Theme::Light.as_str(), "light");
    assert_eq!(Theme::Dark.as_str(), "dark");
}

#[test]
fn the_constants_are_those_of_the_adr() {
    assert_eq!(STABLE_ITERATIONS, 3);
    assert_eq!(WAIT_GUARD, Duration::from_secs(20));
    assert_eq!(HEIGHT, 800);
    assert_eq!(READY_ATTRIBUTE, "data-wl-ready");
}

/// The UI sets the attribute the harness waits for: the two spellings are read from the sources, so that they
/// cannot drift (the UI crate depends on no other crate, so the harness is the side that looks).
#[test]
fn the_attribute_is_the_one_the_ui_sets() {
    let ui = include_str!("../../wardenlens-ui/src/ready.rs");
    assert!(
        ui.contains(&format!(
            "pub const ATTRIBUTE: &str = \"{READY_ATTRIBUTE}\";"
        )),
        "the UI sets another attribute"
    );
}

// ---- Chrome killed on purpose (a refused target could not be held inert) ----

/// The page cannot answer, and that is the end-of-test check's to report: a wait or a settle returns at once
/// instead of spinning to its guard, and any other loss of the connection is still an error.
#[tokio::test]
async fn after_a_deliberate_kill_the_waits_return_at_once_and_after_any_other_loss_they_fail() {
    for (deliberate, expect_ok) in [(true, true), (false, false)] {
        let (cdp, peer) = scripted_peer(|cmd| vec![ok(cmd, &json!({}))]);
        let layers = Layers::new();
        if deliberate {
            layers.note_uninert("worker W1");
        }
        cdp.shutdown();
        let page = Session::for_page(cdp.clone(), "S1".to_owned(), layers);
        let waited = page.wait_for("true").await;
        let settled = page.set_view(800, Theme::Light).await;
        assert_eq!(
            waited.is_ok(),
            expect_ok,
            "deliberate {deliberate}: {waited:?}"
        );
        assert_eq!(
            settled.is_ok(),
            expect_ok,
            "deliberate {deliberate}: {settled:?}"
        );
        if !deliberate {
            assert!(matches!(waited, Err(Error::Closed(_))), "{waited:?}");
            assert!(matches!(settled, Err(Error::Closed(_))), "{settled:?}");
        }
        peer.finish(&cdp);
    }
}

// ---- a view the harness does not know (round 2) ----

/// The page's own size and scheme decide: equal to the target, no removal and no Emulation call (a change whose
/// Emulation took effect but whose reply was lost, or a window already at the view); otherwise the change is made.
#[tokio::test]
async fn an_unknown_view_that_the_page_already_has_skips_only_the_removal() {
    let rows = [
        (json!([800, 800, false]), Theme::Light, 800, false),
        (json!([800, 800, true]), Theme::Dark, 800, false),
        (json!([800, 800, true]), Theme::Light, 800, true),
        (json!([800, 800, false]), Theme::Dark, 800, true),
        (json!([801, 800, false]), Theme::Light, 800, true),
        (json!([800, 600, false]), Theme::Light, 800, true),
        (json!([800, 801, false]), Theme::Light, 800, true),
        (Value::Null, Theme::Light, 800, true),
        (json!("x"), Theme::Light, 800, true),
        (json!([800, 800]), Theme::Light, 800, true),
    ];
    for (page_view, theme, width, changes) in rows {
        let r = rig(Script {
            page_view: Some(page_view.clone()),
            ..Script::default()
        });
        r.page.set_view(width, theme).await.unwrap();
        assert_eq!(r.removals(), usize::from(changes), "{page_view} {theme:?}");
        // The Emulation calls are sent on every unknown-view path: the probe reads only size and scheme.
        assert_eq!(r.emulations(), 1, "{page_view} {theme:?}");
        assert_eq!(
            r.count(|c| c["method"] == "Emulation.setEmulatedMedia"),
            1,
            "{page_view} {theme:?}"
        );
        assert_eq!(r.layers.view(), Some((width, theme)));
        // The loop runs either way.
        assert_eq!(r.probes(), 3);
        r.done();
    }
}

/// A known view is never asked of the page.
#[tokio::test]
async fn a_known_view_is_not_probed() {
    let r = rig(Script::default());
    r.layers.set_view(Some((900, Theme::Light)));
    r.page.set_view(900, Theme::Light).await.unwrap();
    r.page.set_view(901, Theme::Light).await.unwrap();
    assert_eq!(r.count(is_view_probe), 0);
    r.done();
}

/// The probe that fails is the settle's failure, and the view stays unknown.
#[tokio::test]
async fn a_failed_view_probe_fails_the_settle_and_changes_nothing() {
    let r = rig(Script {
        fail: Some("Runtime.evaluate"),
        ..Script::default()
    });
    assert!(r.page.set_view(900, Theme::Light).await.is_err());
    assert_eq!(r.layers.view(), None);
    assert_eq!(r.emulations(), 0);
    assert_eq!(r.removals(), 0);
    r.done();
}

// ---- the answer of wait_for ----

#[tokio::test]
async fn an_answer_without_a_boolean_ok_is_a_protocol_error_not_a_timeout() {
    for answer in [
        json!({}),
        json!({"ok": "yes"}),
        json!({"ok": 1}),
        json!({"okay": true}),
        json!("done"),
        json!(7),
        Value::Null,
    ] {
        let r = rig(Script {
            wait_answer: answer.clone(),
            ..Script::default()
        });
        let err = r.page.wait_for("true").await.unwrap_err();
        assert!(matches!(err, Error::Protocol(_)), "{answer}: {err}");
        assert!(err.to_string().contains("no boolean `ok`"), "{err}");
        r.done();
    }
}
