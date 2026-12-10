//! #640 rule: a `401` from any API call ends the session; no page may drop it or turn it into a default.
//!
//! A source scan over `src/` (the wasm-only pages are not compiled on the host, so the text is all there is to check).
//! A function that makes an API call (`.get::<`, `.call::<`, `call_with_csrf_refresh`, `fetch_bootstrap(`) or reads
//! a refusal through `answer(` must mention a session handler ([`HANDLERS`]) in its own body. A function that returns
//! `ApiError` only passes the error on, so each function that calls it must handle it instead. The few functions that
//! legitimately differ are listed in [`EXEMPT`], each with a reason and a token that proves its own handling.
//! The scanner is tested on fabricated sources so it cannot silently pass.

#![expect(
    clippy::expect_used,
    reason = "test helper code: a failing helper must fail the test loudly"
)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// What starts an API call (or the reading of its refusal) in a page.
const TRIGGERS: &[&str] = &[
    ".get::<",
    ".call::<",
    "call_with_csrf_refresh",
    "fetch_bootstrap(",
    " answer(",
];

/// Spellings that end the session on a `401` (`SessionState::after_error` underneath).
const HANDLERS: &[&str] = &[
    "after_error(",
    "settle_into(",
    "end_session_on_401(",
    "settle(",
];

/// `(file, function, function holding the proof, token the proof must contain, reason)`.
const EXEMPT: &[(&str, &str, &str, &str, &str)] = &[
    (
        "app.rs",
        "fetch_session",
        "fetch_session",
        "from_bootstrap(",
        "the bootstrap is the session: `SessionState::from_bootstrap` maps a 401 to Anonymous",
    ),
    (
        "app.rs",
        "LoginPage",
        "LoginPage",
        "LoginFailure::from_error",
        "a 401 on the login call means wrong credentials, shown on the form, not a lost session",
    ),
    (
        "app.rs",
        "TopBar",
        "TopBar",
        "LogoutOutcome::from_result",
        "logout: a 401 means the session is already gone, which `LogoutOutcome` treats as signed out",
    ),
    (
        "player.rs",
        "refused",
        "refused",
        "Answer::SessionEnded",
        "a tile's stream stops on a 401; the camera list refresh on the same page ends the session (player.rs)",
    ),
];

struct Chunk {
    name: String,
    /// The header up to the opening brace: the signature.
    signature: String,
    text: String,
}

fn header_name(line: &str) -> Option<String> {
    let mut rest = line.trim_start();
    if let Some(r) = rest.strip_prefix("pub(crate) ") {
        rest = r;
    } else if let Some(r) = rest.strip_prefix("pub ") {
        rest = r;
    }
    rest = rest.strip_prefix("async ").unwrap_or(rest);
    let rest = rest.strip_prefix("fn ")?;
    let end = rest.find(['(', '<'])?;
    Some(rest[..end].to_owned())
}

/// Splits one source file into function chunks: each runs from its `fn` line to the next `fn` line. The test module
/// is cut off.
fn chunks(source: &str) -> Vec<Chunk> {
    let live = source.split("\n#[cfg(test)]").next().unwrap_or(source);
    let mut out: Vec<Chunk> = Vec::new();
    let mut in_signature = false;
    for line in live.lines() {
        if line.trim_start().starts_with("//") {
            continue;
        }
        if let Some(name) = header_name(line) {
            out.push(Chunk {
                name,
                signature: String::new(),
                text: String::new(),
            });
            in_signature = true;
        }
        if let Some(chunk) = out.last_mut() {
            chunk.text.push_str(line);
            chunk.text.push('\n');
            if in_signature {
                chunk.signature.push_str(line);
                if line.trim_end().ends_with('{') {
                    in_signature = false;
                }
            }
        }
    }
    out
}

fn mentions_any(text: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| text.contains(n))
}

