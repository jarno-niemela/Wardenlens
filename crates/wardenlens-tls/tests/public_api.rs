//! Public-API check (ADR 0016 Decision 3, layer 3): the public API of this crate names no `rustls::` or
//! `tokio_rustls::` item, and neither crate is re-exported, so no other crate can build its own TLS config.
//!
//! The nightly rustdoc-JSON route (`cargo +nightly rustdoc -- -Z unstable-options --output-format json`) is not
//! available on the pinned toolchain, so this is a source test over `src/**/*.rs`: it finds every `pub` item
//! (not `pub(crate)`, `pub(super)`, `pub(self)` or `pub(in ..)`) and fails when the item text, up to its body or
//! terminating `;` or `,`, contains `rustls` or `tokio_rustls`, or a name that a `use rustls..` or `use tokio_rustls..`
//! statement imported (an upper-case name or an `as` alias), as a whole word.
//!
//! **Limit, stated:** a text scan does not resolve a private type alias or a glob re-export of a private module
//! (`type Hidden = rustls::X; pub fn f() -> Hidden`). The `pub use` check and review cover those: glob imports of
//! rustls are refused outright here, and `pub use` items are checked like any other.
#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::string_slice,
    reason = "test code: a source scanner over small, trusted inputs, with bounded counters"
)]

use std::fs;
use std::path::{Path, PathBuf};

/// Remove `//` line comments (doc comments too) and `/* */` block comments, keeping line structure.
fn strip_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, chars.peek()) {
            ('/', Some('/')) => {
                while let Some(&n) = chars.peek() {
                    if n == '\n' {
                        break;
                    }
                    chars.next();
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    if n == '\n' {
                        out.push('\n');
                    }
                    prev = n;
                }
            }
            _ => out.push(c),
        }
    }
    out
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The words of `text` (maximal identifier runs).
fn words(text: &str) -> Vec<&str> {
    text.split(|c: char| !is_ident_char(c))
        .filter(|w| !w.is_empty())
        .collect()
}

/// Names imported from rustls or `tokio_rustls`: every upper-case word of a `use rustls..;` statement, and every alias
/// after `as`. A glob import (`use rustls::*;`) is returned as `*` so the caller can refuse it.
fn imported_names(src: &str) -> Vec<String> {
    let mut names = Vec::new();
    for statement in src.split(';') {
        let trimmed = statement.trim_start();
        let Some(rest) = trimmed
            .strip_prefix("use ")
            .or_else(|| trimmed.strip_prefix("pub use "))
        else {
            continue;
        };
        let rest = rest.trim_start();
        if !(rest.starts_with("rustls") || rest.starts_with("tokio_rustls")) {
            continue;
        }
        if rest.contains('*') {
            names.push("*".to_owned());
        }
        let ws = words(rest);
        for (i, w) in ws.iter().enumerate() {
            let after_as = i > 0 && ws.get(i - 1) == Some(&"as");
            if after_as || w.chars().next().is_some_and(char::is_uppercase) {
                names.push((*w).to_owned());
            }
        }
    }
    names
}

/// The text of the item that starts at byte `start` (a `pub` keyword): to the first depth-0 `{`, `;` or `,`, or the
/// closing bracket that ends the enclosing block. `pub use` runs to its `;`.
fn item_text(src: &str, start: usize) -> &str {
    let rest = &src[start..];
    let is_use = rest
        .trim_start_matches("pub")
        .trim_start()
        .starts_with("use ");
    let mut depth = 0_i32;
    for (i, c) in rest.char_indices() {
        match c {
            '(' | '[' | '<' | '{' if c != '{' || depth > 0 || is_use => depth += 1,
            ')' | ']' => depth -= 1,
            '>' => {
                // `->` is not a closing bracket.
                if !rest[..i].ends_with('-') {
                    depth -= 1;
                }
            }
            '{' => return &rest[..i],
            '}' => {
                if depth <= 0 {
                    return &rest[..i];
                }
                depth -= 1;
            }
            ';' | ',' if depth <= 0 && (c == ';' || !is_use) => return &rest[..i],
            _ => {}
        }
    }
    rest
}

/// The positions of every `pub` keyword that makes an item public (not `pub(crate)` and the like).
fn public_item_starts(src: &str) -> Vec<usize> {
    let mut starts = Vec::new();
    let bytes = src.as_bytes();
    let mut from = 0;
    while let Some(found) = src[from..].find("pub") {
        let at = from + found;
        from = at + 3;
        let before_ok = at == 0 || !is_ident_char(char::from(bytes[at - 1]));
        let after = src[at + 3..].chars().next();
        let after_ok = after.is_none_or(|c| !is_ident_char(c));
        let restricted = src[at + 3..].trim_start().starts_with('(');
        if before_ok && after_ok && !restricted {
            starts.push(at);
        }
    }
    starts
}

