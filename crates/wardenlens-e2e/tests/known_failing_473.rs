//! Every test behind the `known-failing` feature says why it is not run and which issue tracks it (ADR 0011 section 9,
//! #473): such a test is neither run nor counted by `scripts/gate-ui`, so an `#[ignore]` reason with an issue number
//! (`#NNN`) is what keeps it from being forgotten. Pure text over this crate's own sources: no Chrome.

use std::path::{Path, PathBuf};

/// The only form of the feature gate that is allowed, on a line of its own.
const GATE: &str = "#[cfg(feature = \"known-failing\")]";

/// Every line holding the text `known-failing` that is a violation (1-based). The text may appear only as the exact
/// single-line [`GATE`] on an attribute block (a run of `#[...]`, `///` and `//` lines) directly attached to
///
/// - a `fn` (the block then holds at most the gate, doc and comment lines and `#[ignore = "..."]`: a helper; or any
///   other attribute, which makes it a test, and then a single-line `#[ignore = "... #NNN ..."]` is needed), or
/// - a `use` (it cannot hide a test).
///
/// Every other occurrence (an inner `#![cfg(...)]`, a cfg on a `mod`, `all(...)`, `cfg_attr`, a multi-line cfg, other
/// spacing, a string or a comment) is a violation: it could make a test vanish from `scripts/gate-ui` unnoticed.
///
/// Comment lines inside an attribute block are allowed (and their text is never an issue number).
fn violations(text: &str) -> Vec<usize> {
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let in_block = |l: &str| l.starts_with("#[") || l.starts_with("//");
    let mut found = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if !line.contains("known-failing") {
            continue;
        }
        if *line != GATE || !gate_is_attached_properly(&lines, i, in_block) {
            found.push(i.saturating_add(1));
        }
    }
    found
}

fn gate_is_attached_properly(lines: &[&str], at: usize, in_block: impl Fn(&str) -> bool) -> bool {
    let mut start = at;
    while start > 0
        && lines
            .get(start.saturating_sub(1))
            .is_some_and(|l| in_block(l))
    {
        start = start.saturating_sub(1);
    }
    let mut end = at;
    while lines.get(end).is_some_and(|l| in_block(l)) {
        end = end.saturating_add(1);
    }
    let block = lines.get(start..end).unwrap_or_default();
    let Some(item) = lines.get(end) else {
        return false;
    };
    if item.starts_with("use ") {
        return true;
    }
    if !is_fn(item) {
        return false;
    }
    // Attributes other than the gate, `ignore`, docs and comments make the fn a test (or a test-like item).
    let is_test = block
        .iter()
        .any(|l| l.starts_with("#[") && *l != GATE && !l.starts_with("#[ignore"));
    !is_test || block.iter().any(|l| ignore_cites_issue(l))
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
    files.retain(|f| f.file_name().is_some_and(|n| n != "known_failing_473.rs"));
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
