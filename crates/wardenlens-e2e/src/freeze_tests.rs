//! Unit tests of `freeze`, against a fake Chrome. What the freeze does to a page is measured in Chrome
//! (`tests/determinism_animations.rs`).

use super::*;
use crate::cdp::Cdp;
use crate::layers::Layers;
use crate::testkit::{Peer, ok, scripted_peer};

/// A fake page: `sheet_present` is the answer to "is the sheet in this document", `verdict` the answer of the
/// freeze script, `shots` the base64 answers of `Page.captureScreenshot` in turn.
struct Page {
    sheet_present: bool,
    frame_id: Option<&'static str>,
    sheet_id: Option<&'static str>,
    verdict: Value,
    shots: Vec<String>,
}

impl Default for Page {
    fn default() -> Self {
        Self {
            sheet_present: false,
            frame_id: Some("F1"),
            sheet_id: Some("SS1"),
            verdict: json!({"problems": [], "animations": 0}),
            shots: vec!["AAAA".to_owned(), "AAAA".to_owned()],
        }
    }
}

fn rig(page: Page) -> (Cdp, Peer, Session) {
    let mut shots = std::collections::VecDeque::from(page.shots.clone());
    let (cdp, peer) = scripted_peer(move |cmd| {
        let expression = cmd["params"]["expression"].as_str().unwrap_or("");
        let answer = match cmd["method"].as_str().unwrap_or("") {
            "Runtime.evaluate" if expression.contains(SHEET_MARKER) => {
                json!({"result": {"value": page.sheet_present}})
            }
            "Runtime.evaluate" if expression.contains("setAttribute") => json!({}),
            "Runtime.evaluate" if expression.contains("var SVG_NS") => {
                json!({"result": {"value": page.verdict}})
            }
            "Runtime.evaluate" => json!({"result": {"value": true}}),
            "Page.getFrameTree" => match page.frame_id {
                Some(id) => json!({"frameTree": {"frame": {"id": id}}}),
                None => json!({"frameTree": {}}),
            },
            "CSS.createStyleSheet" => match page.sheet_id {
                Some(id) => json!({"styleSheetId": id}),
                None => json!({}),
            },
            "Page.captureScreenshot" => match shots.pop_front() {
                Some(data) => json!({"data": data}),
                None => json!({}),
            },
            _ => json!({}),
        };
        vec![ok(cmd, &answer)]
    });
    let session = Session::for_page(cdp.clone(), "S1".to_owned(), Layers::new());
    (cdp, peer, session)
}

fn methods(peer: &Peer) -> Vec<String> {
    peer.commands()
        .iter()
        .map(|c| c["method"].as_str().unwrap().to_owned())
        .collect()
}

// ---- layer (b): the inspector style sheet ----

#[test]
fn the_sheet_stops_animations_and_transitions_hides_the_caret_and_carries_its_marker() {
    for want in [
        ":root { --wl-e2e-sheet: 1; }",
        "animation: none !important;",
        "transition: none !important;",
        "caret-color: transparent !important;",
        "*, *::before, *::after {",
    ] {
        assert!(SHEET_TEXT.contains(want), "{want}");
    }
    assert!(SHEET_TEXT.contains(SHEET_MARKER));
    // ADR 0011 section 5 item 7: a live tile's container is masked, the whole box, whatever is inside it.
    // The descendants are hidden; the container is NOT (its box still paints, on a fixed solid background).
    assert!(SHEET_TEXT.contains("[data-wl-live] * { visibility: hidden !important; }"));
    assert!(SHEET_TEXT.contains("[data-wl-live] { background: #000 !important; }"));
    // #638: the pseudo-elements of the container and of its descendants are hidden as well, by a rule of their own that
    // lists all four selectors (the container itself keeps painting its box).
    let rule = SHEET_TEXT
        .lines()
        .find(|l| l.contains("::before") && l.contains("[data-wl-live]"))
        .unwrap();
    for sel in [
        "[data-wl-live]::before",
        "[data-wl-live]::after",
        "[data-wl-live] *::before",
        "[data-wl-live] *::after",
    ] {
        assert!(rule.contains(sel), "{sel} is not in {rule}");
    }
    assert!(
        rule.ends_with("{ visibility: hidden !important; }"),
        "{rule}"
    );
    assert!(!SHEET_TEXT.contains("[data-wl-live], "));
    assert!(!SHEET_TEXT.contains("[data-wl-live] { visibility"));
    assert!(sheet_present_source().contains(SHEET_MARKER));
}

