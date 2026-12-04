//! Public-API check (ADR 0016 Decision 3, layer 3): the public API of this crate names no `rustls::` or
//! `tokio_rustls::` item, and neither crate is re-exported, so no other crate can build its own TLS config.
//!
//! The nightly rustdoc-JSON route (`cargo +nightly rustdoc -- -Z unstable-options --output-format json`) is not
//! available on the pinned toolchain, so this is a strict source test over `src/**/*.rs`, comments removed:
//! 1. **Refused outright** anywhere in `src`: a glob import from rustls or `tokio_rustls`, an `as` alias of anything
//!    imported from them, and `extern crate` of either. (An alias or a glob would hide what a signature names.)
//! 2. **No `pub` item may name the stack:** every `pub` item (not `pub(crate)`, `pub(super)`, `pub(self)` or
//!    `pub(in ..)`), and every `pub` struct field, is read from `pub` to its body, `;`, or (fields only) `,`, and
//!    fails if it contains `rustls`, case-insensitively (so `tokio_rustls` and `::rustls` too), or, as a whole word, any
//!    name a `use rustls..` or `use tokio_rustls..` statement imported (the last segment of each path, any case, an
//!    attribute on the `use` line included).
//! 3. **Trait impls for public types:** an `impl .. for T` where `T` is a `pub` type of the same file fails if its
//!    header, an associated `type`, or a method signature names the stack.
//!
//! **Limits, stated:** a text scan does not resolve a private type alias (`type Hidden = rustls::X; pub fn f() ->
//! Hidden`, caught only if the alias line itself is `pub`), a macro-generated item, a `pub use` glob of a private
//! module, or a trait impl in a different file than the type it is for. Review covers those; rule 1 keeps aliases
//! of the stack out of the crate altogether.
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

/// The `use` statements of `src` that import from rustls or `tokio_rustls`: the text from `use` to its `;`.
fn rustls_use_statements(src: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = src[from..].find("use") {
        let start = from + at;
        from = start + 3;
        let before_ok = start == 0 || !is_ident_char(char::from(src.as_bytes()[start - 1]));
        let after_ok = src[start + 3..]
            .chars()
            .next()
            .is_some_and(char::is_whitespace);
        if !(before_ok && after_ok) {
            continue;
        }
        let rest = &src[start + 3..];
        let end = rest.find(';').unwrap_or(rest.len());
        let statement = rest[..end]
            .trim_start()
            .trim_start_matches("::")
            .trim_start();
        if statement.starts_with("rustls") || statement.starts_with("tokio_rustls") {
            found.push(statement);
        }
    }
    found
}

/// The tokens of a `use` path: identifiers, `::`, `{`, `}`, `,` and `*`.
fn use_tokens(statement: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut word = String::new();
    let mut chars = statement.chars().peekable();
    while let Some(c) = chars.next() {
        if is_ident_char(c) {
            word.push(c);
            continue;
        }
        if !word.is_empty() {
            tokens.push(std::mem::take(&mut word));
        }
        match c {
            ':' if chars.peek() == Some(&':') => {
                chars.next();
                tokens.push("::".to_owned());
            }
            '{' | '}' | ',' | '*' => tokens.push(c.to_string()),
            _ => {}
        }
    }
    if !word.is_empty() {
        tokens.push(word);
    }
    tokens
}

/// What a scan refuses outright, whatever a signature says, plus the names rustls imports bring into scope.
struct Imports {
    /// Names imported from rustls or `tokio_rustls`: the last segment of each path, any case, and the module of a
    /// `{self}` import. Module path segments are not names (`use rustls::server::ClientHello` imports `ClientHello`).
    names: Vec<String>,
    /// A glob import, an `as` alias or an `extern crate` of the TLS stack: refused, because a signature that uses
    /// the alias names nothing that a text scan can match.
    refused: Vec<String>,
}

