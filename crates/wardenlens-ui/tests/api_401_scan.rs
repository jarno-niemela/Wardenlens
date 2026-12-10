//! #640 rule: a `401` from any API call ends the session; no page may drop it or turn it into a default.
//!
//! The rule is structural (SEC-10, one choke point): `api::client::Client` runs a hook on every `401` answer, and pages
//! build their client only through `session::authed_client`, which wires the hook to the session. So no page call can
//! drop a `401`, however it is spelled (`get`, `call`, `call_detailed`, with or without a turbofish).
//!
//! What is left to guard is who may reach the network without that hook. This scan reads the page sources (the
//! wasm-only pages are not compiled on the host, so the text is all there is) and counts the guarded words
//! ([`GUARDED`]: the client, the browser transport, the unhooked helpers, raw `fetch_with*`) per function. Every
//! occurrence outside [`ALLOWED`] is a failure, and an allowed function must have exactly the counted occurrences, so
//! a second call added to an exempt function fails too. Each allowed entry names its file and function, why it is
//! exempt, and a token that proves it handles a `401` itself. Comments, strings and `#[cfg(test)]` items are removed
//! first (properly tokenised, not cut at the first marker), `use` lines are read for aliases and then dropped, and
//! the scanner is tested on fabricated sources so it cannot silently pass.

#![expect(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test code: the scanner walks this crate's own source text with indices it has just checked, and a failing helper must fail the test loudly"
)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Words a page may not use outside [`ALLOWED`]. `fetch_with*` (any web-sys raw fetch) is matched by prefix.
const GUARDED: &[&str] = &[
    "Client",
    "FetchTransport",
    "fetch_bootstrap",
    "call_with_csrf_refresh",
    "XmlHttpRequest",
];

/// Prefixes of guarded words.
const GUARDED_PREFIXES: &[&str] = &["fetch_with"];

/// Words that must not appear in a page at all: a macro could build a client the scan cannot see.
const FORBIDDEN: &[&str] = &["macro_rules"];

struct Allowed {
    file: &'static str,
    function: &'static str,
    /// The guarded word and how many times the function uses it, exactly.
    uses: &'static [(&'static str, usize)],
    /// The token the function's own code must contain: its own handling of a `401`.
    proof: &'static str,
    reason: &'static str,
}

const ALLOWED: &[Allowed] = &[
    Allowed {
        file: "session.rs",
        function: "authed_client",
        uses: &[("Client", 2), ("FetchTransport", 2)],
        proof: "with_unauthenticated(",
        reason: "the one constructor pages use: its client ends the session on a 401",
    },
    Allowed {
        file: "app.rs",
        function: "fetch_session",
        uses: &[("fetch_bootstrap", 1), ("FetchTransport", 1)],
        proof: "from_bootstrap(",
        reason: "the bootstrap is the session: `SessionState::from_bootstrap` maps a 401 to Anonymous",
    },
    Allowed {
        file: "app.rs",
        function: "LoginPage",
        uses: &[("Client", 1), ("FetchTransport", 1)],
        proof: "LoginFailure::from_error",
        reason: "a 401 on the login call means wrong credentials, shown on the form, not a lost session",
    },
    Allowed {
        file: "app.rs",
        function: "TopBar",
        uses: &[("call_with_csrf_refresh", 1), ("FetchTransport", 1)],
        proof: "LogoutOutcome::from_result",
        reason: "logout: a 401 means the session is already gone, which `LogoutOutcome` treats as signed out",
    },
    Allowed {
        file: "recorded.rs",
        function: "fetch_media",
        uses: &[("fetch_with_str_and_init", 1)],
        proof: "after_error(",
        reason: "a raw media fetch (the clip and recap bodies are streamed): it ends the session itself on a 401",
    },
    Allowed {
        file: "player.rs",
        function: "run_http",
        uses: &[("fetch_with_str_and_init", 1)],
        proof: "refused(",
        reason: "a tile's stream: a 401 stops the tile (`Answer::SessionEnded`), and Live's camera refresh ends the session; \
                 follow-up: end it here too",
    },
    Allowed {
        file: "web.rs",
        function: "send",
        uses: &[("fetch_with_str_and_init", 1)],
        proof: "TransportError::Network",
        reason: "the browser transport itself: it reports the status, the client decides",
    },
    Allowed {
        file: "web.rs",
        function: "",
        uses: &[("FetchTransport", 2)],
        proof: "",
        reason: "the transport's own declaration and impl",
    },
];

