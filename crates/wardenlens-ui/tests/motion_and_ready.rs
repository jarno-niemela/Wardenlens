//! #494 (ADR 0011 section 5 items 4 and 6): the stylesheet carries the reduced-motion rule the browser tests
//! rely on, and the readiness attribute is set from one place with the name the harness waits for.

#![expect(
    clippy::expect_used,
    clippy::string_slice,
    reason = "test helper code: a failing helper must fail the test loudly; the scan does bounded offset arithmetic"
)]

use std::fs;
use std::path::Path;

fn read(rel: &str) -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)).expect("a UTF-8 file")
}

/// The text with every run of whitespace squeezed to one space, so that the rule is compared, not its layout.
fn squeezed(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The rule exactly as ADR 0011 section 5 item 4 (a) requires it.
const RULE: &str = "@media (prefers-reduced-motion: reduce) { *, *::before, *::after { animation: none !important; transition: none !important; } }";

#[test]
fn the_stylesheet_has_the_reduced_motion_rule_of_the_adr() {
    let css = squeezed(&read("style/app.css"));
    assert_eq!(
        css.matches(RULE).count(),
        1,
        "the rule is missing or repeated"
    );
}

/// The rule is a top-level `@media`: nested in another block it would apply only under that block's condition.
#[test]
fn the_reduced_motion_rule_is_at_the_top_level_of_the_stylesheet() {
    let css = read("style/app.css");
    let at = css
        .find("@media (prefers-reduced-motion: reduce)")
        .expect("the rule");
    // Comments hold no braces in this file; count the braces before the rule.
    let before = &css[..at];
    assert_eq!(
        before.matches('{').count(),
        before.matches('}').count(),
        "the rule is inside another block"
    );
}

/// Nothing in the stylesheet takes the rule back: no later declaration of `animation` or `transition` can beat a
/// rule that is `!important`, but the page must not animate when the preference is not emulated either, so the
/// shell declares none.
#[test]
fn the_shell_declares_no_animation_or_transition_of_its_own() {
    let css = read("style/app.css");
    let outside_rule = squeezed(&css).replace(RULE, "");
    for word in ["animation", "transition", "@keyframes"] {
        assert!(
            !outside_rule.contains(word),
            "the stylesheet declares `{word}` outside the reduced-motion rule: a UI animation needs its own test"
        );
    }
}

/// The attribute is written in one place (`web::set_ready`), under the name of `ready::ATTRIBUTE`, and nowhere
/// else spells it: a second writer could set it while work is still scheduled.
#[test]
fn the_readiness_attribute_has_one_writer_and_one_spelling() {
    // Every file of the crate that can spell it: all of `src/` (walked, so a new file is covered), the template
    // and the stylesheet.
    let mut files = vec!["index.template.html".to_owned(), "style/app.css".to_owned()];
    walk_src(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        "src",
        &mut files,
    );
    assert!(files.len() >= 10, "the walk found only {files:?}");
    let mut spellings = Vec::new();
    for rel in &files {
        // A string literal: the doc comments name the attribute, and may.
        if read(rel).contains("\"data-wl-ready\"") {
            spellings.push(rel.as_str());
        }
    }
    assert_eq!(
        spellings,
        ["src/ready.rs"],
        "`data-wl-ready` is spelled as a literal outside src/ready.rs"
    );
    let web = read("src/web.rs");
    assert!(web.contains("crate::ready::ATTRIBUTE"));
    for rel in ["src/app.rs", "src/live.rs"] {
        let text = read(rel);
        assert!(
            !text.contains("set_attribute"),
            "{rel} writes an attribute itself"
        );
        assert!(
            !text.contains("ATTRIBUTE"),
            "{rel} names the attribute: use `set_ready`"
        );
    }
}

/// The relative paths of every file under `dir`, recursively.
fn walk_src(dir: &Path, rel: &str, out: &mut Vec<String>) {
    for entry in fs::read_dir(dir).expect("readable directory") {
        let entry = entry.expect("entry");
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let here = format!("{rel}/{name}");
        if path.is_dir() {
            walk_src(&path, &here, out);
        } else {
            out.push(here);
        }
    }
}
