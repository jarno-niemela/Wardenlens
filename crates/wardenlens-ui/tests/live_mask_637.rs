//! #637 (ADR 0011 section 5 item 7, TEST-9): every element that shows a moving live picture sits inside a container that
//! carries `data-wl-live`, so the inspector sheet of the browser harness masks it. The container is a fixed-size box set by
//! the UI's own CSS, never by the stream. The views are wasm only, so this scans the sources, the way `wiring_647.rs` does:
//! the table lists **every** picture element (`<video`, `<canvas`, `<img`, builders, imports and `create_element`, any case; limits in `tests/pin637/mod.rs`) anywhere under `src/`, at any depth, with the container that must hold it, and an element that is not in the
//! table fails the count, so a new player cannot ship unmasked. The browser rows (`tests/live_mask_637.rs` of the e2e crate)
//! measure the mask itself.

#![cfg(not(target_arch = "wasm32"))]
#![expect(
    clippy::expect_used,
    clippy::string_slice,
    clippy::panic,
    reason = "test code: a missing source file or marker must fail the test loudly"
)]

use std::fs;
use std::path::Path;

fn read(rel: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
    fs::read_to_string(&path).expect("a file of this crate")
}

/// (file, the container's opening tag up to its class, the class of a `<video` it must hold).
const CONTAINERS: &[(&str, &str, &[&str])] = &[
    // The tile: the live picture and the recap loop share one box.
    (
        "src/live.rs",
        "<div class=\"tile-media\"",
        &["class=\"tile-video\"", "class=hooks::RECAP_VIDEO_CLASS"],
    ),
    // The full-screen view: the live (or recorded) picture.
    (
        "src/live.rs",
        "<div class=\"live-full-media\"",
        &["class=\"live-full-video\""],
    ),
    // The filter page: the live picture under the ignored areas (#832).
    (
        "src/mask_overlay.rs",
        "<div class=\"mask-live\"",
        &["class=\"mask-video\""],
    ),
];

mod pin637;

/// The picture count of `src/`: every view file (the `#[cfg(test)]` test modules excluded, other `*_tests.rs` files not),
/// every picture element on every non-comment line, case-insensitively, builders and imports included (`tests/pin637`).
#[test]
fn every_picture_element_under_src_is_counted_by_the_table() {
    let total: usize = pin637::view_sources()
        .iter()
        .map(|(_, text)| {
            text.lines()
                .map(|l| pin637::pictures_on(l).len())
                .sum::<usize>()
        })
        .sum();
    let listed: usize = CONTAINERS.iter().map(|(_, _, v)| v.len()).sum();
    assert_eq!(
        total, listed,
        "a picture element (<video>, <canvas>, <img>, or one built by a builder, an import or create_element) under src/ is not in the container table of tests/live_mask_637.rs: add it, with its masked container"
    );
}

/// The scan's own cases (TEST-9): every spelling it claims to see, and the lines it must not count.
#[test]
fn the_picture_scan_sees_every_spelling_and_skips_comments() {
    for (line, n) in [
        ("<video class=\"x\">", 1),
        ("<VIDEO>", 1),
        ("<Img src=\"a\">", 1),
        ("<canvas>", 1),
        ("let v = document.create_element(\"VIDEO\");", 1),
        ("let v = html::video();", 1),
        ("let v = leptos::html::Video();", 1),
        ("let v = video();", 1),
        ("let c = canvas().into();", 1),
        ("use leptos::html::{div, video};", 1),
        ("use leptos::html::img;", 1),
        ("let v = d.create_element_with_str(\"video\", \"\")?;", 1),
        ("let v = d.create_element_ns(Some(NS), \"Canvas\")?;", 1),
        ("let i = web_sys::HtmlImageElement::new()?;", 1),
        ("let v = HtmlVideoElement::new().unwrap();", 1),
        (
            "let i = HtmlImageElement::new_with_width_and_height(1, 2)?;",
            1,
        ),
        ("let c = HtmlCanvasElement::new();", 1),
        ("<picture><source></picture>", 1),
        ("<IFRAME src=\"x\">", 1),
        ("<object data=\"x\">", 1),
        ("<embed src=\"x\">", 1),
        ("let d = d.create_element(\"div\")?;", 0),
        ("// <video> is masked", 0),
        ("let a = avideo(1); let b = my_img(2);", 0),
        ("let a = 1;", 0),
    ] {
        assert_eq!(pin637::pictures_on(line).len(), n, "{line}");
    }
}

