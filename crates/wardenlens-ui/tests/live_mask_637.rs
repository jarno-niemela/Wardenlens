//! #637 (ADR 0011 section 5 item 7, TEST-9): every element that shows a moving live picture sits inside a container that
//! carries `data-wl-live`, so the inspector sheet of the browser harness masks it. The container is a fixed-size box set by
//! the UI's own CSS, never by the stream. The views are wasm only, so this scans the sources, the way `wiring_647.rs` does:
//! the table lists **every** `<video` in `src/` with the container that must hold it, and a `<video` that is not in the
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
];

#[test]
fn every_video_is_counted_by_the_table() {
    let mut total = 0;
    for entry in fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("src")).expect("src") {
        let path = entry.expect("entry").path();
        if path.extension().is_some_and(|e| e == "rs") {
            let text = fs::read_to_string(&path).expect("source");
            // Comments (`//`, `///`, `//!`) talk about the element; the views are the other lines.
            total += text
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .map(|l| l.matches("<video").count())
                .sum::<usize>();
        }
    }
    let listed: usize = CONTAINERS.iter().map(|(_, _, v)| v.len()).sum();
    assert_eq!(
        total, listed,
        "a <video> in src/ is not in the container table of tests/live_mask_637.rs: add it, with its masked container"
    );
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
}
