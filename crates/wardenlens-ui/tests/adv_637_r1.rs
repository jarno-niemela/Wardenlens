//! Adversary round 1 of #637: the host pin `live_mask_637.rs` reads only the top level of `src/` (`fs::read_dir`, not a
//! walk) and counts only `<video`. This pin walks every directory under `src/` and every picture element a view could
//! use, so a player added in `src/stream/` or `src/api/`, or an `<img>`/`<canvas>` picture, cannot ship unmasked.

#![cfg(not(target_arch = "wasm32"))]
#![expect(
    clippy::expect_used,
    reason = "test code: a missing source must fail loudly"
)]

use std::fs;
use std::path::{Path, PathBuf};

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("a directory") {
        let path = entry.expect("an entry").path();
        if path.is_dir() {
            walk(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// (file relative to the crate, element) for every picture element written in a view, comments excluded.
fn pictures() -> Vec<(String, &'static str)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    walk(&root.join("src"), &mut files);
    let mut found = Vec::new();
    for path in files {
        let text = fs::read_to_string(&path).expect("source");
        let rel = path
            .strip_prefix(root)
            .expect("under the crate")
            .display()
            .to_string();
        if rel.ends_with("_tests.rs") {
            continue;
        }
        for line in text.lines().filter(|l| !l.trim_start().starts_with("//")) {
            for element in [
                "<video",
                "<canvas",
                "<img",
                "<picture",
                "<iframe",
                "<object",
                "<embed",
                "html::video(",
                "html::canvas(",
                "html::img(",
                "create_element(\"video\")",
                "create_element(\"canvas\")",
                "create_element(\"img\")",
            ] {
                for _ in 0..line.matches(element).count() {
                    found.push((rel.clone(), element));
                }
            }
        }
    }
    found.sort_unstable();
    found
}

/// The three videos the PR marks (two in the tile's `.tile-media`, one in `.live-full-media`), all in `src/live.rs`, and no
/// other picture element anywhere under `src/`, at any depth.
#[test]
fn every_picture_element_under_src_at_any_depth_is_one_the_mask_pin_knows() {
    let found = pictures();
    let want: Vec<(String, &str)> = vec![
        ("src/live.rs".to_owned(), "<video"),
        ("src/live.rs".to_owned(), "<video"),
        ("src/live.rs".to_owned(), "<video"),
    ];
    assert_eq!(
        found, want,
        "a picture element is not covered by tests/live_mask_637.rs (it scans only the top level of src/ and only <video)"
    );
}
