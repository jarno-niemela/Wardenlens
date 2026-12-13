//! The shared scan of the two #637 pins (`live_mask_637.rs`, `adv_637_r1.rs`): which source files are views, and how many
//! picture elements a line writes.
//!
//! Limits, stated: the scan is textual. A line is lowercased first (so `create_element("VIDEO")` and `<Video` count), a
//! line that starts with `//` is skipped, and the builders are matched as `video(`, `img(` and `canvas(` when the character
//! before is not part of an identifier (that is `html::video(`, `leptos::html::video(` and a bare `video()` after
//! `use leptos::html::video`), plus the same names inside a `use ...html::{...}` list. A picture made by a name that is
//! built at run time (`create_element(tag)`) is not seen; nor is one inside a macro that builds the name. Test modules that
//! live in the same file (`#[cfg(test)] mod tests { ... }`) are scanned like the rest.
#![expect(
    clippy::expect_used,
    clippy::string_slice,
    reason = "test code: a missing source must fail loudly"
)]

use std::fs;
use std::path::{Path, PathBuf};

/// Every `.rs` file under `dir`, at any depth.
pub(crate) fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("a directory") {
        let path = entry.expect("an entry").path();
        if path.is_dir() {
            walk(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Whether `path` (`x_tests.rs`) is a test module that a sibling declares with `#[cfg(..test..)]` and `#[path = "x_tests.rs"]`.
/// Any other file whose name ends in `_tests.rs` is scanned: the name alone proves nothing.
pub(crate) fn is_cfg_test_module(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let Some(dir) = path.parent() else {
        return false;
    };
    let attr = format!("#[path = \"{name}\"]");
    let mut siblings = Vec::new();
    for entry in fs::read_dir(dir).expect("a directory") {
        let p = entry.expect("an entry").path();
        if p != path && p.extension().is_some_and(|e| e == "rs") {
            siblings.push(p);
        }
    }
    siblings.into_iter().any(|p| {
        let text = fs::read_to_string(&p).expect("source");
        let lines: Vec<&str> = text.lines().map(str::trim).collect();
        lines.iter().enumerate().any(|(i, l)| {
            *l == attr
                && i.checked_sub(1)
                    .and_then(|j| lines.get(j))
                    .is_some_and(|prev| prev.starts_with("#[cfg(") && prev.contains("test"))
        })
    })
}

/// The source files of `src/` that are views (every file but the `#[cfg(test)]` test modules), as (path, text).
pub(crate) fn view_sources() -> Vec<(PathBuf, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    walk(&root.join("src"), &mut files);
    assert!(
        files.iter().any(|f| f.ends_with("stream/socket.rs"))
            && files.iter().any(|f| f.ends_with("live.rs")),
        "the walk of src/ did not reach src/stream/socket.rs and src/live.rs: {files:?}"
    );
    files
        .into_iter()
        .filter(|f| !f.to_string_lossy().ends_with("_tests.rs") || !is_cfg_test_module(f))
        .map(|f| {
            let text = fs::read_to_string(&f).expect("source");
            (f, text)
        })
        .collect()
}

/// The picture elements written on `line`, one entry per occurrence.
pub(crate) fn pictures_on(line: &str) -> Vec<&'static str> {
    if line.trim_start().starts_with("//") {
        return Vec::new();
    }
    let l = line.to_ascii_lowercase();
    let mut out = Vec::new();
    for tag in ["video", "canvas", "img"] {
        let markup = format!("<{tag}");
        for _ in 0..l.matches(markup.as_str()).count() {
            out.push(match tag {
                "video" => "<video",
                "canvas" => "<canvas",
                _ => "<img",
            });
        }
        let created = format!("create_element(\"{tag}\")");
        out.extend(std::iter::repeat_n(
            "create_element",
            l.matches(created.as_str()).count(),
        ));
        // A builder call: `video(` not preceded by an identifier character.
        let call = format!("{tag}(");
        for (at, _) in l.match_indices(call.as_str()) {
            let before = l[..at].chars().next_back();
            if !before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                out.push("builder");
            }
        }
        // `use leptos::html::{a, video, b};`: a bare import of the builder.
        if l.contains("html::{") || (l.trim_start().starts_with("use ") && l.contains("html::")) {
            let words = l.split(|c: char| !(c.is_alphanumeric() || c == '_'));
            if words.clone().any(|w| w == tag) && !l.contains(&format!("html::{tag}(")) {
                out.push("import");
            }
        }
    }
    out
}