fn imports(src: &str) -> Imports {
    let mut names = Vec::new();
    let mut refused = Vec::new();
    for statement in rustls_use_statements(src) {
        let tokens = use_tokens(statement);
        let mut stack: Vec<Option<String>> = Vec::new();
        let mut prev_ident: Option<String> = None;
        for (i, token) in tokens.iter().enumerate() {
            match token.as_str() {
                "*" => refused.push(format!(
                    "a glob import: use {}",
                    statement.split_whitespace().collect::<Vec<_>>().join(" ")
                )),
                "as" => refused.push(format!(
                    "an alias of a rustls item: use {}",
                    statement.split_whitespace().collect::<Vec<_>>().join(" ")
                )),
                "{" => stack.push(prev_ident.clone()),
                "}" => {
                    stack.pop();
                }
                "::" | "," => {}
                "self" => {
                    if let Some(Some(module)) = stack.last() {
                        names.push(module.clone());
                    }
                }
                ident => {
                    let leaf = tokens.get(i + 1).is_none_or(|n| n != "::");
                    if leaf {
                        names.push(ident.to_owned());
                    }
                    prev_ident = Some(ident.to_owned());
                }
            }
        }
    }
    // `extern crate rustls` (with or without an alias) anywhere in the source.
    let mut from = 0;
    while let Some(at) = src[from..].find("extern crate") {
        let start = from + at + "extern crate".len();
        from = start;
        let rest = src[start..].trim_start();
        if rest.starts_with("rustls") || rest.starts_with("tokio_rustls") {
            refused.push("an `extern crate` of the TLS stack".to_owned());
        }
    }
    Imports { names, refused }
}

/// The item keywords after `pub` whose text ends at the first depth-0 `{` or `;` and never at a `,` (a where clause
/// has depth-0 commas). Anything else after `pub` is a struct field, which ends at a `,` or the closing `}`.
const ITEM_KEYWORDS: [&str; 14] = [
    "fn", "async", "unsafe", "const", "struct", "enum", "trait", "type", "use", "static", "mod",
    "extern", "union", "impl",
];

/// The text of the item that starts at byte `start` (a `pub` or `impl` keyword): its signature, up to its body.
fn item_text(src: &str, start: usize) -> &str {
    let rest = &src[start..];
    let after_pub = rest.trim_start_matches("pub").trim_start();
    let first = after_pub
        .split(|c: char| !is_ident_char(c))
        .next()
        .unwrap_or("");
    let is_field = rest.starts_with("pub") && !ITEM_KEYWORDS.contains(&first);
    let is_use = first == "use";
    let mut depth = 0_i32;
    for (i, c) in rest.char_indices() {
        match c {
            '{' if depth <= 0 && !is_use => return &rest[..i],
            '(' | '[' | '<' | '{' => depth += 1,
            ')' | ']' => depth -= 1,
            '>' => {
                // `->` is not a closing bracket.
                if !rest[..i].ends_with('-') {
                    depth -= 1;
                }
            }
            '}' => {
                if depth <= 0 {
                    return &rest[..i];
                }
                depth -= 1;
            }
            ';' if depth <= 0 => return &rest[..i],
            ',' if depth <= 0 && is_field => return &rest[..i],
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

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn names_the_stack(text: &str, imported: &[String]) -> bool {
    text.to_lowercase().contains("rustls")
        || words(text).iter().any(|w| imported.iter().any(|n| n == w))
}

/// The pub type names of the source: `pub struct|enum|union|type|trait NAME`.
fn public_types(src: &str) -> Vec<String> {
    let mut types = Vec::new();
    for start in public_item_starts(src) {
        let head: String = src[start..].chars().take(200).collect();
        let ws = words(&head);
        if let ["pub", kind, name, ..] = ws.as_slice()
            && ["struct", "enum", "union", "type", "trait"].contains(kind)
        {
            types.push((*name).to_owned());
        }
    }
    types
}

/// The index just after the `}` that closes the `{` at byte `open`.
fn block_end(src: &str, open: usize) -> usize {
    let mut depth = 0_i32;
    for (i, c) in src[open..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return open + i + 1;
                }
            }
            _ => {}
        }
    }
    src.len()
}

/// The start of every `impl` item.
fn impl_starts(src: &str) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut from = 0;
    while let Some(at) = src[from..].find("impl") {
        let start = from + at;
        from = start + 4;
        let before_ok = start == 0 || !is_ident_char(char::from(src.as_bytes()[start - 1]));
        let after = src[start + 4..].chars().next();
        if before_ok && after.is_some_and(|c| c.is_whitespace() || c == '<') {
            starts.push(start);
        }
    }
    starts
}

