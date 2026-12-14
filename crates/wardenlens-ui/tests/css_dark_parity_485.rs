//! #485: the dark theme of `style/app.css` applies both for an explicit choice (`:root[data-theme="dark"] X`) and for the system
//! setting (`:root:not([data-theme="light"]) X` inside `@media (prefers-color-scheme: dark)`). A rule that exists in only one form
//! leaves the other with the light colours on a dark surface (the offline tile's red was 2.5:1 on `#181c23`). This parses the sheet
//! and requires, for every dark selector, the system form with the same declarations. Host only: it reads the sheet as text.

#![cfg(not(target_arch = "wasm32"))]
#![expect(
    clippy::expect_used,
    reason = "test code: a malformed sheet must fail the test loudly"
)]

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

/// Rules as (selector list, sorted declarations).
type Rules = Vec<(String, Vec<String>)>;

const EXPLICIT: &str = ":root[data-theme=\"dark\"]";
const SYSTEM: &str = ":root:not([data-theme=\"light\"])";

fn sheet() -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("style/app.css"))
        .expect("style/app.css")
}

fn strip_comments(css: &str) -> String {
    let mut out = String::new();
    let mut rest = css;
    while let Some((before, tail)) = rest.split_once("/*") {
        out.push_str(before);
        let (_, after) = tail.split_once("*/").expect("an unterminated comment");
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Declarations as a sorted list of `name: value` with whitespace collapsed.
fn declarations(body: &str) -> Vec<String> {
    let mut d: Vec<String> = body
        .split(';')
        .map(|x| x.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|x| !x.is_empty())
        .collect();
    d.sort();
    d
}

/// Rules at depth 0 and, separately, the rules inside each `@media (prefers-color-scheme: dark)` block: (selector, declarations).
fn parse(css: &str) -> (Rules, Rules) {
    let css = strip_comments(css);
    let mut top = Vec::new();
    let mut media = Vec::new();
    let mut stack: Vec<(String, bool)> = Vec::new(); // (prelude, is the dark media block)
    let mut buf = String::new();
    for c in css.chars() {
        match c {
            '{' => {
                let prelude = buf.split_whitespace().collect::<Vec<_>>().join(" ");
                let dark =
                    prelude.starts_with("@media") && prelude.contains("prefers-color-scheme: dark");
                stack.push((prelude, dark));
                buf.clear();
            }
            '}' => {
                let (prelude, _) = stack.pop().expect("an unbalanced brace");
                if !prelude.starts_with('@') {
                    let decls = declarations(&buf);
                    let in_dark = stack.last().is_some_and(|(_, d)| *d);
                    if in_dark {
                        media.push((prelude, decls));
                    } else if stack.is_empty() {
                        top.push((prelude, decls));
                    }
                }
                buf.clear();
            }
            _ => buf.push(c),
        }
    }
    assert!(stack.is_empty(), "an unbalanced brace");
    (top, media)
}

fn selectors(list: &str) -> Vec<String> {
    list.split(',')
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

/// The explicit dark selectors with their declarations, as (suffix after the root, declarations).
fn explicit(rules: &[(String, Vec<String>)]) -> Rules {
    let mut out = Vec::new();
    for (sel, d) in rules {
        for s in selectors(sel) {
            if let Some(rest) = s.strip_prefix(EXPLICIT) {
                out.push((rest.to_owned(), d.clone()));
            }
        }
    }
    out
}

fn system(rules: &[(String, Vec<String>)]) -> BTreeMap<String, Vec<String>> {
    let mut out = BTreeMap::new();
    for (sel, d) in rules {
        for s in selectors(sel) {
            if let Some(rest) = s.strip_prefix(SYSTEM) {
                out.insert(rest.to_owned(), d.clone());
            }
        }
    }
    out
}

fn gaps(css: &str) -> Vec<String> {
    let (top, media) = parse(css);
    let sys = system(&media);
    let mut bad = Vec::new();
    for (suffix, decls) in explicit(&top) {
        match sys.get(&suffix) {
            None => bad.push(format!("`{EXPLICIT}{suffix}` has no system-dark twin")),
            Some(s) if *s != decls => bad.push(format!(
                "`{EXPLICIT}{suffix}` has {decls:?} but its system-dark twin has {s:?}"
            )),
            Some(_) => {}
        }
    }
    bad
}

#[test]
fn every_explicit_dark_rule_has_a_system_dark_twin_with_the_same_declarations() {
    let found = gaps(&sheet());
    assert_eq!(found, Vec::<String>::new());
}

#[test]
fn the_check_sees_the_gaps_it_is_for() {
    // The rules this ticket repaired are present in the explicit form (the check has something to compare)...
    let (top, _) = parse(&sheet());
    let suffixes: Vec<String> = explicit(&top).into_iter().map(|(s, _)| s).collect();
    for want in [
        "",
        " .error",
        " .tile-offline",
        " .live .stale",
        " .recent-error",
    ] {
        assert!(
            suffixes.iter().any(|s| s == want),
            "{want:?} in {suffixes:?}"
        );
    }
    // ...and it fails on a missing twin, on different declarations, and passes on a matching pair.
    let a = ":root[data-theme=\"dark\"] .x { color: #fff; }";
    assert_eq!(gaps(a).len(), 1);
    let b = format!(
        "{a} @media (prefers-color-scheme: dark) {{ :root:not([data-theme=\"light\"]) .x {{ color: #000; }} }}"
    );
    assert_eq!(gaps(&b).len(), 1);
    let c = format!(
        "{a} @media (prefers-color-scheme: dark) {{ :root:not([data-theme=\"light\"]) .x {{ color:  #fff ; }} }}"
    );
    assert_eq!(gaps(&c), Vec::<String>::new());
    // A twin outside the media block does not count.
    let d = format!("{a} :root:not([data-theme=\"light\"]) .x {{ color: #fff; }}");
    assert_eq!(gaps(&d).len(), 1);
}