#[tokio::test]
async fn a_document_without_the_sheet_gets_it_in_the_main_frame() {
    let (cdp, peer, page) = rig(Page::default());
    page.install_sheet().await.unwrap();
    assert_eq!(
        methods(&peer),
        [
            "Runtime.evaluate",
            "DOM.enable",
            "CSS.enable",
            "Page.getFrameTree",
            "CSS.createStyleSheet",
            "CSS.setStyleSheetText",
        ]
    );
    assert_eq!(
        peer.commands_of("CSS.createStyleSheet")[0]["params"],
        json!({"frameId": "F1"})
    );
    assert_eq!(
        peer.commands_of("CSS.setStyleSheetText")[0]["params"],
        json!({"styleSheetId": "SS1", "text": SHEET_TEXT})
    );
    peer.finish(&cdp);
}

/// A document that has it already is left alone: a second sheet per shot would pile up.
#[tokio::test]
async fn a_document_that_has_the_sheet_is_not_given_another() {
    let (cdp, peer, page) = rig(Page {
        sheet_present: true,
        ..Page::default()
    });
    page.install_sheet().await.unwrap();
    assert_eq!(methods(&peer), ["Runtime.evaluate"]);
    peer.finish(&cdp);
}

#[tokio::test]
async fn an_answer_without_a_frame_or_a_sheet_id_is_a_protocol_error() {
    let (cdp, peer, page) = rig(Page {
        frame_id: None,
        ..Page::default()
    });
    let err = page.install_sheet().await.unwrap_err();
    assert!(matches!(err, Error::Protocol(_)), "{err}");
    assert!(err.to_string().contains("no frame id"), "{err}");
    peer.finish(&cdp);
    let (cdp, peer, page) = rig(Page {
        sheet_id: None,
        ..Page::default()
    });
    let err = page.install_sheet().await.unwrap_err();
    assert!(err.to_string().contains("no styleSheetId"), "{err}");
    assert!(peer.commands_of("CSS.setStyleSheetText").is_empty());
    peer.finish(&cdp);
}

/// A page whose document has no root element for the first `rootless` questions.
fn rootless_rig(rootless: usize) -> (Cdp, Peer, Session) {
    let mut asked = 0;
    let (cdp, peer) = scripted_peer(move |cmd| {
        let answer = match cmd["method"].as_str().unwrap_or("") {
            "Runtime.evaluate" => {
                asked += 1;
                let value = if asked > rootless {
                    json!(false)
                } else {
                    json!(NO_ROOT)
                };
                json!({"result": {"value": value}})
            }
            "Page.getFrameTree" => json!({"frameTree": {"frame": {"id": "F1"}}}),
            "CSS.createStyleSheet" => json!({"styleSheetId": "SS1"}),
            _ => json!({}),
        };
        vec![ok(cmd, &answer)]
    });
    let session = Session::for_page(cdp.clone(), "S1".to_owned(), Layers::new());
    (cdp, peer, session)
}

/// A new document has no root element for a moment (#991): it gets its sheet when the element is there.
#[tokio::test]
async fn a_document_without_a_root_element_is_asked_again_and_then_gets_the_sheet() {
    let (cdp, peer, page) = rootless_rig(3);
    page.install_sheet().await.unwrap();
    assert_eq!(peer.commands_of("Runtime.evaluate").len(), 4);
    assert_eq!(peer.commands_of("CSS.setStyleSheetText").len(), 1);
    peer.finish(&cdp);
}

#[tokio::test]
async fn a_document_that_never_has_a_root_element_ends_the_wait_with_its_guard() {
    let (cdp, peer, page) = rootless_rig(usize::MAX);
    let guard = std::time::Duration::from_millis(100);
    let err = page.install_sheet_within(guard).await.unwrap_err();
    assert!(
        matches!(&err, Error::WaitTimeout { what, .. } if what == "the root element of the document"),
        "{err}"
    );
    // At once, after 50 ms, and at most once more when the guard ends.
    assert!(peer.commands_of("Runtime.evaluate").len() <= 3);
    assert!(peer.commands_of("CSS.createStyleSheet").is_empty());
    peer.finish(&cdp);
}

