//! Every test behind the `known-failing` feature says why it is not run and which issue tracks it (ADR 0011 section 9,
//! #473): such a test is neither run nor counted by `scripts/gate-ui`, so an `#[ignore]` reason with an issue number
//! (`#NNN`) is what keeps it from being forgotten. Pure text over this crate's own sources: no Chrome.

use std::path::{Path, PathBuf};

/// The only form of the feature gate that is allowed, on a line of its own.
const GATE: &str = "#[cfg(feature = \"known-failing\")]";

/// Every line holding the text `known-failing` that is a violation (1-based). The text may appear only as the exact
/// single-line [`GATE`] on an attribute block (a run of `#[...]` lines, `///` and `//` lines, `/* ... */` comments and
/// blank lines) directly attached to
///
/// - a `fn` (the block then holds at most the gate, doc and comment lines and `#[ignore = "..."]`: a helper; or any
///   other attribute, which makes it a test, and then a single-line `#[ignore = "... #NNN ..."]` is needed), or
/// - a `use` (it cannot hide a test).
///
/// Every other occurrence (an inner `#![cfg(...)]`, a cfg on a `mod`, `all(...)`, `cfg_attr`, a multi-line cfg, other
/// spacing, a string or a comment) is a violation: it could make a test vanish from `scripts/gate-ui` unnoticed.
///
/// Comment lines inside an attribute block are allowed (and their text is never an issue number, nor an attribute: a
/// line inside a block comment that looks like `#[ignore = "#1"]` is a comment). A blank line inside the block is
/// SKIPPED, as rustc does: it cannot end the block and so turn a test into something that looks like a helper.
///
/// Known residual (ADR 0011 section 9): a gated helper or `use` may shadow a name a glob import provides; the gate does
/// not look for it, because the feature is off in `scripts/gate-ui`.
fn violations(text: &str) -> Vec<usize> {
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let scanned = classify(&lines);
    let mut found = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if !line.contains("known-failing") {
            continue;
        }
        if *line != GATE || !gate_is_attached_properly(&lines, &scanned, i) {
            found.push(i.saturating_add(1));
        }
    }
    found
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// A single-line `#[...]` attribute, outside every block comment.
    Attr,
    /// A `//` line outside a block comment, or a line of a `/* ... */` comment (the whole line, ending with `*/` when it
    /// starts one).
    Comment,
    Blank,
    Other,
}

#[derive(Clone, Copy, Debug)]
struct Scanned {
    kind: Kind,
    /// The line's comment state cannot be trusted: it touches a block comment and holds a `"` (it may be inside a
    /// string literal, where `/*` opens nothing) or a `#[` (an attribute rustc may or may not see). A block holding
    /// such a line is flagged, whatever else it holds.
    suspicious: bool,
}

/// What `/*` and `*/` do to one line, from the nesting `depth` it starts at (Rust block comments nest; `//` inside a
/// comment is inert, and outside one it ends the scan of the line).
struct Pass {
    depth_after: usize,
    /// The line touches a block comment: it starts inside one or holds a `/*`.
    touches: bool,
    /// Some code follows the `*/` that brought the depth back to 0.
    code_after_close: bool,
}

fn scan_line(line: &str, mut depth: usize) -> Pass {
    let bytes = line.as_bytes();
    let mut touches = depth > 0;
    let mut closed_at = None;
    let mut i = 0;
    while i < bytes.len() {
        let pair = bytes.get(i..i.saturating_add(2));
        if pair == Some(b"/*") {
            depth = depth.saturating_add(1);
            touches = true;
            closed_at = None;
            i = i.saturating_add(2);
        } else if pair == Some(b"*/") && depth > 0 {
            depth = depth.saturating_sub(1);
            i = i.saturating_add(2);
            if depth == 0 {
                closed_at = Some(i);
            }
        } else if pair == Some(b"//") && depth == 0 {
            break;
        } else {
            i = i.saturating_add(1);
        }
    }
    let code_after_close =
        closed_at.is_some_and(|at| line.get(at..).is_some_and(|r| !r.trim().is_empty()));
    Pass {
        depth_after: depth,
        touches,
        code_after_close,
    }
}