// ---- reading the source --------------------------------------------------------------------------------------------

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The source with comments and the insides of string and char literals blanked (newlines kept), so a word in a
/// comment or a string is not code. Raw strings, nested block comments, escapes, and lifetimes (`'a`) are handled.
fn blank_non_code(source: &str) -> String {
    let c: Vec<char> = source.chars().collect();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    let blank = |ch: char| if ch == '\n' { '\n' } else { ' ' };
    while i < c.len() {
        let rest = &c[i..];
        if rest.starts_with(&['/', '/']) {
            while i < c.len() && c[i] != '\n' {
                out.push(' ');
                i += 1;
            }
        } else if rest.starts_with(&['/', '*']) {
            let mut depth = 0;
            while i < c.len() {
                if c[i..].starts_with(&['/', '*']) {
                    depth += 1;
                    out.push_str("  ");
                    i += 2;
                } else if c[i..].starts_with(&['*', '/']) {
                    depth -= 1;
                    out.push_str("  ");
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    out.push(blank(c[i]));
                    i += 1;
                }
            }
        } else if let Some(hashes) = raw_string_start(rest) {
            // r#"..."#: blank up to the closing quote and the same number of hashes.
            let open = 2 + hashes;
            let mut close = vec!['"'];
            close.extend(std::iter::repeat_n('#', hashes));
            out.extend(std::iter::repeat_n(' ', open));
            i += open;
            while i < c.len() && !c[i..].starts_with(&close) {
                out.push(blank(c[i]));
                i += 1;
            }
            let n = close.len().min(c.len() - i);
            out.extend(std::iter::repeat_n(' ', n));
            i += n;
        } else if c[i] == '"' {
            out.push(' ');
            i += 1;
            while i < c.len() && c[i] != '"' {
                if c[i] == '\\' && i + 1 < c.len() {
                    out.push(' ');
                    i += 1;
                }
                out.push(blank(c[i]));
                i += 1;
            }
            out.push(' ');
            i += 1;
        } else if c[i] == '\'' {
            // A char literal ('x', '\n', '"') or a lifetime ('a): a literal closes within a few characters.
            let literal_end = if c.get(i + 1) == Some(&'\\') {
                c[i + 2..]
                    .iter()
                    .position(|&x| x == '\'')
                    .map(|p| i + 2 + p)
            } else if c.get(i + 2) == Some(&'\'') {
                Some(i + 2)
            } else {
                None
            };
            if let Some(end) = literal_end {
                out.extend(std::iter::repeat_n(' ', end - i + 1));
                i = end + 1;
            } else {
                out.push('\'');
                i += 1;
            }
        } else {
            out.push(c[i]);
            i += 1;
        }
    }
    out
}

/// The number of hashes when `rest` starts a raw string (`r"`, `r#"`, `br#"`), else `None`. The preceding character
/// must not be part of an identifier, which the caller cannot see, so a word ending in `r` before a `"` is read as a
/// raw string only when its `r` begins the token: checked by the caller's position being a token start.
fn raw_string_start(rest: &[char]) -> Option<usize> {
    if rest.first() != Some(&'r') {
        return None;
    }
    let hashes = rest[1..].iter().take_while(|&&x| x == '#').count();
    (rest.get(1 + hashes) == Some(&'"')).then_some(hashes)
}

