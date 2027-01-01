//! Adversary round 3 of #637: the shared picture scan (`tests/pin637`).
//!
//! - `is_cfg_test_module` skips a `*_tests.rs` file when the attribute line before its `#[path]` merely *contains* `test`,
//!   so `#[cfg(not(test))]` (a module that is compiled into the bundle and never into a test build) is skipped as if it
//!   were a test module, and a picture in it is never counted.
//! - `pictures_on` matches `create_element("tag")` literally, so the other `web_sys::Document` constructors of an element
//!   (`create_element_with_str`, `create_element_ns`) and the `HtmlImageElement` constructors are not seen.

#![cfg(not(target_arch = "wasm32"))]
#![expect(
    clippy::expect_used,
    reason = "test code: a missing temporary directory must fail loudly"
)]

mod pin637;

use std::fs;
use std::path::PathBuf;

/// A fresh directory under Cargo's per-test-target scratch directory.
fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("adv_637_r3_{name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}

/// The scan still sees the videos of the tree (sanity: the module is wired): three on the Live page, one on the filter page (#832).
#[test]
fn the_scan_still_sees_the_four_videos_of_the_tree() {
    let n: usize = pin637::view_sources()
        .iter()
        .map(|(_, t)| {
            t.lines()
                .map(|l| pin637::pictures_on(l).len())
                .sum::<usize>()
        })
        .sum();
    assert_eq!(n, 4);
}

/// A module declared `#[cfg(not(test))] #[path = "x_tests.rs"]` is production code (it is compiled only *outside* tests):
/// the scan must not skip it.
#[test]
fn a_file_declared_under_cfg_not_test_is_not_skipped_as_a_test_module() {
    let dir = scratch("not_test");
    fs::write(
        dir.join("player.rs"),
        "#[cfg(not(test))]\n#[path = \"player_tests.rs\"]\nmod real_player;\n",
    )
    .expect("write");
    let module = dir.join("player_tests.rs");
    fs::write(&module, "view! { <video class=\"unmasked\"></video> }\n").expect("write");
    assert!(
        !pin637::is_cfg_test_module(&module),
        "player_tests.rs is compiled only when NOT testing, yet the pin skips it as a #[cfg(test)] module"
    );
}

/// `#[cfg(feature = "contest")]` also contains the letters `test`.
#[test]
fn a_feature_gate_whose_name_contains_test_is_not_a_test_gate() {
    let dir = scratch("feature");
    fs::write(
        dir.join("live.rs"),
        "#[cfg(feature = \"latest\")]\n#[path = \"live2_tests.rs\"]\nmod live2;\n",
    )
    .expect("write");
    let module = dir.join("live2_tests.rs");
    fs::write(&module, "view! { <video></video> }\n").expect("write");
    assert!(
        !pin637::is_cfg_test_module(&module),
        "a feature named `latest` is taken for a test gate"
    );
}

/// Every way `web_sys` builds a picture element by its tag, and the image constructors, must count.
#[test]
fn every_web_sys_constructor_of_a_picture_element_is_counted() {
    let missed = [
        "let v = document.create_element_with_str(\"video\", \"\")?;",
        "let v = document.create_element_ns(Some(XHTML), \"video\")?;",
        "let c = document.create_element_ns(Some(\"http://www.w3.org/1999/xhtml\"), \"canvas\")?;",
        "let i = web_sys::HtmlImageElement::new()?;",
        "let i = HtmlImageElement::new_with_width_and_height(320, 180)?;",
    ]
    .into_iter()
    .filter(|line| pin637::pictures_on(line).len() != 1)
    .collect::<Vec<_>>();
    assert!(
        missed.is_empty(),
        "picture elements built by these lines are not counted: {missed:#?}"
    );
}