/// The body of a chunk without its header line, so a definition named like a trigger is not a call.
fn body(chunk: &Chunk) -> &str {
    chunk.text.split_once('\n').map_or("", |(_, rest)| rest)
}

fn calls_any(text: &str, names: &BTreeSet<String>, except: &str) -> bool {
    names
        .iter()
        .any(|n| n != except && text.contains(&format!("{n}(")))
}

/// Functions whose own `ApiError` return type passes the failure to the caller: they call the API (or another such
/// function) and are not themselves handlers. Found by fixpoint, so a chain of them is followed.
fn propagators(files: &[(String, String)]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    loop {
        let before = out.len();
        for (_, source) in files {
            for chunk in chunks(source) {
                let returns = chunk
                    .signature
                    .split_once("->")
                    .is_some_and(|(_, ret)| ret.contains("ApiError"));
                let text = body(&chunk);
                if returns && (mentions_any(text, TRIGGERS) || calls_any(text, &out, &chunk.name)) {
                    out.insert(chunk.name);
                }
            }
        }
        if out.len() == before {
            return out;
        }
    }
}

/// Functions that take a call's `Result<_, ApiError>` as a parameter and end the session on a `401`. Handing the
/// result to one of these is handling it.
fn sinks(files: &[(String, String)]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for (_, source) in files {
        for chunk in chunks(source) {
            let before_return = chunk.signature.split("->").next().unwrap_or("");
            if before_return.contains("ApiError") && mentions_any(body(&chunk), HANDLERS) {
                out.insert(chunk.name);
            }
        }
    }
    out
}