/// Blanks every item behind a `#[cfg(test)]`: to its `;`, or through its balanced braces.
fn drop_test_items(code: &str) -> String {
    let mut c: Vec<char> = code.chars().collect();
    let marker: Vec<char> = "#[cfg(test)]".chars().collect();
    let mut i = 0;
    while i + marker.len() <= c.len() {
        if c[i..i + marker.len()] != marker[..] {
            i += 1;
            continue;
        }
        let mut j = i + marker.len();
        while j < c.len() && c[j] != '{' && c[j] != ';' {
            j += 1;
        }
        if c.get(j) == Some(&'{') {
            let mut depth = 0;
            while j < c.len() {
                match c[j] {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
        }
        let end = (j + 1).min(c.len());
        for ch in &mut c[i..end] {
            if *ch != '\n' {
                *ch = ' ';
            }
        }
        i = end;
    }
    c.into_iter().collect()
}

fn words(text: &str) -> Vec<&str> {
    text.split(|ch: char| !is_ident(ch))
        .filter(|w| !w.is_empty())
        .collect()
}

/// Removes the `use` statements (returning their text so aliases can be read) and the code without them.
fn split_uses(code: &str) -> (Vec<String>, String) {
    let mut uses = Vec::new();
    let mut kept = String::new();
    let mut rest = code;
    while let Some(at) = find_use(rest) {
        kept.push_str(&rest[..at]);
        let tail = &rest[at..];
        let end = tail.find(';').map_or(tail.len(), |e| e + 1);
        uses.push(tail[..end].to_owned());
        rest = &tail[end..];
    }
    kept.push_str(rest);
    (uses, kept)
}

/// The index of the next `use` keyword that starts a statement.
fn find_use(code: &str) -> Option<usize> {
    let b = code.as_bytes();
    let mut from = 0;
    while let Some(p) = code[from..].find("use") {
        let at = from + p;
        let before_ok = at == 0 || !is_ident(char::from(b[at - 1]));
        let after_ok = b.get(at + 3).is_some_and(u8::is_ascii_whitespace);
        if before_ok && after_ok {
            return Some(at);
        }
        from = at + 3;
    }
    None
}

/// One function's code (name `""` for what comes before the first `fn`).
struct Func {
    name: String,
    text: String,
}

fn functions(code: &str) -> Vec<Func> {
    let mut starts: Vec<(usize, String)> = Vec::new();
    let b = code.as_bytes();
    let mut from = 0;
    while let Some(p) = code[from..].find("fn") {
        let at = from + p;
        from = at + 2;
        let before_ok = at == 0 || !is_ident(char::from(b[at - 1]));
        if !before_ok || !b.get(at + 2).is_some_and(u8::is_ascii_whitespace) {
            continue;
        }
        let name: String = code[at + 2..]
            .trim_start()
            .chars()
            .take_while(|&ch| is_ident(ch))
            .collect();
        if !name.is_empty() {
            starts.push((at, name));
        }
    }
    let mut out = vec![Func {
        name: String::new(),
        text: code[..starts.first().map_or(code.len(), |(at, _)| *at)].to_owned(),
    }];
    for (n, (at, name)) in starts.iter().enumerate() {
        let end = starts.get(n + 1).map_or(code.len(), |(next, _)| *next);
        out.push(Func {
            name: name.clone(),
            text: code[*at..end].to_owned(),
        });
    }
    out
}

fn guarded(word: &str) -> bool {
    GUARDED.contains(&word) || GUARDED_PREFIXES.iter().any(|p| word.starts_with(p))
}

/// What one file uses: `(function, guarded word) -> count`, the function texts, and problems found on the way.
struct Scan {
    uses: BTreeMap<(String, String), usize>,
    functions: Vec<Func>,
    problems: Vec<String>,
}

fn scan(file: &str, source: &str) -> Scan {
    let code = drop_test_items(&blank_non_code(source));
    let (uses, code) = split_uses(&code);
    let mut problems = Vec::new();
    for statement in &uses {
        let w = words(statement);
        if w.contains(&"as") && w.iter().any(|x| guarded(x)) {
            problems.push(format!(
                "{file}: a `use` renames a guarded name: {}",
                statement.trim()
            ));
        }
    }
    for word in words(&code) {
        if FORBIDDEN.contains(&word) {
            problems.push(format!("{file}: `{word}` is not allowed in a page"));
        }
    }
    let functions = functions(&code);
    let mut counted = BTreeMap::new();
    for f in &functions {
        for word in words(&f.text).into_iter().filter(|w| guarded(w)) {
            *counted
                .entry((f.name.clone(), word.to_owned()))
                .or_insert(0) += 1;
        }
    }
    Scan {
        uses: counted,
        functions,
        problems,
    }
}

/// Every problem of `files` against `allowed`: a guarded word outside the table, a count that is not the pinned one,
/// a pinned function that is gone or lost its proof.
fn problems(files: &[(String, String)], allowed: &[Allowed]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen: BTreeMap<(&str, &str), bool> = BTreeMap::new();
    for (file, source) in files {
        let s = scan(file, source);
        out.extend(s.problems.iter().cloned());
        for ((function, word), n) in &s.uses {
            let entry = allowed
                .iter()
                .find(|a| a.file == file && a.function == function);
            let pinned = entry
                .and_then(|a| a.uses.iter().find(|(w, _)| w == word))
                .map(|(_, count)| *count);
            if pinned != Some(*n) {
                out.push(format!(
                    "{file}::{function} uses `{word}` {n} time(s); allowed: {pinned:?}"
                ));
            }
        }
        for a in allowed.iter().filter(|a| a.file == file) {
            seen.insert((a.file, a.function), true);
            let func = s.functions.iter().find(|f| f.name == a.function);
            let Some(func) = func else {
                out.push(format!("{file}::{} is gone", a.function));
                continue;
            };
            if !func.text.contains(a.proof) {
                out.push(format!("{file}::{} lost `{}`", a.function, a.proof));
            }
            for (word, count) in a.uses {
                let actual = s
                    .uses
                    .get(&(a.function.to_owned(), (*word).to_owned()))
                    .copied()
                    .unwrap_or(0);
                if actual != *count {
                    out.push(format!(
                        "{file}::{} uses `{word}` {actual} time(s), pinned {count}",
                        a.function
                    ));
                }
            }
        }
    }
    for a in allowed {
        if !seen.contains_key(&(a.file, a.function)) {
            out.push(format!("{} is not scanned", a.file));
        }
    }
    out.sort();
    out.dedup();
    out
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

/// The page sources, named by their path below `src/` (not `api/`, which is the client itself, and not the test
/// files).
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
                .strip_prefix(&src)
                .expect("below src")
                .to_string_lossy()
                .into_owned();
            (name, fs::read_to_string(&p).expect("UTF-8 source"))
        })
        .collect()
}

