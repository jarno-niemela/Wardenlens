//! Adversary round 1 of #637: the host pin `live_mask_637.rs` reads only the top level of `src/` (`fs::read_dir`, not a
//! walk) and counts only `<video`. This pin walks every directory under `src/` and every picture element a view could
//! use, so a player added in `src/stream/` or `src/api/`, or an `<img>`/`<canvas>` picture, cannot ship unmasked.

#![cfg(not(target_arch = "wasm32"))]
#![expect(
    clippy::expect_used,
    reason = "test code: a missing source must fail loudly"
)]

mod pin637;

/// (file relative to the crate, element) for every picture element written in a view, comments excluded.
fn pictures() -> Vec<(String, &'static str)> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut found = Vec::new();
    for (path, text) in pin637::view_sources() {
        let rel = path
            .strip_prefix(root)
            .expect("under the crate")
            .display()
            .to_string();
        for line in text.lines() {
            for element in pin637::pictures_on(line) {
                found.push((rel.clone(), element));
            }
        }
        // Elements `pictures_on` does not know (a frame, a plug-in) are listed too, on non-comment lines.
        for line in text.lines().filter(|l| !l.trim_start().starts_with("//")) {
            for element in ["<picture", "<iframe", "<object", "<embed"] {
                for _ in 0..line.to_ascii_lowercase().matches(element).count() {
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