/// What each (trimmed) line is, with the nesting depth of block comments tracked across lines. A line starting inside a
/// block comment, or with `/*`, is a comment line; one where the comment ends and code follows is `Other` (the block
/// ends there and the scanner does not guess). Fail closed: a line touching a block comment that holds a `"` or a
/// `#[` is `suspicious`. A comment that never closes swallows the rest of the file, so a block in it has no item.
fn classify(lines: &[&str]) -> Vec<Scanned> {
    let mut depth = 0usize;
    let mut out = Vec::with_capacity(lines.len());
    for l in lines {
        let started_inside = depth > 0;
        let pass = scan_line(l, depth);
        let kind = if started_inside || l.starts_with("/*") {
            if pass.code_after_close {
                Kind::Other
            } else {
                Kind::Comment
            }
        } else if l.starts_with("//") {
            Kind::Comment
        } else if l.starts_with("#[") {
            Kind::Attr
        } else if l.is_empty() {
            Kind::Blank
        } else {
            Kind::Other
        };
        let suspicious = pass.touches && (l.contains('"') || l.contains("#["));
        depth = pass.depth_after;
        out.push(Scanned { kind, suspicious });
    }
    out
}

fn gate_is_attached_properly(lines: &[&str], scanned: &[Scanned], at: usize) -> bool {
    let in_block = |i: usize| scanned.get(i).is_some_and(|s| s.kind != Kind::Other);
    let mut start = at;
    while start > 0 && in_block(start.saturating_sub(1)) {
        start = start.saturating_sub(1);
    }
    let mut end = at;
    while in_block(end) {
        end = end.saturating_add(1);
    }
    let block = lines.get(start..end).unwrap_or_default();
    let block_scanned = scanned.get(start..end).unwrap_or_default();
    if block_scanned.iter().any(|s| s.suspicious) {
        return false;
    }
    let Some(item) = lines.get(end) else {
        return false;
    };
    if item.starts_with("use ") {
        return true;
    }
    if !is_fn(item) {
        return false;
    }
    // Any `#[` line other than the gate and `ignore`, whatever its kind (as strict as the old line scanner), makes the
    // fn a test or test-like. The gate and the counted `#[ignore = "..."]` are real attributes, not comment lines: a
    // line that touches a block comment and holds `#[` (every such line holds `"` too) is `suspicious`, so a gate or
    // an ignore inside a comment flags the whole block before this point.
    let is_test = block
        .iter()
        .any(|l| l.starts_with("#[") && *l != GATE && !l.starts_with("#[ignore"));
    let cites = block.iter().any(|l| ignore_cites_issue(l));
    !is_test || cites
}

fn is_fn(item: &str) -> bool {
    let mut rest = item;
    if let Some(r) = rest.strip_prefix("pub") {
        rest = match r.strip_prefix('(').and_then(|r| r.split_once(')')) {
            Some((_, after)) => after,
            None => r,
        }
        .trim_start();
    }
    rest.strip_prefix("async ")
        .unwrap_or(rest)
        .starts_with("fn ")
}

fn ignore_cites_issue(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("#[ignore = \"") else {
        return false;
    };
    let Some((reason, _)) = rest.split_once('"') else {
        return false;
    };
    reason.match_indices('#').any(|(i, _)| {
        reason
            .get(i.saturating_add(1)..)
            .is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))
    })
}