/// Every public item of `src` whose signature names rustls or `tokio_rustls`.
fn violations(src: &str) -> Vec<String> {
    let clean = strip_comments(src);
    let imported = imported_names(&clean);
    let mut found = Vec::new();
    if imported.iter().any(|n| n == "*") {
        found.push(
            "a glob import of rustls or tokio_rustls (it hides what a signature names)".to_owned(),
        );
    }
    for start in public_item_starts(&clean) {
        let text = item_text(&clean, start);
        let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let lower = one_line.to_lowercase();
        let ws = words(&one_line);
        let hit = lower.contains("rustls") || ws.iter().any(|w| imported.iter().any(|n| n == w));
        if hit {
            found.push(one_line);
        }
    }
    found
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn the_public_api_of_this_crate_names_no_rustls_item() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    let mut public_items = 0;
    let mut bad = Vec::new();
    for file in &files {
        let text = fs::read_to_string(file).unwrap();
        public_items += public_item_starts(&strip_comments(&text)).len();
        bad.extend(
            violations(&text)
                .into_iter()
                .map(|v| format!("{}: {v}", file.display())),
        );
    }
    assert!(
        bad.is_empty(),
        "rustls or tokio_rustls in a public signature:\n{}",
        bad.join("\n")
    );
    // The scan saw the crate: it has well over 20 public items, so an empty walk cannot pass.
    assert!(
        files.len() >= 9 && public_items >= 20,
        "{} files, {public_items} public items",
        files.len()
    );
}

#[test]
fn neither_stack_crate_is_reexported_from_the_crate_root() {
    let lib = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs")).unwrap();
    let clean = strip_comments(&lib);
    for line in clean.lines().filter(|l| l.trim_start().starts_with("pub ")) {
        assert!(!line.to_lowercase().contains("rustls"), "{line}");
    }
}

// ---- the self-test: the scanner flags each shape and passes the clean ones ----

#[test]
fn flags_every_way_a_public_signature_can_name_rustls() {
    let bad: [&str; 17] = [
        "pub fn f(c: rustls::ServerConfig) {}",
        "pub fn f() -> tokio_rustls::TlsStream<u8> { todo!() }",
        "use rustls::ServerConfig;\npub fn f(c: ServerConfig) {}",
        "use rustls::{ServerConfig as Cfg};\npub struct S { pub c: Cfg }",
        "use tokio_rustls::server::TlsStream;\npub fn f() -> TlsStream<u8> { todo!() }",
        "pub use rustls::ServerConfig;",
        "pub use tokio_rustls::server::TlsStream;",
        "pub use rustls::{ServerConfig, ClientConfig};",
        "pub extern crate rustls;",
        "pub type T = rustls::ClientConfig;",
        "pub struct S { pub c: rustls::Error }",
        "pub struct S { pub a: u8, pub c: rustls::Error, }",
        "struct X; impl X { pub fn m(&self) -> Option<rustls::NamedGroup> { None } }",
        "pub fn f(\n    a: u8,\n    b: Vec<Box<rustls::Error>>,\n) {}",
        "pub async fn accept<S: tokio_rustls::Marker>(s: S) {}",
        "use rustls::*;\nfn private() {}",
        // A lower-case alias of a rustls module: only the `as` alias names it.
        "use rustls::client as tlsc;\npub fn f(c: tlsc::ClientConfig) {}",
    ];
    for src in bad {
        assert!(!violations(src).is_empty(), "not flagged: {src}");
    }
}

#[test]
fn passes_the_shapes_that_do_not_expose_rustls() {
    let ok: [&str; 9] = [
        "pub fn f(c: Config) {}",
        "pub(crate) fn f(c: rustls::ServerConfig) {}",
        "pub(super) fn f(c: rustls::ServerConfig) {}",
        "fn f(c: rustls::ServerConfig) {}",
        "// pub fn f(c: rustls::X) {}\npub fn g() {}",
        "/* pub fn f(c: rustls::X) {} */ pub fn g() {}",
        "/// Names tokio_rustls in a doc comment only.\npub fn g() {}",
        "use rustls::ServerConfig;\npub fn f() {}\nfn private(c: ServerConfig) {}",
        // An own type that happens to share a name with a rustls type is not an import from rustls.
        "pub struct ServerConfig; pub fn f(c: ServerConfig) {}",
    ];
    for src in ok {
        assert_eq!(
            violations(src),
            Vec::<String>::new(),
            "wrongly flagged: {src}"
        );
    }
}

#[test]
fn an_arrow_is_not_a_closing_bracket() {
    // `->` must not reduce the depth: the token after the arrow still belongs to the signature.
    for src in [
        "pub fn f(a: u8) -> rustls::Error { todo!() }",
        "pub fn f(a: impl Fn() -> u8) -> rustls::Error { todo!() }",
        // After the arrow inside the parameter list: a mis-counted depth would end the item at the comma.
        "pub fn f(a: impl Fn() -> u8, b: rustls::Error) {}",
    ] {
        assert_eq!(violations(src).len(), 1, "{src}");
    }
}