/// A `*_tests.rs` file is skipped only when a sibling declares it as a `#[cfg(test)]` module: the name alone is not enough.
#[test]
fn only_a_declared_cfg_test_module_is_skipped() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    assert!(pin637::is_cfg_test_module(&root.join("archive_tests.rs")));
    assert!(pin637::is_cfg_test_module(
        &root.join("stream").join("socket_tests.rs")
    ));
    assert!(!pin637::is_cfg_test_module(&root.join("live.rs")));
    assert!(!pin637::is_cfg_test_module(&root.join("no_such_tests.rs")));
}

#[test]
fn every_container_sets_data_wl_live_and_holds_its_videos() {
    for (file, opener, videos) in CONTAINERS {
        let text = read(file);
        let at = text
            .find(opener)
            .unwrap_or_else(|| panic_missing(file, opener));
        let end = at + text[at..].find("</div>").expect("the container closes");
        let tag_end = at + text[at..].find('>').expect("the container's tag ends");
        let tag = &text[at..tag_end];
        assert!(
            tag.contains("data-wl-live"),
            "{opener} in {file} does not set data-wl-live: {tag}"
        );
        let body = &text[tag_end..end];
        for v in *videos {
            assert!(
                body.contains("<video") && body.contains(v),
                "{v} is not inside {opener} in {file}"
            );
        }
        assert_eq!(
            body.matches("<video").count(),
            videos.len(),
            "{opener} holds a <video> that the table does not list"
        );
    }
}

fn panic_missing(file: &str, opener: &str) -> ! {
    panic!("{opener} is not in {file}")
}

/// The containers are boxes sized by the UI's CSS (a flex share of a fixed parent), and the videos inside are absolute or
/// flex children with no intrinsic size: nothing takes its size from the stream.
#[test]
fn the_containers_have_a_fixed_css_size() {
    let css = read("style/app.css");
    let rule = |sel: &str| {
        let at = css
            .find(sel)
            .unwrap_or_else(|| panic_missing("app.css", sel));
        let open = at + css[at..].find('{').expect("a body");
        let close = open + css[open..].find('}').expect("a body end");
        css[open..close].to_owned()
    };
    let tile = rule(".tile-media {");
    assert!(
        tile.contains("flex: 1") && tile.contains("min-height: 0"),
        "{tile}"
    );
    let full = rule(".live-full-media {");
    assert!(
        full.contains("flex: 1") && full.contains("min-height: 0"),
        "{full}"
    );
    assert!(
        full.contains("display: flex") && full.contains("flex-direction: column"),
        "{full}"
    );
    let video = rule(".live-full-video {");
    assert!(
        video.contains("flex: 1") && video.contains("width: 100%"),
        "{video}"
    );
    let areas = rule(".mask-box {");
    assert!(
        areas.contains("width: 100%") && areas.contains("aspect-ratio: 16 / 9"),
        "{areas}"
    );
    let fills = rule(".mask-live {");
    assert!(
        fills.contains("position: absolute") && fills.contains("inset: 0"),
        "{fills}"
    );
}

/// TEST-9: which `#[cfg(..)]` lines make a module a test module (only a gate that is true in a test build and nowhere else).
#[test]
fn only_a_test_only_cfg_counts_as_a_test_gate() {
    for (attr, want) in [
        ("#[cfg(test)]", true),
        ("#[cfg(all(test, not(target_arch = \"wasm32\")))]", true),
        ("#[cfg(all(not(target_arch = \"wasm32\"), test))]", true),
        ("#[cfg(not(test))]", false),
        ("#[cfg(any(test, feature = \"x\"))]", false),
        ("#[cfg(feature = \"latest\")]", false),
        ("#[cfg(all(feature = \"test\", unix))]", false),
        ("#[cfg(all(not(test), unix))]", false),
        ("#[cfg_attr(test, derive(Debug))]", false),
        ("mod tests;", false),
    ] {
        assert_eq!(pin637::is_test_only_cfg(attr), want, "{attr}");
    }
}