/// `file::function` of every function that calls the API, or a propagator, and neither handles the error nor hands
/// it to a sink.
fn unhandled(files: &[(String, String)]) -> Vec<String> {
    let pass_on = propagators(files);
    let sink = sinks(files);
    let mut bad = Vec::new();
    for (file, source) in files {
        for chunk in chunks(source) {
            let text = body(&chunk);
            let calls_api = mentions_any(text, TRIGGERS) || calls_any(text, &pass_on, &chunk.name);
            if !calls_api
                || pass_on.contains(&chunk.name)
                || mentions_any(text, HANDLERS)
                || calls_any(text, &sink, &chunk.name)
            {
                continue;
            }
            bad.push(format!("{file}::{}", chunk.name));
        }
    }
    bad
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("readable directory") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            walk(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

/// The page sources (not `api/`, which is the client itself, and not the test files).
fn page_sources() -> Vec<(String, String)> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut paths = Vec::new();
    walk(&src, &mut paths);
    paths
        .into_iter()
        .filter(|p| !p.starts_with(src.join("api")))
        .filter(|p| !p.to_string_lossy().ends_with("_tests.rs"))
        .map(|p| {
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_owned();
            (name, fs::read_to_string(&p).expect("UTF-8 source"))
        })
        .collect()
}

#[test]
fn the_scan_flags_a_dropped_error() {
    let dropped = "fn load(p: S) {\n    let r = Client::new(T).get::<X>(&OP, &[], &[]).await;\n    if let Ok(x) = r { p.set(x); }\n}\n";
    assert_eq!(
        unhandled(&[("a.rs".into(), dropped.into())]),
        ["a.rs::load"]
    );
}

#[test]
fn the_scan_accepts_each_handler_spelling() {
    for handler in HANDLERS {
        let src = format!(
            "fn load(p: S) {{\n    let r = Client::new(T).get::<X>(&OP, &[], &[]).await;\n    {handler}&e);\n}}\n"
        );
        assert!(unhandled(&[("a.rs".into(), src)]).is_empty(), "{handler}");
    }
}

#[test]
fn the_scan_follows_an_error_passed_on() {
    let passes = "async fn read() -> Result<X, ApiError> {\n    Client::new(T).get::<X>(&OP, &[], &[]).await\n}\n";
    let drops = "fn show() {\n    let r = read().await;\n    let _ = r.ok();\n}\n";
    let handles = "fn show() {\n    let r = read().await;\n    after_error(&e);\n}\n";
    let file = |s: &str| vec![("a.rs".to_owned(), format!("{passes}{s}"))];
    assert_eq!(unhandled(&file(drops)), ["a.rs::show"]);
    assert_eq!(unhandled(&file(handles)), Vec::<String>::new());
}

#[test]
fn the_scan_follows_a_result_handed_to_a_handler_and_flags_one_handed_elsewhere() {
    let sink = "fn finish(r: Result<X, ApiError>) {\n    after_error(&e);\n}\n";
    let other = "fn finish(r: Result<X, ApiError>) {\n    let _ = r.ok();\n}\n";
    let load = "fn load() {\n    let r = Client::new(T).get::<X>(&OP, &[], &[]).await;\n    finish(r);\n}\n";
    let file = |s: &str| vec![("a.rs".to_owned(), format!("{s}{load}"))];
    assert_eq!(unhandled(&file(sink)), Vec::<String>::new());
    assert_eq!(unhandled(&file(other)), ["a.rs::load"]);
}

#[test]
fn the_scan_follows_a_chain_of_propagators() {
    let a = "async fn one() -> Result<X, ApiError> {\n    Client::new(T).get::<X>(&OP, &[], &[]).await\n}\n";
    let b = "async fn two() -> Result<X, ApiError> {\n    one().await\n}\n";
    let c = "fn three() {\n    let _ = two().await.ok();\n}\n";
    assert_eq!(
        unhandled(&[("a.rs".into(), format!("{a}{b}{c}"))]),
        ["a.rs::three"]
    );
}

#[test]
fn the_scan_ignores_comments_tests_and_non_api_code() {
    let src = "fn plain() {\n    // .get::<X>(\n    let _ = 1;\n}\n#[cfg(test)]\nmod tests {\n    fn t() { c.get::<X>(); }\n}\n";
    assert_eq!(
        unhandled(&[("a.rs".into(), src.into())]),
        Vec::<String>::new()
    );
}

#[test]
fn the_scan_reads_the_real_sources() {
    let files = page_sources();
    let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
    for known in [
        "live.rs",
        "recent_page.rs",
        "archive_view.rs",
        "recorded.rs",
        "player.rs",
        "app.rs",
    ] {
        assert!(names.contains(&known), "{known} not scanned");
    }
    // The scan must find the calls it guards, or it guards nothing.
    let sites: usize = files
        .iter()
        .flat_map(|(_, s)| chunks(s))
        .filter(|c| mentions_any(&c.text, TRIGGERS))
        .count();
    assert!(sites >= 10, "only {sites} API call sites found");
}

#[test]
fn every_exemption_is_still_true() {
    let files = page_sources();
    for (file, func, proof_fn, token, reason) in EXEMPT {
        assert_ne!(*reason, "");
        let source = &files
            .iter()
            .find(|(n, _)| n == file)
            .unwrap_or_else(|| panic!("{file} is gone"))
            .1;
        let all = chunks(source);
        assert!(
            all.iter().any(|c| c.name == *func),
            "{file}::{func} is gone"
        );
        let proof = all
            .iter()
            .find(|c| c.name == *proof_fn)
            .unwrap_or_else(|| panic!("{file}::{proof_fn} is gone"));
        assert!(
            proof.text.contains(token),
            "{file}::{proof_fn} lost `{token}`"
        );
    }
}

#[test]
fn no_page_drops_a_401() {
    let exempt: BTreeSet<String> = EXEMPT
        .iter()
        .map(|(file, func, ..)| format!("{file}::{func}"))
        .collect();
    let bad: Vec<String> = unhandled(&page_sources())
        .into_iter()
        .filter(|b| !exempt.contains(b))
        .collect();
    assert_eq!(
        bad,
        Vec::<String>::new(),
        "API calls whose error never reaches a session handler"
    );
}