/// Every public exposure of rustls or `tokio_rustls` in `src`:
/// 1. a glob import, an `as` alias or an `extern crate` of the stack (refused outright);
/// 2. a `pub` item whose signature (or struct field) names the stack or a name imported from it;
/// 3. a trait impl for a public type of the file whose header, associated types or method signatures name it
///    (`impl From<rustls::Error> for E`, `type Target = rustls::ServerConnection`).
fn violations(src: &str) -> Vec<String> {
    let clean = strip_comments(src);
    let Imports { names, refused } = imports(&clean);
    let mut found = refused;
    for start in public_item_starts(&clean) {
        let text = one_line(item_text(&clean, start));
        if names_the_stack(&text, &names) {
            found.push(text);
        }
    }
    let public = public_types(&clean);
    for start in impl_starts(&clean) {
        let header = item_text(&clean, start);
        let header_text = one_line(header);
        if !header_text.contains(" for ")
            || !words(&header_text)
                .iter()
                .any(|w| public.iter().any(|p| p == w))
        {
            continue;
        }
        let open = start + header.len();
        let body = &clean[open..block_end(&clean, open).min(clean.len())];
        let mut parts = vec![header_text];
        for keyword in ["type", "fn"] {
            let mut from = 0;
            while let Some(at) = body[from..].find(keyword) {
                let kstart = from + at;
                from = kstart + keyword.len();
                let before_ok =
                    kstart == 0 || !is_ident_char(char::from(body.as_bytes()[kstart - 1]));
                let after_ok = body[from..].chars().next().is_some_and(char::is_whitespace);
                if before_ok && after_ok {
                    let end = body[kstart..]
                        .find(['{', ';'])
                        .map_or(body.len(), |e| kstart + e);
                    parts.push(one_line(&body[kstart..end]));
                }
            }
        }
        for part in parts {
            if names_the_stack(&part, &names) {
                found.push(format!("trait impl for a public type: {part}"));
            }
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
    let bad: [&str; 19] = [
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
        // A `{self}` import brings the module's own name into scope.
        "use rustls::crypto::{self};\npub fn f() -> Option<crypto::CryptoProvider> { None }",
        // An alias is refused even when no public signature uses it yet (a later `pub use` of the alias would hide it).
        "use rustls::ServerConfig as Inner;\nfn private(c: Inner) {}",
        "use rustls::client as tlsc;\npub fn f(c: tlsc::ClientConfig) {}",
    ];
    for src in bad {
        assert!(!violations(src).is_empty(), "not flagged: {src}");
    }
}

#[test]
fn passes_the_shapes_that_do_not_expose_rustls() {
    let ok: [&str; 11] = [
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
        // A module segment of an import is not an imported name: only `ClientHello` is.
        "use rustls::server::ClientHello;\npub fn f(server: u8) {}",
        // A private type may implement a rustls trait; only a public type's trait impls are exposure.
        "use rustls::server::ResolvesServerCert;\nstruct P;\nimpl ResolvesServerCert for P { fn resolve(&self) {} }",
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

// ---- adversary (PR #510 r1): shapes that expose rustls in the public API and must be flagged ----

#[test]
fn adversary_flags_every_public_rustls_exposure_shape() {
    let leaking = [
        // A lower-case module import, the idiom this crate itself uses (`use rustls::crypto::aws_lc_rs::{self, kx_group}`).
        "use rustls::crypto;\npub fn f() -> std::sync::Arc<crypto::CryptoProvider> { todo!() }",
        // A leading `::` path.
        "use ::rustls::ServerConfig;\npub fn f(c: ServerConfig) {}",
        // An attribute on the import.
        "#[allow(unused_imports, reason = \"x\")]\nuse rustls::ServerConfig;\npub fn f(c: ServerConfig) {}",
        // A restricted re-export used in the same file.
        "pub(crate) use rustls::ServerConfig as Inner;\npub fn f(c: Inner) {}",
        // An extern crate alias.
        "extern crate rustls as tls;\npub fn f(c: tls::ServerConfig) {}",
        // A where clause past a depth-0 comma.
        "pub fn f<A, B>(a: A, b: B) where A: Clone, B: Into<rustls::Error> {}",
        // An associated type of a public trait impl (Deref exposes the whole rustls connection).
        "pub struct S;\nimpl std::ops::Deref for S { type Target = rustls::ServerConnection; fn deref(&self) -> &Self::Target { todo!() } }",
        // A public trait impl naming rustls.
        "pub struct E;\nimpl From<rustls::Error> for E { fn from(_: rustls::Error) -> Self { E } }",
    ];
    let missed: Vec<&str> = leaking
        .iter()
        .copied()
        .filter(|src| violations(src).is_empty())
        .collect();
    assert!(
        missed.is_empty(),
        "not flagged:\n{}",
        missed.join("\n---\n")
    );
}