// ---- layer (c): the freeze ----

#[tokio::test]
async fn the_freeze_stops_the_playback_then_brings_every_animation_to_rest() {
    let (cdp, peer, page) = rig(Page {
        sheet_present: true,
        ..Page::default()
    });
    page.freeze().await.unwrap();
    assert_eq!(
        methods(&peer),
        [
            "Runtime.evaluate",
            "Animation.enable",
            "Animation.setPlaybackRate",
            "Runtime.evaluate",
        ]
    );
    assert_eq!(
        peer.commands_of("Animation.setPlaybackRate")[0]["params"],
        json!({"playbackRate": 0})
    );
    let evals = peer.commands_of("Runtime.evaluate");
    assert_eq!(evals[1]["params"]["expression"], freeze_source(MAX_NODES));
    assert_eq!(evals[1]["params"]["returnByValue"], true);
    peer.finish(&cdp);
}

#[tokio::test]
async fn the_freeze_installs_the_sheet_first_when_the_document_has_none() {
    let (cdp, peer, page) = rig(Page::default());
    page.freeze().await.unwrap();
    let m = methods(&peer);
    let sheet = m.iter().position(|x| x == "CSS.setStyleSheetText").unwrap();
    let rate = m
        .iter()
        .position(|x| x == "Animation.setPlaybackRate")
        .unwrap();
    assert!(sheet < rate, "{m:?}");
    peer.finish(&cdp);
}

#[tokio::test]
async fn every_problem_the_page_reports_is_listed() {
    let (cdp, peer, page) = rig(Page {
        sheet_present: true,
        verdict: json!({"problems": [
            "the animation \"spin\" is running, not finished or paused",
            "the page holds a SMIL element <animateTransform>\u{1b}[31m",
        ]}),
        ..Page::default()
    });
    let err = page.freeze().await.unwrap_err();
    let msg = err.to_string();
    assert!(
        matches!(&err, Error::PageNotFrozen { problems } if problems.len() == 2),
        "{msg}"
    );
    assert!(
        msg.contains("spin") && msg.contains("animateTransform"),
        "{msg}"
    );
    assert!(msg.contains("; "), "problems are separated: {msg}");
    assert!(
        !msg.contains('\u{1b}'),
        "page text reached the message raw: {msg:?}"
    );
    peer.finish(&cdp);
}

#[tokio::test]
async fn a_verdict_of_another_shape_is_an_error_not_a_pass() {
    for verdict in [
        json!(null),
        json!({}),
        json!({"problems": "none"}),
        json!(true),
    ] {
        let (cdp, peer, page) = rig(Page {
            sheet_present: true,
            verdict: verdict.clone(),
            ..Page::default()
        });
        let err = page.freeze().await.unwrap_err();
        assert!(matches!(err, Error::Protocol(_)), "{verdict}: {err}");
        peer.finish(&cdp);
    }
}

/// The script names every SMIL element the ADR lists and the namespace it compares in.
#[test]
fn the_freeze_script_lists_the_smil_names_and_the_svg_namespace() {
    for want in [
        "'animate', 'animatetransform', 'animatemotion', 'set', 'discard'",
        "http://www.w3.org/2000/svg",
        "toLowerCase()",
        "el.shadowRoot",
        "pauseAnimations()",
        "animationsPaused()",
        "getAnimations()",
        "a.finish()",
        "a.pause();",
        "a.currentTime = 0;",
    ] {
        assert!(FREEZE.contains(want), "{want}");
    }
}

// ---- the screenshot ----

#[tokio::test]
async fn a_screenshot_is_the_decoded_png_and_asks_for_png() {
    let (cdp, peer, page) = rig(Page {
        shots: vec!["Zm9vYmFy".to_owned()],
        ..Page::default()
    });
    assert_eq!(page.screenshot().await.unwrap(), b"foobar");
    assert_eq!(
        peer.commands_of("Page.captureScreenshot")[0]["params"],
        json!({"format": "png"})
    );
    peer.finish(&cdp);
}