// ---- the real sources ----------------------------------------------------------------------------------------------

#[test]
fn no_page_reaches_the_network_without_the_hooked_client() {
    assert_eq!(
        problems(&page_sources(), ALLOWED),
        Vec::<String>::new(),
        "a page uses the unhooked client, the transport or a raw fetch outside the pinned functions"
    );
}

#[test]
fn every_page_call_goes_through_authed_client() {
    // The scan must see the calls it guards, or it guards nothing: each page that reads the API builds its client
    // with `authed_client`.
    let files = page_sources();
    for (file, minimum) in [
        ("live.rs", 3),
        ("recent_page.rs", 2),
        ("recorded.rs", 1),
        ("archive_view.rs", 1),
    ] {
        let source = &files
            .iter()
            .find(|(n, _)| n == file)
            .unwrap_or_else(|| panic!("{file} not scanned"))
            .1;
        let code = drop_test_items(&blank_non_code(source));
        let n = words(&code)
            .iter()
            .filter(|w| **w == "authed_client")
            .count();
        assert!(n >= minimum, "{file}: only {n} `authed_client` uses");
    }
    for a in ALLOWED {
        assert_ne!(a.reason, "", "{}::{}", a.file, a.function);
    }
    // No scanned file is empty: a walk that found nothing would pass everything.
    assert!(files.len() >= 20, "only {} page sources", files.len());
}

// ---- the scanner, on fabricated sources ------------------------------------------------------------------------

fn one(file: &str, source: &str) -> Vec<String> {
    problems(&[(file.to_owned(), source.to_owned())], &[])
}