fn sources(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            sources(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
    Ok(())
}

/// The scanner's own file holds the shapes as text, so it is left out, by its FULL path: another file of the same name
/// in another directory is still scanned.
fn exclude_own(files: &mut Vec<PathBuf>, own: &Path) {
    files.retain(|f| f != own);
}

#[test]
fn only_the_scanners_own_path_is_excluded_not_its_file_name() {
    let own = Path::new("/c/tests/known_failing_473.rs");
    let mut files = vec![
        own.to_path_buf(),
        PathBuf::from("/c/tests/common/known_failing_473.rs"),
        PathBuf::from("/c/src/known_failing_473.rs"),
        PathBuf::from("/c/tests/other.rs"),
    ];
    exclude_own(&mut files, own);
    assert_eq!(
        files,
        [
            PathBuf::from("/c/tests/common/known_failing_473.rs"),
            PathBuf::from("/c/src/known_failing_473.rs"),
            PathBuf::from("/c/tests/other.rs"),
        ]
    );
}

/// What the scanner passes: the exact gate on a test with an issue-numbered ignore (either attribute order, docs and
/// comments between), a helper `fn` and a `use`.
#[test]
fn the_scanner_passes_what_it_may() {
    let ok = "#[tokio::test]\n#[cfg(feature = \"known-failing\")]\n#[ignore = \"fails until #586: x\"]\nasync fn a() {}\n";
    assert_eq!(violations(ok), Vec::<usize>::new());
    let reversed = "#[ignore = \"#12\"]\n#[cfg(feature = \"known-failing\")]\n#[test]\nfn a() {}\n";
    assert_eq!(violations(reversed), Vec::<usize>::new());
    let doc_between =
        "#[test]\n/// why\n#[cfg(feature = \"known-failing\")]\n#[ignore = \"#7\"]\nfn a() {}\n";
    assert_eq!(violations(doc_between), Vec::<usize>::new());
    // Comment lines inside the block are allowed (decision: allowed, and their text is never an issue number).
    let comment_between = "#[test]\n// fails today\n#[cfg(feature = \"known-failing\")]\n#[ignore = \"#7\"]\nfn a() {}\n";
    assert_eq!(violations(comment_between), Vec::<usize>::new());
    // A `/* */` comment line (one line, or several) between attributes does not end the block, nor does a blank line.
    let block_comment = "#[test]\n/* fails today */\n#[cfg(feature = \"known-failing\")]\n/* and\n   more */\n#[ignore = \"#7\"]\nfn a() {}\n";
    assert_eq!(violations(block_comment), Vec::<usize>::new());
    let blank_between =
        "#[test]\n\n#[cfg(feature = \"known-failing\")]\n\n#[ignore = \"#7\"]\n\nfn a() {}\n";
    assert_eq!(violations(blank_between), Vec::<usize>::new());
    let helper_blank = "}\n\n#[cfg(feature = \"known-failing\")]\n\n/* c */\nfn helper() {}\n";
    assert_eq!(violations(helper_blank), Vec::<usize>::new());
    // `//` is inert inside a block comment: `// */` closes it, so the ignore after it is a real attribute.
    let slashes_inert =
        "#[test]\n#[cfg(feature = \"known-failing\")]\n/*\n// */\n#[ignore = \"#7\"]\nfn a() {}\n";
    assert_eq!(violations(slashes_inert), Vec::<usize>::new());
    // Nested comments close as deep as they opened.
    let nested = "#[test]\n#[cfg(feature = \"known-failing\")]\n/* a /* b */ c */\n/* /* x\n*/ */\n#[ignore = \"#7\"]\nfn a() {}\n";
    assert_eq!(violations(nested), Vec::<usize>::new());
    let indented = "    #[test]\n    #[cfg(feature = \"known-failing\")]\n    #[ignore = \"#7\"]\n    pub(crate) async fn a() {}\n";
    assert_eq!(violations(indented), Vec::<usize>::new());
    // A helper and an import are not tests: the exact gate on them needs no issue number.
    let helper = "#[cfg(feature = \"known-failing\")]\nfn empty_block_png() {}\n#[cfg(feature = \"known-failing\")]\nuse std::time::Duration;\n";
    assert_eq!(violations(helper), Vec::<usize>::new());
}

/// A test whose ignore does not name an issue is flagged, whatever the failure of the ignore (the first violation is
/// the gate's line, 2), and a second item is not covered by the first one's ignore.
#[test]
fn the_scanner_flags_a_test_without_an_issue_number() {
    for (name, bad) in [
        (
            "no ignore",
            "#[test]\n#[cfg(feature = \"known-failing\")]\nfn a() {}\n",
        ),
        (
            "bare ignore",
            "#[test]\n#[cfg(feature = \"known-failing\")]\n#[ignore]\nfn a() {}\n",
        ),
        (
            "no number",
            "#[test]\n#[cfg(feature = \"known-failing\")]\n#[ignore = \"fails\"]\nfn a() {}\n",
        ),
        (
            "hash without digit",
            "#[test]\n#[cfg(feature = \"known-failing\")]\n#[ignore = \"see #x\"]\nfn a() {}\n",
        ),
        (
            "number without hash",
            "#[tokio::test]\n#[cfg(feature = \"known-failing\")]\n#[ignore = \"issue 586\"]\nasync fn a() {}\n",
        ),
        (
            "number only in a comment line",
            "#[test]\n#[cfg(feature = \"known-failing\")]\n#[ignore = \"x\"]\n// #12\nfn a() {}\n",
        ),
        (
            "a test attribute the scanner does not know by name",
            "#[rstest]\n#[cfg(feature = \"known-failing\")]\nfn a() {}\n",
        ),
        (
            "a multi-line ignore",
            "#[test]\n#[cfg(feature = \"known-failing\")]\n#[ignore = \"x\n#12\"]\nfn a() {}\n",
        ),
    ] {
        assert_eq!(violations(bad), vec![2], "{name}");
    }
    let two = "#[test]\n#[cfg(feature = \"known-failing\")]\n#[ignore = \"#1\"]\nfn a() {}\n#[test]\n#[cfg(feature = \"known-failing\")]\nfn b() {}\n";
    assert_eq!(violations(two), vec![6]);
}

/// `/* */` comment lines and blank lines between the attributes do not end the block, so a test stays a test; block
/// comments nest, `//` is inert inside one, and a comment whose state cannot be trusted flags the block (#638).
#[test]
fn a_block_comment_or_blank_line_between_attributes_does_not_end_the_block() {
    for (name, bad, line) in [
        (
            "a block comment before the gate",
            "#[test]\n/* x */\n#[cfg(feature = \"known-failing\")]\nfn a() {}\n",
            3,
        ),
        (
            "a block comment after the gate",
            "#[test]\n#[cfg(feature = \"known-failing\")]\n/* x */\nfn a() {}\n",
            2,
        ),
        (
            "a multi-line block comment before the gate",
            "#[test]\n/*\n x\n*/\n#[cfg(feature = \"known-failing\")]\nfn a() {}\n",
            5,
        ),
        (
            "a block comment holding a number",
            "#[test]\n#[cfg(feature = \"known-failing\")]\n#[ignore = \"x\"]\n/* #12 */\nfn a() {}\n",
            2,
        ),
        (
            "an ignore with a number inside a block comment",
            "#[test]\n#[cfg(feature = \"known-failing\")]\n/*\n#[ignore = \"#12\"]\n*/\nfn a() {}\n",
            2,
        ),
        (
            "a blank line between the test attribute and the gate",
            "#[test]\n\n#[cfg(feature = \"known-failing\")]\nfn a() {}\n",
            3,
        ),
        (
            "a blank line between the gate and the fn",
            "#[test]\n#[cfg(feature = \"known-failing\")]\n\nfn a() {}\n",
            2,
        ),
        (
            "a blank line between the ignore and a test attribute",
            "#[cfg(feature = \"known-failing\")]\n#[ignore = \"fails\"]\n\n#[test]\nfn a() {}\n",
            1,
        ),
        (
            "a block comment closed on a line that holds code",
            "#[cfg(feature = \"known-failing\")]\n/* x\n*/ mod m {}\nfn a() {}\n",
            1,
        ),
    ] {
        assert_eq!(violations(bad), vec![line], "{name}");
    }
}

/// Block comments nest, `//` is inert inside one, and a comment whose state cannot be trusted (a `"` or a `#[` on a
/// line that touches it) flags the block, so none of these shapes hides a test rustc sees (#638 round 1).
#[test]
fn a_comment_whose_state_is_unclear_flags_the_block() {
    for (name, bad, line) in [
        (
            "security repro 1: a nested comment swallows the ignore (`// */` closes it)",
            "#[test]\n#[cfg(feature = \"known-failing\")]\n/* /* */\n#[ignore = \"#123\"]\n// */\nfn a() {}\n",
            2,
        ),
        (
            "security repro 2: a `/*` line inside a string literal",
            "const S: &str = \"\n/*\";\n#[test]\n#[cfg(feature = \"known-failing\")]\n// */\nfn a() {}\n",
            4,
        ),
        (
            "adversary: a nested comment hides a mod of tests behind a helper fn",
            "#[cfg(feature = \"known-failing\")]\n/* /* */\nfn helper() {}\n// */\nmod m {\n    #[test]\n    fn a() {}\n}\n",
            1,
        ),
        (
            "the gate inside a block comment is no attribute",
            "#[test]\n/*\n#[cfg(feature = \"known-failing\")]\n*/\nfn a() {}\n",
            3,
        ),
        (
            "a `#[` line inside a multi-line comment in the block",
            "#[cfg(feature = \"known-failing\")]\n/*\n#[test]\n*/\n#[ignore = \"#7\"]\nfn a() {}\n",
            1,
        ),
        (
            "a `\"` on the line that opens a comment",
            "#[cfg(feature = \"known-failing\")]\n#[ignore = \"#7\"] /* \"\n*/\nfn a() {}\n",
            1,
        ),
        (
            "a `\"` on a line inside the comment",
            "#[test]\n#[cfg(feature = \"known-failing\")]\n/*\n \"\n*/\n#[ignore = \"#7\"]\nfn a() {}\n",
            2,
        ),
        (
            "a comment that never closes",
            "#[test]\n#[cfg(feature = \"known-failing\")]\n#[ignore = \"#7\"]\n/* x\nfn a() {}\n",
            2,
        ),
    ] {
        assert_eq!(violations(bad), vec![line], "{name}");
    }
}

/// The scanner kills its mutants: a test without an ignore, with an ignore that has no issue number, with a `#` but no
/// digit, and with the attributes in either order; it passes the helpers that are not tests; and it flags every shape
/// of the gate that is not the exact single-line form on a `fn` or a `use` (the adversary's round-2 shapes included).
#[test]
fn the_scanner_flags_what_it_must() {
    // The shapes that hide a test without an issue number (adversary round 2) and the other spellings.
    for (name, bad) in [
        (
            "a file-level inner cfg",
            "#![cfg(feature = \"known-failing\")]\n\n#[test]\n#[ignore]\nfn a() {}\n",
        ),
        (
            "a cfg on a module",
            "#[cfg(feature = \"known-failing\")]\nmod m {\n    #[test]\n    #[ignore]\n    fn a() {}\n}\n",
        ),
        (
            "the feature inside all(...)",
            "#[test]\n#[cfg(all(feature = \"known-failing\"))]\n#[ignore = \"fails\"]\nfn a() {}\n",
        ),
        (
            "the feature beside another predicate",
            "#[test]\n#[cfg(all(unix, feature = \"known-failing\"))]\n#[ignore = \"fails\"]\nfn a() {}\n",
        ),
        (
            "a multi-line cfg",
            "#[test]\n#[cfg(\n    feature = \"known-failing\"\n)]\n#[ignore = \"fails\"]\nfn a() {}\n",
        ),
        (
            "cfg_attr",
            "#[test]\n#[cfg_attr(feature = \"known-failing\", ignore)]\nfn a() {}\n",
        ),
        (
            "other spacing",
            "#[test]\n#[cfg(feature=\"known-failing\")]\n#[ignore = \"fails\"]\nfn a() {}\n",
        ),
        (
            "a cfg on an impl",
            "#[cfg(feature = \"known-failing\")]\nimpl T {\n}\n",
        ),
        (
            "a gate at the end of the file",
            "#[cfg(feature = \"known-failing\")]\n",
        ),
        (
            "the text in a macro, a string or a comment",
            "fn a() { if cfg!(feature = \"known-failing\") {} }\n// known-failing\nconst S: &str = \"known-failing\";\n",
        ),
    ] {
        assert!(!violations(bad).is_empty(), "{name}: passed");
    }
    assert_eq!(
        violations("fn a() { if cfg!(feature = \"known-failing\") {} }\n// known-failing\n").len(),
        2
    );
}

#[test]
fn every_known_failing_test_is_ignored_with_an_issue_number() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for d in ["src", "tests"] {
        sources(&root.join(d), &mut files).unwrap();
    }
    // The scanner's own test file holds the shapes as text.
    exclude_own(&mut files, &root.join("tests/known_failing_473.rs"));
    assert!(files.len() > 20, "found only {} sources", files.len());
    let mut seen = 0;
    let mut bad = Vec::new();
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        seen += text.matches("#[cfg(feature = \"known-failing\")]").count();
        for line in violations(&text) {
            bad.push(format!("{}:{line}", f.display()));
        }
    }
    // The feature is in use today (guards against a scanner that silently looks at nothing).
    assert!(seen >= 5, "only {seen} known-failing attributes found");
    assert!(
        bad.is_empty(),
        "a known-failing test needs #[ignore = \"... #NNN ...\"]: {bad:?}"
    );
}