#[tokio::test]
async fn an_answer_with_no_data_or_bad_base64_is_a_protocol_error() {
    for (shots, want) in [
        (vec![], "no data"),
        (vec!["Zm9v!mFy".to_owned()], "bad base64"),
        (vec!["Zm9".to_owned()], "multiple of 4"),
    ] {
        let (cdp, peer, page) = rig(Page {
            shots,
            ..Page::default()
        });
        let err = page.screenshot().await.unwrap_err();
        assert!(matches!(err, Error::Protocol(_)), "{err}");
        assert!(err.to_string().contains(want), "{err}");
        peer.finish(&cdp);
    }
}

// ---- the stability check ----

#[test]
fn the_frame_wait_counts_frames_and_the_adr_says_twelve() {
    assert_eq!(STATIC_FRAMES, 12);
    let e = frames_source(12);
    assert!(e.contains("var left = 12;"), "{e}");
    assert!(e.contains("requestAnimationFrame"), "{e}");
    assert!(!e.contains("setTimeout"), "{e}");
}

#[tokio::test]
async fn the_check_freezes_then_shoots_waits_twelve_frames_and_shoots_again() {
    let dir = tempfile::tempdir().unwrap();
    let (cdp, peer, page) = rig(Page {
        sheet_present: true,
        shots: vec!["Zm9v".to_owned(), "Zm9v".to_owned()],
        ..Page::default()
    });
    let png = page.capture_static(dir.path(), "t").await.unwrap();
    assert_eq!(png, b"foo");
    let order: Vec<String> = peer
        .commands()
        .iter()
        .map(|c| match c["method"].as_str().unwrap() {
            "Runtime.evaluate" => {
                let e = c["params"]["expression"].as_str().unwrap();
                if e == freeze_source(MAX_NODES) {
                    "freeze".to_owned()
                } else if e.contains("var left = 12;") {
                    "12 frames".to_owned()
                } else {
                    "evaluate".to_owned()
                }
            }
            other => other.to_owned(),
        })
        .collect();
    assert_eq!(
        order,
        [
            "evaluate",
            "Animation.enable",
            "Animation.setPlaybackRate",
            "freeze",
            "Page.captureScreenshot",
            "12 frames",
            // The freeze and its check before shot B too (ADR 0011 section 5 item 4 (c)).
            "evaluate",
            "Animation.enable",
            "Animation.setPlaybackRate",
            "freeze",
            "Page.captureScreenshot",
        ]
    );
    assert_eq!(
        peer.commands()
            .iter()
            .find(|c| c["params"]["expression"]
                .as_str()
                .is_some_and(|e| e.contains("var left")))
            .unwrap()["params"]["awaitPromise"],
        true
    );
    assert!(
        std::fs::read_dir(dir.path()).unwrap().next().is_none(),
        "nothing is written on a pass"
    );
    peer.finish(&cdp);
}

/// Two shots that differ fail with the ADR's message, say how many bytes differ and where both are; the files
/// are the shots' bytes (and only then written).
#[tokio::test]
async fn shots_that_differ_fail_naming_the_bytes_and_writing_both() {
    let dir = tempfile::tempdir().unwrap();
    // `Zm9v` is `foo`, `Zm9x` is `fo` plus 0x71... `Zm9w` is `fop`: one byte differs.
    let (cdp, peer, page) = rig(Page {
        sheet_present: true,
        shots: vec!["Zm9v".to_owned(), "Zm9w".to_owned()],
        ..Page::default()
    });
    let err = page.capture_static(dir.path(), "wl-1").await.unwrap_err();
    let msg = err.to_string();
    assert!(
        matches!(err, Error::PageNotStatic { differing: 1, .. }),
        "{msg}"
    );
    assert!(
        msg.contains("page not static: two shots 12 frames apart differ (1 bytes)"),
        "{msg}"
    );
    assert!(msg.contains(&dir.path().display().to_string()), "{msg}");
    assert_eq!(
        std::fs::read(dir.path().join("wl-1-a.png")).unwrap(),
        b"foo"
    );
    assert_eq!(
        std::fs::read(dir.path().join("wl-1-b.png")).unwrap(),
        b"fop"
    );
    peer.finish(&cdp);
}