#[test]
fn a_page_building_the_client_directly_is_caught_in_every_spelling() {
    for (n, body) in [
        "let c = Client::new(FetchTransport);",
        "let c = crate::api::client::Client::new(crate::web::FetchTransport);",
        "let c = Client\n    ::new(T);",
        "let c: Client<_> = make();",
        "let r = c.get(&OP, &[], &[]).await; let _ = Client::<T>::new(t);",
        "let x = fetch_bootstrap(&t, &s).await;",
        "let x = call_with_csrf_refresh::<_, (), ()>(&t, &s).await;",
        "let p = window.fetch_with_str_and_init(url, &init);",
        "let p = window.fetch_with_request(&req);",
        "let p = window.fetch_with_str(url);",
        "let x = XmlHttpRequest::new();",
    ]
    .into_iter()
    .enumerate()
    {
        let src = format!("pub(super) const fn load() {{\n    {body}\n}}\n");
        let found = one("a.rs", &src);
        assert!(!found.is_empty(), "spelling {n} passed: {body}");
        assert!(found[0].starts_with("a.rs::load uses"), "{found:?}");
    }
}

#[test]
fn a_call_added_to_an_exempt_function_is_caught() {
    // The real table, a TopBar with a second unhooked call: the count no longer matches the pin.
    let topbar = "fn TopBar() {\n    let a = call_with_csrf_refresh(&FetchTransport);\n    let b = call_with_csrf_refresh(&FetchTransport);\n    LogoutOutcome::from_result(a);\n}\n";
    let found = problems(&[("app.rs".into(), topbar.into())], ALLOWED);
    assert!(
        found
            .iter()
            .any(|p| p.contains("app.rs::TopBar uses `call_with_csrf_refresh` 2 time(s)")),
        "{found:?}"
    );
    // A new unhooked client in LoginPage too.
    let login = "fn LoginPage() {\n    let a = Client::new(FetchTransport);\n    let b = Client::new(FetchTransport);\n    LoginFailure::from_error(x);\n}\n";
    let found = problems(&[("app.rs".into(), login.into())], ALLOWED);
    assert!(
        found
            .iter()
            .any(|p| p.contains("app.rs::LoginPage uses `Client` 2 time(s)")),
        "{found:?}"
    );
    // The same words in a function that is not pinned for them.
    let other = "fn Elsewhere() {\n    let a = call_with_csrf_refresh(&FetchTransport);\n}\n";
    let found = problems(&[("app.rs".into(), other.into())], ALLOWED);
    assert!(
        found.iter().any(|p| p.contains("app.rs::Elsewhere")),
        "{found:?}"
    );
}

#[test]
fn a_pinned_function_that_lost_its_proof_or_its_word_or_its_file_is_caught() {
    let no_proof = "fn TopBar() {\n    let a = call_with_csrf_refresh(&FetchTransport);\n}\n";
    let found = problems(&[("app.rs".into(), no_proof.into())], ALLOWED);
    assert!(
        found
            .iter()
            .any(|p| p.contains("lost `LogoutOutcome::from_result`")),
        "{found:?}"
    );
    // The proof only in a comment or a string is not a proof.
    let faked = "fn TopBar() {\n    // LogoutOutcome::from_result\n    let s = \"LogoutOutcome::from_result\";\n    let a = call_with_csrf_refresh(&FetchTransport);\n}\n";
    let found = problems(&[("app.rs".into(), faked.into())], ALLOWED);
    assert!(
        found
            .iter()
            .any(|p| p.contains("lost `LogoutOutcome::from_result`")),
        "{found:?}"
    );
    // The pinned word gone: the pin is stale.
    let gone = "fn TopBar() {\n    LogoutOutcome::from_result(1);\n}\n";
    let found = problems(&[("app.rs".into(), gone.into())], ALLOWED);
    assert!(found.iter().any(|p| p.contains("pinned 1")), "{found:?}");
    // The function renamed away, and a file that is not scanned at all.
    let renamed = "fn Bar() {}\n";
    let found = problems(&[("app.rs".into(), renamed.into())], ALLOWED);
    assert!(
        found.iter().any(|p| p.contains("app.rs::TopBar is gone")),
        "{found:?}"
    );
    assert!(
        found.iter().any(|p| p == "session.rs is not scanned"),
        "{found:?}"
    );
}

