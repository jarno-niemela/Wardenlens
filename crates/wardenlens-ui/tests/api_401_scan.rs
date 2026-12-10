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
    "WebSocket",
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
        reason: "a tile's stream: a 401 stops the tile (`Answer::SessionEnded`), and Live's camera refresh ends the \
                 session; #647 (a 401 on a live stream tile ends the session at once) ends it here too",
    },
    Allowed {
        file: "player.rs",
        function: "run_ws",
        uses: &[("WebSocket", 1)],
        proof: "lost(",
        reason: "a tile's WebSocket stream: the browser reports a refused upgrade as close code 1006, never as a 401, \
                 so the tile retries; #647 (a 401 on a live stream tile ends the session at once) ends the session",
    },
    Allowed {
        file: "player.rs",
        function: "publish_count",
        uses: &[("WebSocket", 1)],
        proof: "",
        reason: "the type of the tile's socket slot (`Inner::socket`, declared after this function): no connection is opened",
    },
    Allowed {
        file: "player.rs",
        function: "release_slots",
        uses: &[("WebSocket", 1)],
        proof: "",
        reason: "a parameter type: it closes a socket `run_ws` opened, and opens none",
    },
    Allowed {
        file: "web.rs",
        function: "open",
        uses: &[("WebSocket", 1)],
        proof: "set_onclose(",
        reason: "the event socket's open (`EventSocket`): its close code goes to `event_link`, which probes the session \
                 and ends it on a 401 (`LinkState::SignedOut`)",
    },
    Allowed {
        file: "web.rs",
        function: "page_origin",
        uses: &[("WebSocket", 1)],
        proof: "",
        reason: "the type of `EventSocket::socket` (declared after this function): no connection is opened",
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

/// Words that start an item, once the attributes and the qualifiers are behind us.
const ITEM_KEYWORDS: &[&str] = &[
    "mod", "fn", "impl", "use", "const", "static", "struct", "enum", "type", "trait",
];

/// Keywords before the item keyword (`pub(crate) async unsafe extern "C" fn`; the ABI string is already blank).
const QUALIFIERS: &[&str] = &["pub", "async", "unsafe", "extern", "default"];

/// Items that end at their `;`, whatever braces their initialiser holds.
const SEMICOLON_ITEMS: &[&str] = &["use", "const", "static", "type"];

fn skip_space(c: &[char], mut j: usize) -> usize {
    while c.get(j).is_some_and(|x| x.is_whitespace()) {
        j += 1;
    }
    j
}

/// The index after the balanced group that opens at `c[j]` (`(`, `[` or `{`), or `None` when it never closes.
fn skip_group(c: &[char], j: usize) -> Option<usize> {
    let mut depth = 0_usize;
    for (k, ch) in c.iter().enumerate().skip(j) {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(k + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// The end (exclusive) of the item that starts at `c[start]` with the keyword `keyword`: its `;` at depth zero, or for
/// an item with a body, the brace that closes the first top-level `{`. `None` when it never ends.
fn item_end(c: &[char], start: usize, keyword: &str) -> Option<usize> {
    let ends_at_semicolon = SEMICOLON_ITEMS.contains(&keyword);
    let mut depth = 0_usize;
    for (k, ch) in c.iter().enumerate().skip(start) {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' => depth = depth.checked_sub(1)?,
            '}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 && !ends_at_semicolon {
                    return Some(k + 1);
                }
            }
            ';' if depth == 0 => return Some(k + 1),
            _ => {}
        }
    }
    None
}

/// The item behind the `#[cfg(test)]` that ends at `after_marker`: `(keyword, start, end)` when what follows is a
/// whole item (more attributes, then qualifiers, then an item keyword), else `None`. A field, a variant, a parameter,
/// a match arm or a struct-expression field behind the attribute is not an item; its text stays, because dropping
/// it up to the next brace or semicolon would hide live code.
fn test_item(c: &[char], after_marker: usize) -> Option<usize> {
    let mut j = skip_space(c, after_marker);
    while c.get(j) == Some(&'#') && c.get(skip_space(c, j + 1)) == Some(&'[') {
        j = skip_group(c, skip_space(c, j + 1))?;
        j = skip_space(c, j);
    }
    let start = j;
    loop {
        let word: String = c[j..].iter().take_while(|&&x| is_ident(x)).collect();
        if word.is_empty() || c.get(j + word.len()) == Some(&'#') {
            return None;
        }
        j = skip_space(c, j + word.chars().count());
        // `const fn` / `const unsafe fn` is a function with a body; `const X: T = ..;` ends at its `;`.
        let next: String = c[j..].iter().take_while(|&&x| is_ident(x)).collect();
        let const_fn =
            word == "const" && ["fn", "unsafe", "async", "extern"].contains(&next.as_str());
        if const_fn || QUALIFIERS.contains(&word.as_str()) {
            if word == "pub" && c.get(j) == Some(&'(') {
                j = skip_space(c, skip_group(c, j)?);
            }
            continue;
        }
        return ITEM_KEYWORDS
            .contains(&word.as_str())
            .then(|| item_end(c, start, &word))
            .flatten();
    }
}

/// Blanks every item behind a `#[cfg(test)]` (see [`test_item`]); the attribute of anything else is left as it is.
fn drop_test_items(code: &str) -> String {
    let mut c: Vec<char> = code.chars().collect();
    let marker: Vec<char> = "#[cfg(test)]".chars().collect();
    let mut i = 0;
    while i + marker.len() <= c.len() {
        if c[i..i + marker.len()] != marker[..] {
            i += 1;
            continue;
        }
        let Some(end) = test_item(&c, i + marker.len()) else {
            i += marker.len();
            continue;
        };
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

/// The index of the next `use` keyword that starts a statement (not part of a longer word, not the raw identifier
/// `r#use`).
fn find_use(code: &str) -> Option<usize> {
    let b = code.as_bytes();
    let mut from = 0;
    while let Some(p) = code[from..].find("use") {
        let at = from + p;
        let before_ok = at == 0 || !(is_ident(char::from(b[at - 1])) || b[at - 1] == b'#');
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
        let before_ok = at == 0 || !(is_ident(char::from(b[at - 1])) || b[at - 1] == b'#');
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

/// Words the client module (`src/api/`) may not use outside comments, so it can never hand out an unhooked browser
/// client: the browser transport, the `web` module that holds it, and the raw browser bindings.
const API_FORBIDDEN: &[&str] = &["FetchTransport", "web", "web_sys", "js_sys", "wasm_bindgen"];

/// The words of [`API_FORBIDDEN`] that `source` uses as code.
fn api_problems(files: &[(String, String)]) -> Vec<String> {
    let mut out = Vec::new();
    for (file, source) in files {
        let code = drop_test_items(&blank_non_code(source));
        for word in words(&code) {
            if API_FORBIDDEN.contains(&word) {
                out.push(format!("{file}: the client module uses `{word}`"));
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// The files (named by path below `src/`) that a `#[path = "..."]` module includes under a test-only `cfg`
/// (`#[cfg(test)]`, `#[cfg(all(test, ..))]`), so they are not part of the shipped code. A file that merely has a test-like
/// name, or is included under any other `cfg`, is not in the set and is scanned.
fn test_only_files(files: &[(String, String)]) -> Vec<String> {
    let mut out = Vec::new();
    for (name, source) in files {
        let dir = name.rfind('/').map_or("", |at| &name[..=at]);
        let mut rest = source.as_str();
        while let Some(at) = rest.find("#[path = \"") {
            let before = &rest[..at];
            let after = &rest[at + "#[path = \"".len()..];
            let Some(end) = after.find("\"]") else { break };
            // The attributes of this `mod`: back to the previous statement or item end.
            let from = before.rfind([';', '}']).map_or(0, |p| p + 1);
            let attrs = blank_non_code(&before[from..]);
            if attrs.contains("cfg(test)") || attrs.contains("cfg(all(test,") {
                out.push(format!("{dir}{}", &after[..end]));
            }
            rest = &after[end..];
        }
    }
    out.sort();
    out
}

/// Every source of the crate, named by its path below `src/`, without the files only a test build includes.
fn all_sources() -> Vec<(String, String)> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut paths = Vec::new();
    walk(&src, &mut paths);
    let files: Vec<(String, String)> = paths
        .into_iter()
        .map(|p| {
            let name = p
                .strip_prefix(&src)
                .expect("below src")
                .to_string_lossy()
                .into_owned();
            (name, fs::read_to_string(&p).expect("UTF-8 source"))
        })
        .collect();
    let test_only = test_only_files(&files);
    files
        .into_iter()
        .filter(|(name, _)| !test_only.contains(name))
        .collect()
}

/// The page sources: everything below `src/` except the client module.
fn page_sources() -> Vec<(String, String)> {
    all_sources()
        .into_iter()
        .filter(|(name, _)| !name.starts_with("api/"))
        .collect()
}

/// The client module's sources.
fn client_sources() -> Vec<(String, String)> {
    all_sources()
        .into_iter()
        .filter(|(name, _)| name.starts_with("api/"))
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
fn the_client_module_never_names_the_browser_transport() {
    let files = client_sources();
    assert!(
        files.iter().any(|(n, _)| n == "api/client.rs") && files.len() >= 4,
        "the client module was not scanned: {:?}",
        files.iter().map(|(n, _)| n).collect::<Vec<_>>()
    );
    assert_eq!(api_problems(&files), Vec::<String>::new());
}

#[test]
fn only_files_a_test_build_includes_are_left_out_of_the_scan() {
    let test_only = test_only_files(&all_files_for_test());
    assert!(
        test_only.contains(&"motion_tests.rs".to_owned())
            && test_only.contains(&"stream/plan_tests.rs".to_owned()),
        "{test_only:?}"
    );
}

fn all_files_for_test() -> Vec<(String, String)> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut paths = Vec::new();
    walk(&src, &mut paths);
    paths
        .into_iter()
        .map(|p| {
            (
                p.strip_prefix(&src)
                    .expect("below src")
                    .to_string_lossy()
                    .into_owned(),
                fs::read_to_string(&p).expect("UTF-8 source"),
            )
        })
        .collect()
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

fn caught(file: &str, source: &str, function: &str) -> bool {
    one(file, source)
        .iter()
        .any(|p| p.starts_with(&format!("{file}::{function} uses")))
}

// ---- evasions: live code the scanner blanks ------------------------------------------------------------------------

/// A `#[cfg(test)]` field of a struct (a test-only probe, a common pattern) is followed by the next `{`, which is the
/// body of the next function: the scanner blanks the whole live function.
#[test]
fn a_cfg_test_struct_field_does_not_hide_the_next_function() {
    let src = "struct Ctx {\n    #[cfg(test)]\n    probe: u8,\n    load: u8,\n}\n\nfn load() {\n    let c = Client::new(FetchTransport);\n}\n";
    assert!(caught("a.rs", src, "load"), "{:?}", one("a.rs", src));
}

/// The same with an enum variant behind `#[cfg(test)]`.
#[test]
fn a_cfg_test_enum_variant_does_not_hide_the_next_function() {
    let src = "enum Step {\n    #[cfg(test)]\n    Probe,\n    Go,\n}\n\nfn load() {\n    let c = Client::new(FetchTransport);\n}\n";
    assert!(caught("a.rs", src, "load"), "{:?}", one("a.rs", src));
}

/// A `#[cfg(test)]` parameter (stable Rust) blanks the function's own body.
#[test]
fn a_cfg_test_parameter_does_not_hide_its_own_function_body() {
    let src =
        "fn load(#[cfg(test)] probe: u8, n: u8) {\n    let c = Client::new(FetchTransport);\n}\n";
    assert!(caught("a.rs", src, "load"), "{:?}", one("a.rs", src));
}

/// A `#[cfg(test)]` field in a struct expression: the scanner blanks to the next `;`, past the live fields.
#[test]
fn a_cfg_test_field_in_a_struct_expression_does_not_hide_the_live_fields() {
    let src = "fn load() {\n    let s = S {\n        #[cfg(test)]\n        probe: 1,\n        client: Client::new(FetchTransport),\n    };\n}\n";
    assert!(caught("a.rs", src, "load"), "{:?}", one("a.rs", src));
}

/// A raw identifier `r#use` is read as a `use` statement and dropped to its `;`.
#[test]
fn a_raw_identifier_named_use_is_not_a_use_statement() {
    let src = "fn load() {\n    let r#use = Client::new(FetchTransport);\n}\n";
    assert!(caught("a.rs", src, "load"), "{:?}", one("a.rs", src));
}

/// A page opening an API WebSocket reaches the server without the hook; the guard sees it.
#[test]
fn a_page_opening_a_websocket_is_guarded() {
    let src = "fn listen() {\n    let s = web_sys::WebSocket::new_with_str(&url, \"p\");\n}\n";
    assert!(!one("a.rs", src).is_empty(), "a raw WebSocket passed");
}

// ---- the scanner holds (worth keeping) -----------------------------------------------------------------------------

#[test]
fn live_code_after_tricky_literals_and_comments_is_still_scanned() {
    for (n, prefix) in [
        "let a = r#\"a \"quoted\" \" word\"#;",
        "let a = r##\"x\"# still \"# inside\"##;",
        "let a = br#\"x\"#; let b = b'\"';",
        "let a = '\\''; let b = '\"'; let c = '\\\\';",
        "let a = '\\u{22}';",
        "let a = \"// not a comment\";",
        "let a = \"/* not a comment\";",
        "let a = r\"/*\";",
        "/* a /* nested */ comment */",
        "/* \" */",
        "// \"",
        "fn_x::<'a>(); let b: &'a str = c; let d = 'x';",
        "'outer: loop { break 'outer; }",
        "let a = \"\\\\\";",
    ]
    .into_iter()
    .enumerate()
    {
        let src =
            format!("fn load() {{\n    {prefix}\n    let c = Client::new(FetchTransport);\n}}\n");
        assert!(
            caught("a.rs", &src, "load"),
            "prefix {n} hid the call: {prefix}: {:?}",
            one("a.rs", &src)
        );
    }
}

#[test]
fn cfg_attr_test_and_compound_cfgs_are_live_code() {
    for attr in [
        "#[cfg_attr(test, allow(dead_code))]",
        "#[cfg(not(test))]",
        "#[cfg(any(test, feature = \"x\"))]",
        "#[cfg(target_arch = \"wasm32\")]",
    ] {
        let src = format!("{attr}\nfn load() {{\n    let c = Client::new(FetchTransport);\n}}\n");
        assert!(
            caught("a.rs", &src, "load"),
            "{attr}: {:?}",
            one("a.rs", &src)
        );
    }
}

#[test]
fn a_cfg_test_function_hides_only_itself() {
    let src = "#[cfg(test)]\nfn probe() -> u8 {\n    Client::new(T);\n    0\n}\nfn load() {\n    let c = Client::new(FetchTransport);\n}\n";
    let found = one("a.rs", src);
    assert!(caught("a.rs", src, "load"), "{found:?}");
    assert!(!found.iter().any(|p| p.contains("::probe")), "{found:?}");
}

#[test]
fn a_type_alias_or_a_nested_fn_or_a_closure_is_caught() {
    // A type alias between functions is counted in the function before it, which is not pinned for it.
    let alias = "fn a() {}\ntype Plain = Client<FetchTransport>;\nfn load() { let c = Plain::new(Default::default()); }\n";
    assert!(caught("a.rs", alias, "a"), "{:?}", one("a.rs", alias));
    // Before the first function: the file's own header part.
    let head = "type Plain = Client<FetchTransport>;\nfn load() {}\n";
    assert!(caught("a.rs", head, ""), "{:?}", one("a.rs", head));
    // A nested fn inside a pinned function is its own function.
    let nested = "fn LoginPage() {\n    fn inner() { let c = Client::new(FetchTransport); }\n    let a = Client::new(FetchTransport);\n    LoginFailure::from_error(x);\n}\n";
    let found = problems(&[("app.rs".into(), nested.into())], ALLOWED);
    assert!(
        found.iter().any(|p| p.starts_with("app.rs::inner uses")),
        "{found:?}"
    );
    // A re-export in a page without `as` still names the word where it is used.
    let reexport =
        "pub(crate) use crate::web::FetchTransport;\nfn load() { let t = FetchTransport; }\n";
    assert!(
        caught("a.rs", reexport, "load"),
        "{:?}",
        one("a.rs", reexport)
    );
}

#[test]
fn a_pinned_function_moved_to_another_file_is_caught() {
    let moved = "fn authed_client() { Client::new(FetchTransport).with_unauthenticated(|| ()); let _: Client<FetchTransport>; }\n";
    assert!(caught("live.rs", moved, "authed_client"));
}

/// Everything that can follow `#[cfg(test)]` and is not an item must leave the live code after it scanned (TEST-9: one
/// row per place an attribute may stand).
#[test]
fn a_cfg_test_attribute_on_anything_but_an_item_hides_nothing() {
    for (n, src) in [
        "struct C {\n #[cfg(test)]\n probe: u8,\n load: u8,\n}\nfn load() { let c = Client::new(T); }\n",
        "enum E {\n #[cfg(test)]\n Probe,\n Go,\n}\nfn load() { let c = Client::new(T); }\n",
        "fn load(#[cfg(test)] p: u8, n: u8) { let c = Client::new(T); }\n",
        "fn load() { let s = S { #[cfg(test)] p: 1, c: Client::new(T) }; }\n",
        "fn load() { match x { #[cfg(test)] A => 1, _ => { let c = Client::new(T); 2 } }; }\n",
        "fn load() { #[cfg(test)] let probe = 1; let c = Client::new(T); }\n",
        "fn load() { f(#[cfg(test)] 1, Client::new(T)); }\n",
    ]
    .into_iter()
    .enumerate()
    {
        assert!(caught("a.rs", src, "load"), "row {n}: {:?}", one("a.rs", src));
    }
}

/// Every item kind behind `#[cfg(test)]`, with qualifiers, visibility and further attributes, is dropped whole, and
/// the live function after it is still scanned.
#[test]
fn a_cfg_test_item_of_every_kind_is_dropped_whole() {
    for item in [
        "mod tests { fn t() { Client::new(T); } }",
        "pub(crate) mod tests { fn t() { Client::new(T); } }",
        "fn probe() -> [u8; 2] { Client::new(T); [0; 2] }",
        "pub(in crate::a) async unsafe fn probe() { Client::new(T); }",
        "pub extern \"C\" fn probe() { Client::new(T); }",
        "const fn probe() { Client::new(T); }",
        "impl X { fn t() { Client::new(T); } }",
        "unsafe impl Y for X { fn t() { Client::new(T); } }",
        "use crate::a::{Client, FetchTransport};",
        "const C: S = S { a: Client::new(T) };",
        "static C: u8 = { Client::new(T); 1 };",
        "struct S { a: Client }",
        "struct S(Client);",
        "enum E { A(Client) }",
        "type A = Client<T>;",
        "trait Tr { fn t() { Client::new(T); } }",
        "#[allow(dead_code)] fn probe() { Client::new(T); }",
    ] {
        let src = format!("#[cfg(test)]\n{item}\nfn load() {{ Client::new(T); }}\n");
        let found = one("a.rs", &src);
        assert!(caught("a.rs", &src, "load"), "{item}: {found:?}");
        assert_eq!(found.len(), 1, "{item} leaked: {found:?}");
        // Two attributes in front (the second not a cfg) are still one item.
        let src = format!("#[cfg(test)]\n#[inline]\n{item}\nfn load() {{ Client::new(T); }}\n");
        assert_eq!(one("a.rs", &src).len(), 1, "{item} with #[inline]");
    }
}

#[test]
fn a_raw_identifier_named_fn_is_not_a_function_header() {
    let src = "fn load() {\n    let r#fn = Client::new(FetchTransport);\n}\n";
    assert!(caught("a.rs", src, "load"), "{:?}", one("a.rs", src));
}

fn pair(name: &str, source: &str) -> (String, String) {
    (name.to_owned(), source.to_owned())
}

#[test]
fn the_client_module_may_not_name_the_transport_or_the_web_module() {
    for (n, body) in [
        "let t = FetchTransport;",
        "let t = crate::web::FetchTransport;",
        "use crate::{web, session};",
        "let t = web::now_ms();",
        "let w = web_sys::window();",
        "let v = js_sys::Array::new();",
        "use wasm_bindgen::JsCast;",
    ]
    .into_iter()
    .enumerate()
    {
        let src = format!("fn f() {{\n    {body}\n}}\n");
        assert!(
            !api_problems(&[pair("api/x.rs", &src)]).is_empty(),
            "row {n} passed: {body}"
        );
    }
    // Comments, doc comments, strings and test items are not code; a longer word is not the word.
    let ok = "//! FetchTransport, web::now_ms\n/// web_sys\nfn f() { let s = \"FetchTransport\"; let web_like = 1; }\n#[cfg(test)]\nmod t { fn g() { let t = FetchTransport; } }\n";
    assert_eq!(api_problems(&[pair("api/x.rs", ok)]), Vec::<String>::new());
}

#[test]
fn only_files_included_under_a_test_only_cfg_are_left_out() {
    let includer = |attrs: &str| {
        pair(
            "stream/a.rs",
            &format!("fn f() {{}}\n{attrs}\n#[path = \"a_tests.rs\"]\nmod tests;\n"),
        )
    };
    for (attrs, left_out) in [
        ("#[cfg(test)]", true),
        ("#[cfg(all(test, not(target_arch = \"wasm32\")))]", true),
        ("#[cfg(not(test))]", false),
        ("#[cfg(any(test, feature = \"x\"))]", false),
        ("#[cfg(target_arch = \"wasm32\")]", false),
        ("", false),
        // A comment that says `cfg(test)` is not an attribute.
        ("// #[cfg(test)]", false),
    ] {
        let found = test_only_files(&[includer(attrs), pair("stream/a_tests.rs", "")]);
        assert_eq!(
            found == vec!["stream/a_tests.rs".to_owned()],
            left_out,
            "{attrs:?}: {found:?}"
        );
    }
    // A name that ends in `_tests.rs` but is included by nobody is scanned.
    assert_eq!(
        test_only_files(&[pair("a.rs", "fn f() {}\n"), pair("evil_tests.rs", "")]),
        Vec::<String>::new()
    );
}