#[tokio::test]
async fn the_difference_counts_every_differing_byte_and_the_extra_length() {
    let dir = tempfile::tempdir().unwrap();
    // `Zm9vYmFy` = foobar; `Zm9vYmFyYmF6` = foobarbaz (3 extra); `Zm9vYmFx` = fooba + 0x71 (1 differs).
    for (a, b, differing) in [
        ("Zm9vYmFy", "Zm9vYmFx", 1),
        ("Zm9vYmFy", "Zm9vYmFyYmF6", 3),
        ("Zm9vYmFyYmF6", "Zm9vYmFy", 3),
        ("Zm9vYmFy", "YmFyYmFyYmFy", 6),
    ] {
        let (cdp, peer, page) = rig(Page {
            sheet_present: true,
            shots: vec![a.to_owned(), b.to_owned()],
            ..Page::default()
        });
        let err = page.capture_static(dir.path(), "w").await.unwrap_err();
        assert!(
            matches!(&err, Error::PageNotStatic { differing: d, .. } if *d == differing),
            "{a} {b}: {err}"
        );
        peer.finish(&cdp);
    }
}

#[tokio::test]
async fn shots_that_cannot_be_written_are_still_reported_with_the_reason() {
    let dir = tempfile::tempdir().unwrap();
    // `dir` is a file: it cannot be created as a directory.
    let blocked = dir.path().join("file");
    std::fs::write(&blocked, b"x").unwrap();
    let (cdp, peer, page) = rig(Page {
        sheet_present: true,
        shots: vec!["Zm9v".to_owned(), "Zm9w".to_owned()],
        ..Page::default()
    });
    let err = page.capture_static(&blocked, "w").await.unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, Error::PageNotStatic { .. }), "{msg}");
    assert!(msg.contains("could not be written"), "{msg}");
    peer.finish(&cdp);
}

/// A path in the directory that someone else made is not written through: a symlink named like the shot leaves
/// its target alone and the failure says so (P3).
#[test]
fn a_symlink_in_the_way_is_not_written_through() {
    let dir = tempfile::tempdir().unwrap();
    let victim = dir.path().join("victim");
    std::fs::write(&victim, b"mine").unwrap();
    std::os::unix::fs::symlink(&victim, dir.path().join("w-a.png")).unwrap();
    let result = write_pair(dir.path(), "w", b"a", b"b");
    assert!(result.is_err());
    assert_eq!(std::fs::read(&victim).unwrap(), b"mine");
}

#[test]
fn the_shots_are_written_private_and_replace_an_older_pair() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("nested").join("e2e");
    write_pair(&out, "w", b"old-old-old", b"old").unwrap();
    write_pair(&out, "w", b"a", b"b").unwrap();
    assert_eq!(std::fs::read(out.join("w-a.png")).unwrap(), b"a");
    assert_eq!(std::fs::read(out.join("w-b.png")).unwrap(), b"b");
    let mode = std::fs::metadata(out.join("w-a.png"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

// ---- Chrome killed on purpose ----

#[tokio::test]
async fn after_a_deliberate_kill_the_freeze_the_sheet_and_the_shots_are_not_failures_and_after_any_other_loss_they_are()
 {
    for deliberate in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let (cdp, peer) = scripted_peer(|cmd| vec![ok(cmd, &json!({}))]);
        let layers = Layers::new();
        if deliberate {
            layers.note_uninert("worker W1");
        }
        cdp.shutdown();
        let page = Session::for_page(cdp.clone(), "S1".to_owned(), layers);
        let results = [
            page.install_sheet().await,
            page.freeze().await,
            page.screenshot().await.map(|_| ()),
            page.capture_static(dir.path(), "k").await.map(|_| ()),
        ];
        for (i, r) in results.iter().enumerate() {
            assert_eq!(
                r.is_ok(),
                deliberate,
                "step {i}, deliberate {deliberate}: {r:?}"
            );
            if !deliberate {
                assert!(matches!(r, Err(Error::Closed(_))), "step {i}: {r:?}");
            }
        }
        assert!(
            std::fs::read_dir(dir.path()).unwrap().next().is_none(),
            "nothing is written"
        );
        peer.finish(&cdp);
    }
}

#[test]
fn the_element_bound_goes_into_the_script_once_and_the_default_is_the_adrs() {
    assert_eq!(FREEZE.matches(NODES_MARKER).count(), 1);
    assert_eq!(MAX_NODES, 200_000);
    assert!(freeze_source(MAX_NODES).contains("var MAX_NODES = 200000;"));
    assert!(freeze_source(77).contains("var MAX_NODES = 77;"));
    assert!(!freeze_source(77).contains(NODES_MARKER));
}