/// Adversary #638 r1: shapes the scanner flagged before #638 (a line that is not an attribute, `//` comment or the
/// item ended the block) that the new `/* */` handling now passes, although rustc attaches the gate to a test without
/// an issue-numbered ignore, or to a `mod` of tests. Rust block comments NEST, and a `/*` at the start of a line inside
/// a multi-line string literal opens no comment.
#[test]
fn the_block_comment_handling_does_not_hide_a_test_rustc_sees() {
    let mut missed = Vec::new();
    for (name, bad) in [
        (
            "a nested block comment: rustc's comment swallows the ignore",
            "#[test]\n#[cfg(feature = \"known-failing\")]\n/* /* */\n#[ignore = \"fails until #12\"]\n// */\nfn a() {}\n",
        ),
        (
            "a nested block comment: rustc attaches the gate to a mod, the scanner sees a helper fn",
            "#[cfg(feature = \"known-failing\")]\n/* /* */\nfn helper() {}\n// */\nmod m {\n    #[test]\n    fn a() {}\n}\n",
        ),
        (
            "a `/*` line inside a string literal: the scanner thinks the test is a comment",
            "const S: &str = \"\n/*\";\n#[test]\n#[cfg(feature = \"known-failing\")]\nfn a() {}\n// */\nfn helper() {}\n",
        ),
    ] {
        if violations(bad).is_empty() {
            missed.push(name);
        }
    }
    assert!(missed.is_empty(), "the scanner passed: {missed:#?}");
}
