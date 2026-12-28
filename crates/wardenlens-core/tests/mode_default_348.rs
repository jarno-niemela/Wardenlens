//! The default operating mode is constructed in one place, `effective_or_default` (#348, ADR 0014
//! section 5). Two guards: `Mode` has no `Default`, and no production source outside
//! `core::mode` names the lowest mode except the lines listed here.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use wardenlens_core::mode::Mode;

/// Does not compile when `Mode` implements `Default`: the marker is then ambiguous.
#[test]
fn mode_has_no_default() {
    trait NotDefault<Marker> {
        fn check() {}
    }
    impl<T> NotDefault<()> for T {}
    impl<T: Default> NotDefault<u8> for T {}
    <Mode as NotDefault<_>>::check();
}

/// What names the lowest mode, or picks a mode without naming it.
const NEEDLES: [&str; 6] = [
    "Privacy",
    "\"privacy\"",
    "Mode::ALL",
    "Mode::Agents",
    "Mode::Backup",
    "Mode::Full",
];

/// The production lines that may hold a needle, by file (relative to `crates/`).
const ALLOWED: &[(&str, &str)] = &[
    // Until #357 passes the effective mode to the event sources of `serve`.
    (
        "wardenlens-cli/src/commands/serve/sources.rs",
        "let (_, mode) = watch::channel(Mode::Privacy);",
    ),
    // The needed mode of a config key, not a default.
    (
        "wardenlens-core/src/config/gate.rs",
        "(\"restream.upstream\", Mode::Privacy),",
    ),
    (
        "wardenlens-core/src/config/gate.rs",
        "(\"restream.direct\", Mode::Privacy),",
    ),
    (
        "wardenlens-core/src/config/gate.rs",
        "(\"api.allow_public_bind\", Mode::Full),",
    ),
    (
        "wardenlens-core/src/config/gate.rs",
        "(\"update.check\", Mode::Full),",
    ),
    // The default of the ceiling `mode.max` (ADR 0014 section 5), not of the mode.
    (
        "wardenlens-core/src/config/gate.rs",
        "None => Ok(Mode::Privacy),",
    ),
    // The one default.
    (
        "wardenlens-core/src/mode/store.rs",
        "stored.unwrap_or(Mode::Privacy)",
    ),
];

/// The vocabulary itself: the enum, its names and the policy table.
const VOCABULARY: &str = "wardenlens-core/src/mode/mod.rs";

fn is_test_file(relative: &str) -> bool {
    relative
        .split('/')
        .any(|part| part == "tests" || part == "tests.rs" || part.ends_with("_tests.rs"))
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            rust_files(&entry.path(), out)?;
        } else if entry.path().extension().is_some_and(|e| e == "rs") {
            out.push(entry.path());
        }
    }
    Ok(())
}

/// The trimmed lines of `source` that hold a needle, without comment lines and without inline
/// `#[cfg(test)] mod name { .. }` blocks (which rustfmt closes with a brace in column 0).
fn hits(source: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut lines = source.lines().peekable();
    while let Some(line) = lines.next() {
        let opens_test_module = line == "#[cfg(test)]"
            && lines
                .peek()
                .is_some_and(|next| next.starts_with("mod ") && next.ends_with('{'));
        if opens_test_module {
            lines.by_ref().find(|l| *l == "}");
            continue;
        }
        let code = line.trim();
        if !code.starts_with("//") && NEEDLES.iter().any(|n| code.contains(n)) {
            found.push(code.to_owned());
        }
    }
    found
}

#[test]
fn no_other_module_constructs_a_default_mode() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    for entry in fs::read_dir(crates).unwrap() {
        let src = entry.unwrap().path().join("src");
        if src.is_dir() {
            rust_files(&src, &mut files).unwrap();
        }
    }
    let mut found = Vec::new();
    for file in &files {
        let relative = file.strip_prefix(crates).unwrap().to_str().unwrap();
        if relative != VOCABULARY && !is_test_file(relative) {
            let source = fs::read_to_string(file).unwrap();
            found.extend(hits(&source).into_iter().map(|l| (relative.to_owned(), l)));
        }
    }
    found.sort();
    let mut allowed: Vec<(String, String)> = ALLOWED
        .iter()
        .map(|(file, line)| ((*file).to_owned(), (*line).to_owned()))
        .collect();
    allowed.sort();
    assert_eq!(
        found, allowed,
        "take the mode from `effective_or_default`, or list the line here with its reason"
    );
}

#[test]
fn the_scan_finds_a_default_and_skips_comments_and_test_modules() {
    for bad in [
        "let mode = Mode::Privacy;",
        "stored.unwrap_or(M::Privacy)",
        "\"privacy\".parse()",
        "Mode::ALL.first()",
    ] {
        assert_eq!(hits(&format!("fn f() {{\n    {bad}\n}}\n")), [bad]);
    }
    let skipped =
        "// Mode::Privacy\n/// Mode::Privacy\n#[cfg(test)]\nmod tests {\n    Mode::Privacy;\n}\n";
    assert_eq!(hits(skipped), [""; 0]);
    let after = format!("{skipped}use Mode::Privacy;\n");
    assert_eq!(hits(&after), ["use Mode::Privacy;"]);
    // A gated item that is not a module hides nothing.
    assert_eq!(
        hits("#[cfg(test)]\nuse Mode::Privacy;\n"),
        ["use Mode::Privacy;"]
    );
}

/// A second default above `privacy` is the unsafe one: it opens connections nobody asked for.
#[test]
fn the_scan_finds_a_default_of_every_mode() {
    for bad in [
        "stored.unwrap_or(Mode::Privacy)",
        "stored.unwrap_or(Mode::Agents)",
        "stored.unwrap_or(Mode::Backup)",
        "stored.unwrap_or(Mode::Full)",
    ] {
        assert_eq!(hits(&format!("fn f() {{\n    {bad}\n}}\n")), [bad]);
    }
}