#[test]
fn an_alias_or_a_macro_is_caught_and_a_plain_use_is_not() {
    let alias = "use crate::api::client::Client as Hooked;\nfn f() {}\n";
    assert!(one("a.rs", alias)[0].contains("renames a guarded name"));
    let multi = "use crate::api::client::{\n    ApiError,\n    Client as C,\n};\nfn f() {}\n";
    assert!(one("a.rs", multi)[0].contains("renames a guarded name"));
    let web = "use crate::web::{FetchTransport as T, now_ms};\nfn f() {}\n";
    assert!(one("a.rs", web)[0].contains("renames a guarded name"));
    let plain =
        "use crate::api::client::{ApiError, Client};\nuse crate::web::FetchTransport;\nfn f() {}\n";
    assert_eq!(one("a.rs", plain), Vec::<String>::new());
    let mac = "macro_rules! hooked { () => { Client::new(T) }; }\nfn f() { hooked!(); }\n";
    let found = one("a.rs", mac);
    assert!(
        found
            .iter()
            .any(|p| p.contains("`macro_rules` is not allowed")),
        "{found:?}"
    );
}

#[test]
fn comments_strings_longer_names_and_test_items_are_not_code() {
    let src = r##"
//! Client::new(FetchTransport)
/// fetch_bootstrap(
/* call_with_csrf_refresh( /* nested Client::new( */ still comment Client::new( */
fn plain() {
    // Client::new(T)
    let a = "Client::new(FetchTransport) \" Client::new(";
    let b = r#"Client::new(" and fetch_with_str_and_init"#;
    let c = '"'; let d = '\'';
    let e: &'static str = "x";
    let f = MyClient::new(); let g = ClientFactory::new(); let h = Clients::new();
    let i = unsettle_Client(x);
}
#[cfg(test)]
mod tests {
    fn t() { Client::new(FetchTransport); }
}
"##;
    assert_eq!(one("a.rs", src), Vec::<String>::new());
}

#[test]
fn live_code_after_a_cfg_test_item_is_still_scanned() {
    let src = "fn a() {}\n#[cfg(test)]\nmod tests {\n    fn t() { let x = Client::new(T); }\n}\nfn after() {\n    let c = Client::new(FetchTransport);\n}\n";
    let found = one("a.rs", src);
    assert!(
        found
            .iter()
            .any(|p| p.starts_with("a.rs::after uses `Client` 1")),
        "{found:?}"
    );
    assert!(!found.iter().any(|p| p.contains("::t ")), "{found:?}");
    // A `#[cfg(test)] use` is dropped to its `;` and the code after it is scanned.
    let src = "#[cfg(test)]\nuse super::*;\nfn after() { Client::new(T); }\n";
    assert!(
        one("a.rs", src)
            .iter()
            .any(|p| p.starts_with("a.rs::after"))
    );
    // A `#[cfg(not(test))]` item is live code.
    let src = "#[cfg(not(test))]\nfn live() { Client::new(T); }\n";
    assert!(one("a.rs", src).iter().any(|p| p.starts_with("a.rs::live")));
}

#[test]
fn the_function_headers_of_every_visibility_are_found() {
    for header in [
        "fn f()",
        "pub fn f()",
        "pub(crate) fn f()",
        "pub(super) fn f()",
        "pub(in crate::a) fn f()",
        "const fn f()",
        "pub(crate) const fn f()",
        "async fn f()",
        "pub async fn f()",
        "pub(crate) async fn f()",
        "unsafe fn f()",
        "pub extern \"C\" fn f()",
    ] {
        let src = format!("{header} {{\n    let c = Client::new(T);\n}}\n");
        let found = one("a.rs", &src);
        assert!(
            found
                .iter()
                .any(|p| p.starts_with("a.rs::f uses `Client` 1")),
            "{header}: {found:?}"
        );
    }
}
