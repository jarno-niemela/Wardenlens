//! Every test behind the `known-failing` feature says why it is not run and which issue tracks it (ADR 0011 section 9,
//! #473): such a test is neither run nor counted by `scripts/gate-ui`, so an `#[ignore]` reason with an issue number
//! (`#NNN`) is what keeps it from being forgotten. Pure text over this crate's own sources: no Chrome.
//!
//! The scanner is a small whole-file lexer ([`lex`]) and an attribute reader over its tokens, not a reading of lines
//! (#638: every line-based reading failed open on some shape of comment, string or attribute). Comments, strings, char
//! literals and lifetimes are told apart by the lexer, so text inside one is inert everywhere except in the one rule
//! that no `known-failing` text may appear outside an accepted gate. What the lexer cannot classify with certainty (an
//! unterminated string or comment, an unmatched raw-string delimiter, a stray quote, an unbalanced attribute bracket)
//! makes the whole file a violation, reported at the line where the construct starts.
//!
//! The lexer reads what rustc reads: a first line `#!...` not followed by `[` is a shebang (a comment), whitespace is
//! Rust's `Pattern_White_Space`, and `\u{...}` has up to 6 hex digits with underscores; any other non-ASCII character
//! outside an identifier, string or comment fails closed. An `ignore` counts only as exactly `#[ignore]` or
//! `#[ignore = "..."]`; `ignore::test` or `ignore(x)` is a test macro.
//!
//! Escaped spellings, file-wide: every string token (plain, byte, C, raw; in an attribute, a `cfg!` or `cfg_select!`
//! argument, or anywhere else) is decoded the way rustc reads it (`\x..`, `\u{..}` with underscores, `\n` and the other
//! one-letter escapes, the string continuation). A token whose decoded value or whose text holds `known-failing` is a
//! violation unless it is the plain literal `"known-failing"` inside an accepted gate; so is any text `known-failing`
//! outside an accepted gate, which makes a bare `cfg_select!` or `cfg!` that names the feature a violation even
//! unescaped. The older rule (a `\` in any string inside a `cfg` or `cfg_attr` attribute) is kept, as a stricter rule on
//! top. A `#[path]` other than a bare sibling `.rs` file name the scanner reads is refused (this file's own name too:
//! the scan leaves this file out).
//!
//! Out of scope, stated: macros that generate tests or attributes (`macro_rules!`, which may pass attributes through
//! (`$(#[$a])*`), a proc-macro attribute that adds a test), `include!`, items another file includes, and `#[cfg_attr]`,
//! which is refused wherever the feature is named.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The scanner's own file name: the scan leaves that file out, so a `#[path]` to it would pull in an unscanned file.
const OWN_FILE: &str = "known_failing_473.rs";

/// The feature name.
const FEATURE: &str = "known-failing";

/// The only form of the feature gate that is allowed: this exact text, from the `#` to the `]`, on one line.
const GATE: &str = "#[cfg(feature = \"known-failing\")]";

/// What a token is. Whitespace is skipped and is not a token.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// An identifier, a keyword or a raw identifier (`r#type`).
    Ident,
    Number,
    /// One ASCII punctuation character.
    Punct,
    /// `"..."`, `b"..."`, `c"..."`, `r"..."`, `r#"..."#`, `br#"..."#`, `cr#"..."#`.
    Str,
    /// `'x'`, `'\''`, `'\u{..}'`, `b'x'`.
    Char,
    /// `'a`, `'static`, `'_`, a loop label.
    Lifetime,
    /// `// ...` (doc comments included) and `/* ... */` (nested, doc comments included).
    Comment,
}

/// A token: its kind and its byte span in the text.
#[derive(Clone, Copy, Debug)]
struct Tok {
    kind: Kind,
    start: usize,
    end: usize,
}

/// The lexer could not classify the text at byte offset `at`.
#[derive(Debug, PartialEq, Eq)]
struct LexError {
    at: usize,
    what: &'static str,
}

struct Lexer<'a> {
    text: &'a str,
    chars: Vec<(usize, char)>,
    pos: usize,
}

/// Rust's whitespace: the Unicode `Pattern_White_Space` characters (`rustc_lexer`'s `is_whitespace`), not every `White_Space`
/// one. Any other character that is no part of a token is outside Rust source.
fn is_rust_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{9}'..='\u{d}' | ' ' | '\u{85}' | '\u{200e}' | '\u{200f}' | '\u{2028}' | '\u{2029}'
    )
}

/// Whether the text after a leading `#!` makes it an inner attribute: the next token that is no whitespace and no plain
/// comment is `[` (`rustc_lexer`'s `strip_shebang`). A doc comment is a token, and so is the end of the text.
fn inner_attribute_follows(rest: &str) -> bool {
    let cs: Vec<char> = rest.chars().collect();
    let at = |i: usize| cs.get(i).copied();
    let mut i = 0_usize;
    loop {
        match (at(i), at(i.saturating_add(1))) {
            (Some(c), _) if is_rust_whitespace(c) => i = i.saturating_add(1),
            (Some('/'), Some('/')) => {
                let (third, fourth) = (at(i.saturating_add(2)), at(i.saturating_add(3)));
                if third == Some('!') || (third == Some('/') && fourth != Some('/')) {
                    return false;
                }
                while at(i).is_some_and(|c| c != '\n') {
                    i = i.saturating_add(1);
                }
            }
            (Some('/'), Some('*')) => {
                let (third, fourth) = (at(i.saturating_add(2)), at(i.saturating_add(3)));
                if third == Some('!') || (third == Some('*') && !matches!(fourth, Some('*' | '/')))
                {
                    return false;
                }
                let mut depth = 0_usize;
                loop {
                    match (at(i), at(i.saturating_add(1))) {
                        (Some('/'), Some('*')) => {
                            depth = depth.saturating_add(1);
                            i = i.saturating_add(2);
                        }
                        (Some('*'), Some('/')) => {
                            depth = depth.saturating_sub(1);
                            i = i.saturating_add(2);
                            if depth == 0 {
                                break;
                            }
                        }
                        (Some(_), _) => i = i.saturating_add(1),
                        (None, _) => return false,
                    }
                }
            }
            (Some('['), _) => return true,
            _ => return false,
        }
    }
}

fn is_ident_start(c: char) -> bool {
    c == '_' || c.is_alphabetic()
}

fn is_ident_continue(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

impl Lexer<'_> {
    fn peek(&self, n: usize) -> Option<char> {
        self.chars.get(self.pos.saturating_add(n)).map(|&(_, c)| c)
    }

    /// The byte offset of the character at index `idx` (the text's length past the end).
    fn offset(&self, idx: usize) -> usize {
        self.chars.get(idx).map_or(self.text.len(), |&(o, _)| o)
    }

    fn here(&self) -> usize {
        self.offset(self.pos)
    }

    fn bump(&mut self, n: usize) {
        self.pos = self.pos.saturating_add(n);
    }

    fn err<T>(at: usize, what: &'static str) -> Result<T, LexError> {
        Err(LexError { at, what })
    }

    fn line_comment(&mut self) {
        while self.peek(0).is_some_and(|c| c != '\n') {
            self.bump(1);
        }
    }

    /// `/* ... */`, nested; `self.pos` is at the opening `/*`.
    fn block_comment(&mut self) -> Result<(), LexError> {
        let opened = self.here();
        let mut depth = 0_usize;
        loop {
            match (self.peek(0), self.peek(1)) {
                (Some('/'), Some('*')) => {
                    depth = depth.saturating_add(1);
                    self.bump(2);
                }
                (Some('*'), Some('/')) => {
                    depth = depth.saturating_sub(1);
                    self.bump(2);
                    if depth == 0 {
                        return Ok(());
                    }
                }
                (Some(_), _) => self.bump(1),
                (None, _) => return Self::err(opened, "a block comment is never closed"),
            }
        }
    }

    /// `"..."` with escapes; `self.pos` is at the opening quote.
    fn string(&mut self) -> Result<(), LexError> {
        let opened = self.here();
        self.bump(1);
        loop {
            match self.peek(0) {
                Some('\\') => self.bump(2),
                Some('"') => {
                    self.bump(1);
                    return Ok(());
                }
                Some(_) => self.bump(1),
                None => return Self::err(opened, "a string literal is never closed"),
            }
        }
    }

    /// `"..."#...#` of a raw string with `hashes` hashes; `self.pos` is at the opening quote.
    fn raw_string(&mut self, hashes: usize) -> Result<(), LexError> {
        let opened = self.here();
        self.bump(1);
        loop {
            match self.peek(0) {
                Some('"') => {
                    self.bump(1);
                    if (0..hashes).all(|k| self.peek(k) == Some('#')) {
                        self.bump(hashes);
                        return Ok(());
                    }
                }
                Some(_) => self.bump(1),
                None => return Self::err(opened, "a raw string is never closed"),
            }
        }
    }

    /// A word, and whatever literal it prefixes: `b"`, `c"`, `b'`, `r"`, `r#"`, `br#"`, `cr#"`, `r#ident`.
    fn word(&mut self) -> Result<Kind, LexError> {
        let start = self.here();
        while self.peek(0).is_some_and(is_ident_continue) {
            self.bump(1);
        }
        let word = self.text.get(start..self.here()).unwrap_or_default();
        match (word, self.peek(0)) {
            ("b" | "c", Some('"')) => {
                self.string()?;
                Ok(Kind::Str)
            }
            ("b", Some('\'')) => {
                if self.quote()? == Kind::Lifetime {
                    return Self::err(start, "a byte literal is not a character");
                }
                Ok(Kind::Char)
            }
            ("r" | "br" | "cr", Some('"' | '#')) => {
                let mut hashes = 0_usize;
                while self.peek(hashes) == Some('#') {
                    hashes = hashes.saturating_add(1);
                }
                if self.peek(hashes) == Some('"') {
                    self.bump(hashes);
                    self.raw_string(hashes)?;
                    Ok(Kind::Str)
                } else if word == "r" && hashes == 1 && self.peek(1).is_some_and(is_ident_start) {
                    self.bump(1);
                    while self.peek(0).is_some_and(is_ident_continue) {
                        self.bump(1);
                    }
                    Ok(Kind::Ident)
                } else {
                    Self::err(start, "a raw-string delimiter does not match")
                }
            }
            _ => Ok(Kind::Ident),
        }
    }

    /// A char literal or a lifetime; `self.pos` is at the `'`.
    fn quote(&mut self) -> Result<Kind, LexError> {
        let at = self.here();
        match (self.peek(1), self.peek(2)) {
            (Some('\\'), Some('u')) if self.peek(3) == Some('{') => {
                // `\u{...}`: at most 6 hex digits, underscores anywhere but first (rustc's limits), then `}` and `'`.
                self.bump(4);
                let mut digits = 0_usize;
                let mut first = true;
                loop {
                    match self.peek(0) {
                        Some('}') if digits > 0 => {
                            self.bump(1);
                            break;
                        }
                        Some('_') if !first => self.bump(1),
                        Some(c) if c.is_ascii_hexdigit() && digits < 6 => {
                            digits = digits.saturating_add(1);
                            self.bump(1);
                        }
                        _ => return Self::err(at, "a unicode escape is malformed or never closed"),
                    }
                    first = false;
                }
                if self.peek(0) == Some('\'') {
                    self.bump(1);
                    Ok(Kind::Char)
                } else {
                    Self::err(at, "a character literal is never closed")
                }
            }
            // `\u` without `{` is no escape rustc accepts.
            (Some('\\'), Some('u')) => Self::err(at, "a unicode escape lacks its brace"),
            (Some('\\'), _) => {
                // The escaped character is skipped whatever it is (`'\''`), then up to the closing quote
                // (`\x7f` is the longest of the other escapes).
                self.bump(3);
                for _ in 0..12 {
                    match self.peek(0) {
                        Some('\'') => {
                            self.bump(1);
                            return Ok(Kind::Char);
                        }
                        Some(c) if c != '\n' => self.bump(1),
                        _ => break,
                    }
                }
                Self::err(at, "a character literal is never closed")
            }
            (Some(_), Some('\'')) => {
                self.bump(3);
                Ok(Kind::Char)
            }
            (Some(c), _) if is_ident_start(c) => {
                self.bump(1);
                while self.peek(0).is_some_and(is_ident_continue) {
                    self.bump(1);
                }
                Ok(Kind::Lifetime)
            }
            _ => Self::err(at, "a quote is neither a character literal nor a lifetime"),
        }
    }
}

/// The tokens of a whole source file, or the first thing that cannot be classified with certainty.
fn lex(text: &str) -> Result<Vec<Tok>, LexError> {
    let mut lx = Lexer {
        text,
        chars: text.char_indices().collect(),
        pos: 0,
    };
    let mut out = Vec::new();
    // rustc drops a first line that starts `#!` unless an inner attribute follows: it is a comment, in every file.
    if text
        .strip_prefix("#!")
        .is_some_and(|r| !inner_attribute_follows(r))
    {
        lx.line_comment();
        out.push(Tok {
            kind: Kind::Comment,
            start: 0,
            end: lx.here(),
        });
    }
    while let Some(c) = lx.peek(0) {
        let start = lx.here();
        let kind = if is_rust_whitespace(c) {
            lx.bump(1);
            continue;
        } else if c == '/' && lx.peek(1) == Some('/') {
            lx.line_comment();
            Kind::Comment
        } else if c == '/' && lx.peek(1) == Some('*') {
            lx.block_comment()?;
            Kind::Comment
        } else if c == '"' {
            lx.string()?;
            Kind::Str
        } else if c == '\'' {
            lx.quote()?
        } else if is_ident_start(c) {
            lx.word()?
        } else if c.is_ascii_digit() {
            while lx.peek(0).is_some_and(is_ident_continue) {
                lx.bump(1);
            }
            Kind::Number
        } else if c.is_ascii() && !c.is_ascii_control() {
            lx.bump(1);
            Kind::Punct
        } else {
            return Lexer::err(start, "a character that is no part of Rust source");
        };
        out.push(Tok {
            kind,
            start,
            end: lx.here(),
        });
    }
    Ok(out)
}

/// The 1-based line of byte offset `at`.
fn line_of(text: &str, at: usize) -> usize {
    text.as_bytes()
        .iter()
        .take(at)
        .filter(|&&b| b == b'\n')
        .count()
        .saturating_add(1)
}

fn tok_text<'a>(text: &'a str, t: &Tok) -> &'a str {
    text.get(t.start..t.end).unwrap_or_default()
}

fn is_punct(text: &str, t: Option<&Tok>, p: &str) -> bool {
    t.is_some_and(|t| t.kind == Kind::Punct && tok_text(text, t) == p)
}

fn is_word(text: &str, t: Option<&Tok>, w: &str) -> bool {
    t.is_some_and(|t| t.kind == Kind::Ident && tok_text(text, t) == w)
}

/// An outer or inner attribute, by indices into the comment-free token list and by byte span.
#[derive(Clone, Copy, Debug)]
struct Attr {
    first: usize,
    last: usize,
    start: usize,
    end: usize,
    inner: bool,
}

/// Every `#[...]` and `#![...]`, found by matching `[` and `]` over code tokens only (a bracket in a string, a char
/// or a comment is not a token). `Err` holds the byte offset of an attribute whose bracket never closes.
fn find_attrs(code: &[Tok], text: &str) -> Result<Vec<Attr>, usize> {
    let mut attrs = Vec::new();
    let mut i = 0_usize;
    while let Some(t) = code.get(i) {
        let inner = is_punct(text, code.get(i.saturating_add(1)), "!");
        let open = i.saturating_add(if inner { 2 } else { 1 });
        if !(is_punct(text, Some(t), "#") && is_punct(text, code.get(open), "[")) {
            i = i.saturating_add(1);
            continue;
        }
        let mut depth = 0_usize;
        let mut j = open;
        let last = loop {
            let Some(u) = code.get(j) else {
                return Err(t.start);
            };
            if is_punct(text, Some(u), "[") {
                depth = depth.saturating_add(1);
            } else if is_punct(text, Some(u), "]") {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    break j;
                }
            }
            j = j.saturating_add(1);
        };
        let end = code.get(last).map_or(t.end, |u| u.end);
        attrs.push(Attr {
            first: i,
            last,
            start: t.start,
            end,
            inner,
        });
        i = last.saturating_add(1);
    }
    Ok(attrs)
}

/// What an attribute run is attached to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Item {
    Fn,
    Use,
    Mod,
    /// `impl`, `struct`, `const`, a statement, a macro call: anything else.
    Other,
    /// The file ends after the attributes.
    End,
}

/// The kind of the item starting at token `i`: visibility and the `async`/`unsafe`/`const`/`extern` qualifiers are
/// skipped, then the keyword decides.
fn item_kind(text: &str, code: &[Tok], mut i: usize) -> Item {
    loop {
        let Some(t) = code.get(i) else {
            return Item::End;
        };
        if t.kind != Kind::Ident {
            return Item::Other;
        }
        match tok_text(text, t) {
            "fn" => return Item::Fn,
            "use" => return Item::Use,
            "mod" => return Item::Mod,
            "pub" => {
                i = i.saturating_add(1);
                if is_punct(text, code.get(i), "(") {
                    let mut depth = 0_usize;
                    loop {
                        let Some(u) = code.get(i) else {
                            return Item::Other;
                        };
                        if is_punct(text, Some(u), "(") {
                            depth = depth.saturating_add(1);
                        } else if is_punct(text, Some(u), ")") {
                            depth = depth.saturating_sub(1);
                        }
                        i = i.saturating_add(1);
                        if depth == 0 {
                            break;
                        }
                    }
                }
            }
            "async" | "unsafe" | "default" => i = i.saturating_add(1),
            "const" => {
                let next = code.get(i.saturating_add(1));
                if ["fn", "async", "unsafe", "extern"]
                    .iter()
                    .any(|w| is_word(text, next, w))
                {
                    i = i.saturating_add(1);
                } else {
                    return Item::Other;
                }
            }
            "extern" => {
                i = i.saturating_add(1);
                if code.get(i).is_some_and(|u| u.kind == Kind::Str) {
                    i = i.saturating_add(1);
                }
            }
            _ => return Item::Other,
        }
    }
}

/// The value of a string token, as rustc reads it: a raw string is its text between the quotes; any other string has its
/// escapes decoded (`\n` and the other one-letter escapes, `\x..`, `\u{..}` with underscores, and the string continuation:
/// a backslash before a newline skips the whitespace after it). A malformed escape adds nothing (the lexer has already
/// accepted the token; rustc rejects the file, so no feature name is spelled by it).
fn decoded_value(lit: &str) -> String {
    let prefix: String = lit.chars().take_while(char::is_ascii_alphabetic).collect();
    let rest = lit.get(prefix.len()..).unwrap_or_default();
    let raw = prefix.contains('r');
    let body = if raw { rest.trim_matches('#') } else { rest };
    let body = body
        .strip_prefix('"')
        .and_then(|b| b.strip_suffix('"'))
        .unwrap_or_default();
    if raw {
        return body.to_owned();
    }
    let mut out = String::new();
    let mut cs = body.chars().peekable();
    while let Some(c) = cs.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match cs.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('0') => out.push('\0'),
            Some(e @ ('\\' | '\'' | '"')) => out.push(e),
            Some('x') => {
                let hex: String = (0..2).filter_map(|_| cs.next()).collect();
                if let Ok(v) = u8::from_str_radix(&hex, 16) {
                    out.push(char::from(v));
                }
            }
            Some('u') if cs.peek() == Some(&'{') => {
                cs.next();
                let mut hex = String::new();
                for h in cs.by_ref() {
                    if h == '}' {
                        break;
                    }
                    if h != '_' {
                        hex.push(h);
                    }
                }
                if let Some(v) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    out.push(v);
                }
            }
            Some('\n' | '\r') => {
                while cs
                    .next_if(|w| matches!(w, ' ' | '\t' | '\n' | '\r'))
                    .is_some()
                {}
            }
            _ => {}
        }
    }
    out
}

/// The body of a plain or raw string literal token (`None` for a byte or C string: such a reason is not counted).
fn str_body(lit: &str) -> Option<&str> {
    let s = lit.strip_prefix('r').unwrap_or(lit).trim_matches('#');
    s.strip_prefix('"')?.strip_suffix('"')
}

/// Whether the attribute is exactly `#[ignore = "..."]` on one line, the reason holding `#` and a digit.
fn ignore_cites_issue(text: &str, code: &[Tok], a: &Attr) -> bool {
    let Some(toks) = code.get(a.first..=a.last) else {
        return false;
    };
    let [hash, open, name, eq, lit, close] = toks else {
        return false;
    };
    let shape = is_punct(text, Some(hash), "#")
        && is_punct(text, Some(open), "[")
        && is_word(text, Some(name), "ignore")
        && is_punct(text, Some(eq), "=")
        && lit.kind == Kind::Str
        && is_punct(text, Some(close), "]");
    let one_line = text.get(a.start..a.end).is_some_and(|s| !s.contains('\n'));
    if !(shape && one_line) {
        return false;
    }
    let Some(reason) = str_body(tok_text(text, lit)) else {
        return false;
    };
    reason.match_indices('#').any(|(i, _)| {
        reason
            .get(i.saturating_add(1)..)
            .is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))
    })
}

/// Whether the attribute is the exact gate, exactly `# [ ignore ]` or exactly `# [ ignore = <string> ]`: none of them
/// makes an item a test. Any other attribute whose path starts with `ignore` (`ignore::test`, `ignore(x)`) is an
/// unknown attribute, and a macro behind such a path can add a test.
fn is_ignore_or_gate(text: &str, code: &[Tok], a: &Attr) -> bool {
    if text.get(a.start..a.end) == Some(GATE) {
        return true;
    }
    let Some(toks) = code.get(a.first..=a.last) else {
        return false;
    };
    match toks {
        [hash, open, name, close] => {
            is_punct(text, Some(hash), "#")
                && is_punct(text, Some(open), "[")
                && is_word(text, Some(name), "ignore")
                && is_punct(text, Some(close), "]")
        }
        [hash, open, name, eq, lit, close] => {
            is_punct(text, Some(hash), "#")
                && is_punct(text, Some(open), "[")
                && is_word(text, Some(name), "ignore")
                && is_punct(text, Some(eq), "=")
                && lit.kind == Kind::Str
                && is_punct(text, Some(close), "]")
        }
        _ => false,
    }
}

/// The identifier `w` or its raw spelling `r#w`.
fn is_name(text: &str, t: &Tok, w: &str) -> bool {
    t.kind == Kind::Ident
        && tok_text(text, t)
            .strip_prefix("r#")
            .unwrap_or(tok_text(text, t))
            == w
}

/// Whether the attribute is exactly `#[path = "<name>.rs"]` with a bare file name that is not the scanner's own
/// ([`OWN_FILE`]): that file sits beside (or, for an inline module, below) the file that holds the attribute, so it is a
/// `.rs` source under `src` or `tests`, which the scanner reads (it leaves out only its own file). The crate's
/// `#[path = "x_tests.rs"] mod tests;` pairs are this shape.
fn is_sibling_path_attr(text: &str, code: &[Tok], a: &Attr) -> bool {
    let Some([hash, open, name, eq, lit, close]) = code.get(a.first..=a.last) else {
        return false;
    };
    let body = tok_text(text, lit)
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'));
    let bare = body.is_some_and(|b| {
        b != OWN_FILE
            && b.strip_suffix(".rs").is_some_and(|stem| {
                !stem.is_empty()
                    && stem
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            })
    });
    is_punct(text, Some(hash), "#")
        && is_punct(text, Some(open), "[")
        && is_word(text, Some(name), "path")
        && is_punct(text, Some(eq), "=")
        && lit.kind == Kind::Str
        && is_punct(text, Some(close), "]")
        && bare
}

/// The first byte offset of an attribute that names `cfg` or `cfg_attr` and holds a string with a `\` (an escape or a
/// string continuation could spell `known-failing` without its text), or that names `path` unless it is a sibling
/// `.rs` file (any other `path` pulls in a file the scanner may not read), if any.
fn refused_attr_start(text: &str, code: &[Tok], a: &Attr) -> Option<usize> {
    let toks = code.get(a.first..=a.last)?;
    let names = |w: &str| toks.iter().any(|t| is_name(text, t, w));
    let escaped = toks
        .iter()
        .any(|t| t.kind == Kind::Str && tok_text(text, t).contains('\\'));
    // `path` as the attribute's own name, or as `path = ...` inside a `cfg_attr` (an argument such as `x.path.display()`
    // of `#[error(...)]` is no path attribute).
    let head = toks.get(if a.inner { 3 } else { 2 });
    let in_cfg_attr = names("cfg_attr")
        && toks.windows(2).any(
            |w| matches!(w, [n, e] if is_name(text, n, "path") && is_punct(text, Some(e), "=")),
        );
    let named_path = head.is_some_and(|t| is_name(text, t, "path")) || in_cfg_attr;
    let path = named_path && !is_sibling_path_attr(text, code, a);
    ((names("cfg") || names("cfg_attr")) && escaped || path).then_some(a.start)
}

/// Whether the gate `attrs[k]` is attached as allowed: to a `use`, or to a `fn` that is a helper (the run holds only
/// the gate and plain `ignore` attributes, see [`is_ignore_or_gate`]) or carries an `#[ignore = "... #NNN ..."]` in the same run. The run is the
/// contiguous attributes around the gate (comments between them are not tokens, so they do not end it). Any attribute
/// other than the gate and `ignore` makes the `fn` test-like: the scanner cannot know what an attribute macro adds. A
/// gated `mod` is never allowed, nor is any other item.
fn gate_is_attached_properly(text: &str, code: &[Tok], attrs: &[Attr], k: usize) -> bool {
    let adjacent = |a: usize, b: usize| match (attrs.get(a), attrs.get(b)) {
        (Some(x), Some(y)) => !x.inner && !y.inner && x.last.saturating_add(1) == y.first,
        _ => false,
    };
    let mut lo = k;
    while lo > 0 && adjacent(lo.saturating_sub(1), lo) {
        lo = lo.saturating_sub(1);
    }
    let mut hi = k;
    while adjacent(hi, hi.saturating_add(1)) {
        hi = hi.saturating_add(1);
    }
    let run = attrs.get(lo..=hi).unwrap_or_default();
    let Some(after) = run.last().map(|a| a.last.saturating_add(1)) else {
        return false;
    };
    match item_kind(text, code, after) {
        Item::Use => true,
        Item::Fn => {
            let is_test = run.iter().any(|a| !is_ignore_or_gate(text, code, a));
            !is_test || run.iter().any(|a| ignore_cites_issue(text, code, a))
        }
        Item::Mod | Item::Other | Item::End => false,
    }
}

/// Every line (1-based) holding the text `known-failing` that is a violation. The text may appear only inside the
/// exact [`GATE`] attribute, attached as [`gate_is_attached_properly`] says; every other occurrence (an inner
/// `#![cfg(...)]`, a cfg on a `mod`, `all(...)`, `cfg_attr`, a multi-line cfg, other spacing, a string, a char, a
/// comment) is a violation: it could make a test vanish from `scripts/gate-ui` unnoticed. A file the lexer cannot
/// classify, or an attribute whose bracket never closes, is one violation at the line where the construct starts. So
/// is a `cfg` or `cfg_attr` attribute with a `\` in a string, and a `path` attribute that is not a sibling `.rs` name.
/// A string anywhere whose decoded value holds the feature name, though its text does not, is a violation too.
///
/// Known residual (ADR 0011 section 9): a gated helper or `use` may shadow a name a glob import provides; the gate does
/// not look for it, because the feature is off in `scripts/gate-ui`. Macros that generate tests or attributes and
/// `include!` are not followed.
fn violations(text: &str) -> Vec<usize> {
    let toks = match lex(text) {
        Ok(t) => t,
        Err(e) => return vec![line_of(text, e.at)],
    };
    let code: Vec<Tok> = toks
        .iter()
        .copied()
        .filter(|t| t.kind != Kind::Comment)
        .collect();
    let attrs = match find_attrs(&code, text) {
        Ok(a) => a,
        Err(at) => return vec![line_of(text, at)],
    };
    let refused: Vec<usize> = attrs
        .iter()
        .filter_map(|a| refused_attr_start(text, &code, a))
        .collect();
    let accepted: Vec<(usize, usize)> = attrs
        .iter()
        .enumerate()
        .filter(|(k, a)| {
            text.get(a.start..a.end) == Some(GATE)
                && gate_is_attached_properly(text, &code, &attrs, *k)
        })
        .map(|(_, a)| (a.start, a.end))
        .collect();
    // A string whose decoded value holds the feature name but whose text does not (an escape, a string continuation)
    // spells it in disguise. The one exemption is the plain literal `"known-failing"` inside an accepted gate; the gate
    // is exact text, so no escaped spelling can be inside one.
    let disguised: Vec<usize> = toks
        .iter()
        .filter(|t| t.kind == Kind::Str)
        .filter(|t| {
            let lit = tok_text(text, t);
            decoded_value(lit).contains(FEATURE) && !lit.contains(FEATURE)
        })
        .map(|t| t.start)
        .collect();
    let found: BTreeSet<usize> = text
        .match_indices(FEATURE)
        .map(|(at, _)| at)
        .filter(|at| !accepted.iter().any(|&(s, e)| s <= *at && *at < e))
        .chain(disguised)
        .chain(refused)
        .map(|at| line_of(text, at))
        .collect();
    found.into_iter().collect()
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
    // A helper may carry a plain `ignore` (bare, or with a reason, spaced): exactly `# [ ignore ]` or `# [ ignore = <string> ]`.
    let ignored_helper =
        "#[ignore]\n#[cfg(feature = \"known-failing\")]\n# [ ignore = \"x\" ]\nfn h() {}\n";
    assert_eq!(violations(ignored_helper), Vec::<usize>::new());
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
        (
            "an ignore-prefixed path is a test macro, not an ignore",
            "#[ignore::test]\n#[cfg(feature = \"known-failing\")]\nfn a() {}\n",
        ),
        (
            "an ignore-prefixed path, spaced",
            "#[ignore :: test]\n#[cfg(feature = \"known-failing\")]\nfn a() {}\n",
        ),
        (
            "an ignore with a list is an unknown attribute",
            "#[ignore(x)]\n#[cfg(feature = \"known-failing\")]\nfn a() {}\n",
        ),
        (
            "an ignore-prefixed path beside a plain ignore without a number",
            "#[ignore::test]\n#[cfg(feature = \"known-failing\")]\n#[ignore = \"x\"]\nfn a() {}\n",
        ),
    ] {
        assert_eq!(violations(bad), vec![2], "{name}");
    }
    let two = "#[test]\n#[cfg(feature = \"known-failing\")]\n#[ignore = \"#1\"]\nfn a() {}\n#[test]\n#[cfg(feature = \"known-failing\")]\nfn b() {}\n";
    assert_eq!(violations(two), vec![6]);
}

/// `/* */` comments and blank lines between the attributes do not end the run, so a test stays a test (#638).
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

/// Block comments nest, `//` is inert inside one, a string holding `/*` is no comment, and a comment that never closes
/// is a violation at the line where it opens (the lexer cannot tell what follows), so none of these shapes hides a test
/// rustc sees (#638 rounds 1 and 3). The last row moved from the gate's line (2) to the opener's (4): the file as a whole
/// is the violation now, not the block.
#[test]
fn nested_and_unclosed_comments_never_hide_a_test() {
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
            "a comment that never closes",
            "#[test]\n#[cfg(feature = \"known-failing\")]\n#[ignore = \"#7\"]\n/* x\nfn a() {}\n",
            4,
        ),
    ] {
        assert_eq!(violations(bad), vec![line], "{name}");
    }
}

/// Rows round 2 flagged because a line touching a comment held a `"` or a `#[` (a heuristic: the line might be inside a
/// string). The lexer knows what is a comment, so these are comments and the code around them is judged as rustc sees
/// it. Each was a `flags` row in `nested_and_unclosed_comments_never_hide_a_test`; the gate's verdict now follows the
/// real attributes (#638 round 3).
#[test]
fn a_comment_is_a_comment_whatever_it_holds() {
    for (name, ok) in [
        (
            "a `#[test]` line inside a multi-line comment is no attribute",
            "#[cfg(feature = \"known-failing\")]\n/*\n#[test]\n*/\n#[ignore = \"#7\"]\nfn a() {}\n",
        ),
        (
            "a `\"` on the line that opens a comment",
            "#[cfg(feature = \"known-failing\")]\n#[ignore = \"#7\"] /* \"\n*/\nfn a() {}\n",
        ),
        (
            "a `\"` on a line inside the comment, the ignore after it real",
            "#[test]\n#[cfg(feature = \"known-failing\")]\n/*\n \"\n*/\n#[ignore = \"#7\"]\nfn a() {}\n",
        ),
    ] {
        assert_eq!(violations(ok), Vec::<usize>::new(), "{name}");
    }
}

/// The scanner flags each of these spellings of the gate: an inner `cfg`, a `cfg` on a `mod` or an `impl`, a gate at the
/// end of the file, the feature inside `all(...)`, a multi-line or differently spaced `cfg`, `cfg_attr`, and the text
/// of the feature in a macro, a string or a comment.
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

/// Adversary #638 r2: a `//` inside a string literal is not a line comment, so a `/*` after it on the same line opens a
/// block comment in rustc. The scanner stops scanning the line at the first `//`, misses the opener, does not mark the
/// line as touching a comment (so its `"` is not `suspicious`), and reads the commented-out lines as attributes and
/// items. The texts are rustfmt's own output (rustfmt keeps the shape; the scanner trims the indentation it adds), and
/// rustc with the feature on sees: `a` a test with NO ignore; `m::b` a test inside a gated `mod`.
#[test]
fn a_slash_slash_inside_a_string_does_not_hide_a_block_comment_opener() {
    let mut missed = Vec::new();
    for (name, bad) in [
        (
            "the ignore with an issue number is inside rustc's comment",
            "#[test]\n#[cfg(feature = \"known-failing\")]\n#[doc = \"//\"] /*\n              #[ignore = \"fails until #12\"]\n              // */\nfn a() {}\n",
        ),
        (
            "rustc attaches the gate to a mod of tests, the scanner sees a helper fn",
            "#[cfg(feature = \"known-failing\")]\n#[doc = \"//\"] /*\n              #[ignore = \"#1\"]\n              fn helper() {}\n              // */\nmod m {\n    #[test]\n    fn b() {}\n}\n",
        ),
        (
            "a raw string",
            "#[test]\n#[cfg(feature = \"known-failing\")]\n#[doc = r\"//\"] /*\n#[ignore = \"#12\"]\n// */\nfn a() {}\n",
        ),
    ] {
        if violations(bad).is_empty() {
            missed.push(name);
        }
    }
    assert!(missed.is_empty(), "the scanner passed: {missed:#?}");
}

/// Adversary #638 r2: a multi-line string literal in an attribute makes the scanner read its content as the item. rustc
/// attaches the gate to the `mod` (the `#[allow]` keeps the `ignore` on a module from warning under clippy).
#[test]
fn a_multi_line_attribute_string_does_not_make_a_gated_mod_look_like_a_helper() {
    let bad = "#[cfg(feature = \"known-failing\")]\n#[allow(unused_attributes)]\n#[ignore = \"#1\"]\n#[doc = \"\nfn helper() {}\n\"]\nmod m {\n    #[test]\n    fn b() {}\n}\n";
    assert!(
        !violations(bad).is_empty(),
        "the scanner passed a gated mod"
    );
}

/// Adversary #638 r2 (control, passes): shapes legitimate code uses keep passing. Round 3 flipped two assertions that the
/// round-2 heuristic flagged "fail closed" and the lexer proves benign (see the comments inside).
#[test]
fn adversary_r2_controls() {
    let doc_block = "#[test]\n/** why it fails */\n#[cfg(feature = \"known-failing\")]\n#[ignore = \"#7\"]\nfn a() {}\n";
    assert_eq!(violations(doc_block), Vec::<usize>::new());
    let slash_in_line_comment = "#[test]\n// a /* in a line comment opens nothing\n#[cfg(feature = \"known-failing\")]\n#[ignore = \"#7\"]\nfn a() {}\n";
    assert_eq!(violations(slash_in_line_comment), Vec::<usize>::new());
    let close_in_line_comment = "#[test]\n// */ in a line comment closes nothing\n#[cfg(feature = \"known-failing\")]\n#[ignore = \"#7\"]\nfn a() {}\n";
    assert_eq!(violations(close_in_line_comment), Vec::<usize>::new());
    // Round 3 (the lexer decides): an opener inside a string is a string, and a comment after a closed block comment is
    // a comment. The round-2 control flagged both (fail closed, heuristic); both are benign and now pass.
    let opener_in_string =
        "#[test]\n#[cfg(feature = \"known-failing\")]\n#[ignore = \"#7 /* x\"]\nfn a() {}\n";
    assert_eq!(violations(opener_in_string), Vec::<usize>::new());
    let trailing = "#[cfg(feature = \"known-failing\")]\n/* a */ // b\nfn helper() {}\n";
    assert_eq!(violations(trailing), Vec::<usize>::new());
    // An ignore split over lines does not count (its reason must sit on one line): flagged.
    let split =
        "#[test]\n#[cfg(feature = \"known-failing\")]\n#[ignore =\n    \"#7\"]\nfn a() {}\n";
    assert!(!violations(split).is_empty(), "a split ignore");
    let cfg_attr = "#[test]\n#[cfg(feature = \"known-failing\")]\n#[cfg_attr(unix, ignore = \"#7\")]\nfn a() {}\n";
    assert!(
        !violations(cfg_attr).is_empty(),
        "cfg_attr ignore does not count as the ignore"
    );
}

/// Security #638 r2: shapes a line-based reading misjudges. Each is flagged: rustc runs the test without an ignore that
/// names an issue.
#[test]
fn security_r2_shapes_are_flagged() {
    for (name, bad) in [
        (
            "a `//` inside a string hides the `/*` after it",
            "#[cfg(feature = \"known-failing\")]\n#[ignore = \"see http://x\"] /*\nfn helper() {}\n*/\n#[test]\nfn a() {}\n",
        ),
        (
            "a multi-line ignore string holding `fn a() */ \"]`",
            "#[cfg(feature = \"known-failing\")]\n#[ignore = \"\n/*\nfn a() */ \"]\n#[test]\nfn real() {}\n",
        ),
        (
            "a multi-line ignore string holding `fn b()`",
            "#[cfg(feature = \"known-failing\")]\n#[ignore = \"\nfn b() \"]\n#[test]\nfn real() {}\n",
        ),
        (
            "`#[ignore = \"x\"] #[test]` on one line",
            "#[cfg(feature = \"known-failing\")]\n#[ignore = \"x\"] #[test]\nfn a() {}\n",
        ),
        (
            "`#[ignore] #[test]` on one line",
            "#[cfg(feature = \"known-failing\")]\n#[ignore] #[test]\nfn a() {}\n",
        ),
    ] {
        assert!(!violations(bad).is_empty(), "{name}: passed");
    }
}

// ---- the lexer ----

#[expect(
    clippy::unwrap_used,
    reason = "a test helper outside a #[test] fn: the clippy.toml allowance does not reach it"
)]
fn lexed(text: &str) -> Vec<(Kind, &str)> {
    lex(text)
        .unwrap()
        .iter()
        .map(|t| (t.kind, text.get(t.start..t.end).unwrap()))
        .collect()
}

#[expect(
    clippy::unwrap_used,
    reason = "a test helper outside a #[test] fn: the clippy.toml allowance does not reach it"
)]
fn lex_error(text: &str) -> (usize, &'static str) {
    let e = lex(text).unwrap_err();
    (e.at, e.what)
}

#[test]
fn the_lexer_reads_comments() {
    use Kind::{Comment, Ident};
    // Line comments, doc comments included, end at the newline and hold anything.
    assert_eq!(
        lexed("// a /* b \"\n/// c '\n//! d\nx"),
        [
            (Comment, "// a /* b \""),
            (Comment, "/// c '"),
            (Comment, "//! d"),
            (Ident, "x")
        ]
    );
    // Block comments nest, doc forms included; a quote inside one opens nothing.
    assert_eq!(
        lexed("/* a /* b */ \" c */ x /** d */ /*! e */ y"),
        [
            (Comment, "/* a /* b */ \" c */"),
            (Ident, "x"),
            (Comment, "/** d */"),
            (Comment, "/*! e */"),
            (Ident, "y")
        ]
    );
    // A nested comment holding a string-looking text, `*/` after a `//` still closes it, `/*/` opens one.
    assert_eq!(
        lexed("/* /* \"x\" */ // */ y"),
        [(Comment, "/* /* \"x\" */ // */"), (Ident, "y")]
    );
    assert_eq!(lexed("/*/ x */ z"), [(Comment, "/*/ x */"), (Ident, "z")]);
    // Non-nested reading would end the first comment at the first `*/`.
    assert_eq!(lexed("/* /* */ */ w").len(), 2);
}

#[test]
fn the_lexer_reads_strings() {
    use Kind::{Comment, Ident, Punct, Str};
    assert_eq!(
        lexed(r#""a\"b" "c\\" "//" "/*" x"#),
        [
            (Str, r#""a\"b""#),
            (Str, r#""c\\""#),
            (Str, r#""//""#),
            (Str, r#""/*""#),
            (Ident, "x")
        ]
    );
    // A multi-line string, and a byte and a C string.
    assert_eq!(
        lexed("\"a\n/*\nb\" b\"x\" c\"y\""),
        [(Str, "\"a\n/*\nb\""), (Str, "b\"x\""), (Str, "c\"y\"")]
    );
    // A `//` inside a string does not start a comment, and the `/*` after it does.
    assert_eq!(
        lexed("\"//\" /* c */ ;"),
        [(Str, "\"//\""), (Comment, "/* c */"), (Punct, ";")]
    );
}

#[test]
fn the_lexer_reads_raw_strings_by_their_hashes() {
    use Kind::{Ident, Str};
    assert_eq!(lexed(r#"r"a\" x"#), [(Str, r#"r"a\""#), (Ident, "x")]);
    assert_eq!(
        lexed(r##"r#"a"b"# x"##),
        [(Str, r##"r#"a"b"#"##), (Ident, "x")]
    );
    // A `"#` inside a two-hash raw string does not close it.
    assert_eq!(
        lexed(r###"r##"a"#b"## x"###),
        [(Str, r###"r##"a"#b"##"###), (Ident, "x")]
    );
    assert_eq!(
        lexed(r##"br#"x"# cr#"y"#"##),
        [(Str, r##"br#"x"#"##), (Str, r##"cr#"y"#"##)]
    );
    // Comment openers and a lone quote inside a raw string are text.
    assert_eq!(
        lexed(r##"r#"/* // ' "# z"##),
        [(Str, r##"r#"/* // ' "#"##), (Ident, "z")]
    );
    // A raw identifier is an identifier, and a plain `r` or `b` is a name.
    assert_eq!(
        lexed("r#type r b + 1"),
        [
            (Ident, "r#type"),
            (Ident, "r"),
            (Ident, "b"),
            (Kind::Punct, "+"),
            (Kind::Number, "1")
        ]
    );
}

#[test]
fn the_lexer_reads_chars_apart_from_lifetimes() {
    use Kind::{Char, Comment, Ident, Lifetime, Punct, Str};
    assert_eq!(
        lexed(r#"'x' '\'' '\\' '\u{1F600}' '"' '/' 'é' b'x' b'\'' ' '"#),
        [
            (Char, "'x'"),
            (Char, r"'\''"),
            (Char, r"'\\'"),
            (Char, r"'\u{1F600}'"),
            (Char, "'\"'"),
            (Char, "'/'"),
            (Char, "'é'"),
            (Char, "b'x'"),
            (Char, r"b'\''"),
            (Char, "' '"),
        ]
    );
    // A char literal holding `"` opens no string; one holding `/` then `*` is a char then a comment opener.
    assert_eq!(
        lexed("'\"' /* c */ x"),
        [(Char, "'\"'"), (Comment, "/* c */"), (Ident, "x")]
    );
    assert_eq!(lexed("'/'/* c */"), [(Char, "'/'"), (Comment, "/* c */")]);
    // Lifetimes and labels, also beside comments and other quotes.
    assert_eq!(
        lexed("&'a str 'static '_ 'outer: <'a,'b>"),
        [
            (Punct, "&"),
            (Lifetime, "'a"),
            (Ident, "str"),
            (Lifetime, "'static"),
            (Lifetime, "'_"),
            (Lifetime, "'outer"),
            (Punct, ":"),
            (Punct, "<"),
            (Lifetime, "'a"),
            (Punct, ","),
            (Lifetime, "'b"),
            (Punct, ">"),
        ]
    );
    assert_eq!(
        lexed("'a/* c */ 'b // d\n\"s\""),
        [
            (Lifetime, "'a"),
            (Comment, "/* c */"),
            (Lifetime, "'b"),
            (Comment, "// d"),
            (Str, "\"s\"")
        ]
    );
    // A lifetime is not taken for the start of a char literal that swallows the code after it.
    assert_eq!(
        lexed("fn f<'a>(x: &'a u8) { \"s\" }")
            .iter()
            .filter(|(k, _)| *k == Kind::Str)
            .count(),
        1
    );
}

#[test]
fn the_lexer_fails_closed_on_what_it_cannot_classify() {
    for (name, text, at) in [
        ("an unterminated string", "x\n\"abc", 2),
        ("a string ending in an escaped quote", "\"abc\\\"", 0),
        ("an unterminated comment", "a\n/* b", 2),
        ("an unterminated nested comment", "/* a /* b */ c", 0),
        ("an unterminated raw string", "r#\"abc\"", 2),
        ("a raw string with too few closing hashes", "r##\"abc\"#", 3),
        ("a raw-string delimiter without a quote", "r##x", 0),
        ("a byte raw delimiter without a quote", "br#x", 0),
        ("an unterminated char", "'\\u{12", 0),
        ("a lone quote at the end", "x '", 2),
        ("a quote before a digit", "'1", 0),
        ("a byte literal that is a lifetime", "b'a", 0),
        ("a character outside Rust source", "x \u{20AC}", 2),
    ] {
        let (found, what) = lex_error(text);
        assert_eq!(found, at, "{name}: {what}");
        assert!(!what.is_empty(), "{name}");
        // ... and the scanner reports it as a violation, never as clean.
        assert_eq!(violations(text), vec![line_of(text, at)], "{name}");
    }
}

/// An attribute whose bracket never closes, and a bracket inside a string or a char, which is no bracket.
#[test]
fn attributes_are_matched_over_tokens_not_text() {
    assert_eq!(
        violations("#[cfg(feature = \"known-failing\")]\n#[test\nfn a() {}\n"),
        vec![2],
        "an unclosed attribute"
    );
    let strings_inert = "#[cfg(feature = \"known-failing\")]\n#[doc = \"]\"]\n#[doc = r\"[\"]\n#[doc = '\\'']\n#[ignore = \"#7\"]\nfn helper() {}\n";
    assert_eq!(violations(strings_inert), Vec::<usize>::new());
    // The same, with a test: the `]` in a string does not end the attribute early, so the ignore is seen.
    let with_test = "#[test]\n#[cfg(feature = \"known-failing\")]\n#[doc = \"]\"] #[ignore = \"#7\"]\nfn a() {}\n";
    assert_eq!(violations(with_test), Vec::<usize>::new());
}

/// The item a gate is attached to decides: `fn` and `use` pass (with qualifiers and visibility), `mod` and everything
/// else is flagged, also behind qualifiers.
#[test]
fn the_item_kind_comes_from_the_tokens() {
    let g = "#[cfg(feature = \"known-failing\")]\n";
    for ok in [
        "fn a() {}",
        "pub fn a() {}",
        "pub(crate) fn a() {}",
        "pub ( in crate::x ) async fn a() {}",
        "async fn a() {}",
        "unsafe fn a() {}",
        "const fn a() {}",
        "pub const unsafe fn a() {}",
        "extern \"C\" fn a() {}",
        "pub async unsafe extern \"C\" fn a() {}",
        "use std::fmt;",
        "pub use std::fmt;",
    ] {
        assert_eq!(
            violations(&format!("{g}{ok}\n")),
            Vec::<usize>::new(),
            "{ok}"
        );
    }
    for bad in [
        "mod m {}",
        "pub mod m {}",
        "pub(crate) mod m;",
        "unsafe mod m {}",
        "impl T {}",
        "unsafe impl T {}",
        "struct S;",
        "const X: u8 = 1;",
        "static X: u8 = 1;",
        "extern crate x;",
        "extern \"C\" {}",
        "macro_rules! m {}",
        "m!();",
        "let x = 1;",
        "{}",
    ] {
        assert_eq!(violations(&format!("{g}{bad}\n")), vec![1], "{bad}");
    }
    // An inner attribute before the gate is no part of the run: the helper stays a helper.
    let inner_before =
        "#![allow(dead_code)]\n#[cfg(feature = \"known-failing\")]\nfn helper() {}\n";
    assert_eq!(violations(inner_before), Vec::<usize>::new());
    // A run on one line.
    let one_line = "#[test] #[cfg(feature = \"known-failing\")] #[ignore = \"#7\"] fn a() {}\n";
    assert_eq!(violations(one_line), Vec::<usize>::new());
}

/// A reason is counted only from a plain or raw string; an escape-built `#` is not counted (fail closed).
#[test]
fn an_ignore_reason_is_counted_from_plain_and_raw_strings_only() {
    let g = "#[test]\n#[cfg(feature = \"known-failing\")]\n";
    assert_eq!(
        violations(&format!("{g}#[ignore = r#\"#7\"#]\nfn a() {{}}\n")),
        Vec::<usize>::new()
    );
    assert_eq!(
        violations(&format!("{g}#[ignore = r\"#7\"]\nfn a() {{}}\n")),
        Vec::<usize>::new()
    );
    for bad in [
        "#[ignore = b\"#7\"]",
        "#[ignore = \"\\x237\"]",
        "#[ignore(\"#7\")]",
        "#[ignore = 7]",
    ] {
        assert_eq!(
            violations(&format!("{g}{bad}\nfn a() {{}}\n")),
            vec![2],
            "{bad}"
        );
    }
}

/// Every source of this crate lexes (the scanner's own file included: it holds every literal kind as text), so a real
/// file never fails closed by accident, and the scanner's own file is a plain violation-free lex.
#[test]
fn every_source_of_the_crate_lexes_cleanly() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for d in ["src", "tests"] {
        sources(&root.join(d), &mut files).unwrap();
    }
    assert!(files.len() > 20, "found only {} sources", files.len());
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        if let Err(e) = lex(&text) {
            panic!("{}:{}: {}", f.display(), line_of(&text, e.at), e.what);
        }
    }
}

// ---- adversary #638 round 3 ----

/// Adversary #638 r3: rustc drops a first line that starts with `#!` and is not followed by `[` (a shebang), in every
/// source file, modules under `src/` included; the lexer reads it as code. Each text below compiles on edition 2024
/// and, with `--features known-failing`, runs `a` as a test with NO issue-numbered ignore (checked in a scratch crate).
/// main's line-based scanner flagged all four (the shebang line was no attribute, so the `#[test]` sat in the gate's
/// block): a regression.
#[test]
fn a_shebang_line_does_not_hide_a_test_rustc_sees() {
    let mut missed = Vec::new();
    for (name, bad) in [
        (
            "a quote in the shebang opens a string that swallows #[test]",
            "#!/usr/bin/env x \"\n#[test]\n// \"\n#[cfg(feature = \"known-failing\")]\nfn a() {}\n",
        ),
        (
            "a /* in the shebang opens a comment that swallows #[test]",
            "#!/x /*\n#[test]\n// */\n#[cfg(feature = \"known-failing\")]\nfn a() {}\n",
        ),
        (
            "a raw string in the shebang swallows #[test]",
            "#!x r#\"\n#[test]\n// \"#\n#[cfg(feature = \"known-failing\")]\nfn a() {}\n",
        ),
        (
            "the shebang holds an issue-numbered ignore rustc never sees",
            "#!x #[ignore = \"fails until #1\"]\n#[cfg(feature = \"known-failing\")]\n#[test]\nfn a() {}\n",
        ),
    ] {
        if violations(bad).is_empty() {
            missed.push(name);
        }
    }
    assert!(missed.is_empty(), "the scanner passed: {missed:#?}");
}

/// Control (passes): `#!` followed by `[` (whitespace and comments between allowed) is an inner attribute, not a
/// shebang, in rustc and in the lexer alike.
#[test]
fn a_hash_bang_bracket_is_an_inner_attribute() {
    let inner =
        "#! /* c */ [allow(dead_code)]\n#[cfg(feature = \"known-failing\")]\nfn helper() {}\n";
    assert_eq!(violations(inner), Vec::<usize>::new());
    let inner_gate = "#! [cfg(feature = \"known-failing\")]\n#[test]\nfn a() {}\n";
    assert_eq!(violations(inner_gate), vec![1]);
}

/// Adversary #638 r3: rustc compares the UNESCAPED value of a cfg string, so an escape, a string continuation or a
/// unicode escape names the feature without the text `known-failing`; the scanner's text search sees nothing. Each
/// compiles on edition 2024 and runs `a` with `--features known-failing` (checked in a scratch crate). The same gap
/// was in main's scanner (pre-existing), but the ADR's claim that every other spelling fails is not true.
#[test]
fn an_escaped_feature_name_is_still_the_feature() {
    let mut missed = Vec::new();
    for (name, bad) in [
        (
            "a \\x2d escape",
            "#[cfg(feature = \"known\\x2dfailing\")]\n#[test]\nfn a() {}\n",
        ),
        (
            "a string continuation",
            "#[cfg(feature = \"known-\\\n   failing\")]\n#[test]\nfn a() {}\n",
        ),
        (
            "a unicode escape",
            "#[cfg(feature = \"\\u{6b}nown-failing\")]\n#[test]\nfn a() {}\n",
        ),
    ] {
        if violations(bad).is_empty() {
            missed.push(name);
        }
    }
    assert!(missed.is_empty(), "the scanner passed: {missed:#?}");
}

/// Adversary #638 r3 (fail closed on legitimate code, minor): rustc accepts underscores in a `\u{...}` escape, so the
/// escape is not bounded by `\u{10FFFF}`'s length; the lexer gives up after 12 characters.
#[test]
fn the_lexer_reads_every_unicode_escape_rustc_accepts() {
    let text = "const C: char = '\\u{1_F_6_0_0__}';\n";
    assert!(lex(text).is_ok(), "{:?}", lex(text));
}

/// Controls (pass): literal and lifetime forms the round-3 lexer must keep apart.
#[test]
fn adversary_r3_lexer_controls() {
    use Kind::{Char, Ident, Lifetime, Punct, Str};
    assert_eq!(
        lexed(r###"cr##"a"#b"## b'\x7f' '\u{10FFFF}' '\\' "x" 'a: r#fn"###),
        [
            (Str, r###"cr##"a"#b"##"###),
            (Char, r"b'\x7f'"),
            (Char, r"'\u{10FFFF}'"),
            (Char, r"'\\'"),
            (Str, "\"x\""),
            (Lifetime, "'a"),
            (Punct, ":"),
            (Ident, "r#fn"),
        ]
    );
    // A char holding `"` and one holding `'` do not open strings; the attribute after them is seen.
    let chars =
        "#[test]\n#[doc = '\"'] #[doc = '\\''] #[cfg(feature = \"known-failing\")]\nfn a() {}\n";
    assert_eq!(violations(chars), vec![2]);
    // A spaced attribute `# [test]` is an attribute.
    let spaced = "# [test]\n#[cfg(feature = \"known-failing\")]\nfn a() {}\n";
    assert_eq!(violations(spaced), vec![2]);
    // `r#fn` is no `fn` item.
    assert_eq!(
        violations("#[cfg(feature = \"known-failing\")]\nr#fn a() {}\n"),
        vec![1]
    );
    // A raw ignore reason whose hashes sit beside the quotes is read by its body.
    let raw = "#[test]\n#[cfg(feature = \"known-failing\")]\n#[ignore = r##\"\"#\"##]\nfn a() {}\n";
    assert_eq!(violations(raw), vec![2]);
}

// ---- #638 round 4 ----

/// rustc's `strip_shebang`: a first line starting `#!` is dropped unless the next token that is no whitespace and no
/// plain comment is `[`. A doc comment is a token, so it makes the line a shebang. Each row is `(text, is a shebang)`.
#[test]
fn a_first_line_is_a_shebang_exactly_when_rustc_strips_it() {
    for (text, shebang) in [
        ("#!/usr/bin/env x\nfn a() {}\n", true),
        ("#!\nfn a() {}\n", true),
        ("#!", true),
        ("#!x\n", true),
        ("#![allow(x)]\n", false),
        ("#! [allow(x)]\n", false),
        ("#!\n[allow(x)]\n", false),
        ("#! /* c */ [x]\n", false),
        ("#! /* a /* nested */ b */ [x]\n", false),
        ("#! // c\n[x]\n", false),
        ("#!\u{85}[x]\n", false),
        ("#!\u{200e}[x]\n", false),
        // A doc comment is a token, not skipped: the line is a shebang.
        ("#! /** d */ [x]\n", true),
        ("#! /*! d */ [x]\n", true),
        ("#! /// d\n[x]\n", true),
        ("#! //! d\n[x]\n", true),
        // `/**/`, `/***/` and `////` are plain comments.
        ("#! /**/ [x]\n", false),
        ("#! /***/ [x]\n", false),
        ("#! //// c\n[x]\n", false),
        // An unterminated comment leaves nothing after it: shebang.
        ("#! /* never closed [x]\n", true),
        // Only the very start of the file counts.
        ("\n#!x\n", false),
        (" #!x\n", false),
    ] {
        let toks = lex(text).unwrap_or_default();
        let first = toks.first().map(|t| (t.kind, text.get(t.start..t.end)));
        if shebang {
            // The whole first line is one comment token.
            assert_eq!(
                first,
                Some((Kind::Comment, text.lines().next())),
                "{text:?}"
            );
        } else {
            assert!(
                first.is_some_and(|(k, _)| k != Kind::Comment),
                "{text:?}: {first:?}"
            );
        }
    }
}

/// `#[ignore]` is an ignore only as the exact token sequence `# [ ignore ]` or `# [ ignore = <string> ]`; any other
/// attribute whose path starts with the word is a test macro (a `mod ignore { pub use ...::test; }` or `use tokio as
/// ignore;` makes `#[ignore::test]` a real test), and the gate is only the exact attribute, never a prefix of one.
#[test]
fn an_ignore_prefixed_path_is_test_like_and_the_gate_is_exact() {
    let gate = "#[cfg(feature = \"known-failing\")]";
    for attr in [
        "#[ignore::test]",
        "#[ignore :: test]",
        "#[ignore(x)]",
        "#[ignore::test(x)]",
        "#[ignore = \"x\"::y]",
        "#[ignore = \"x\" y]",
        "#[ignore ignore]",
        "#[ignore = 7 8]",
        "#[ignore =]",
        "#[ignore = = \"x\"]",
    ] {
        assert_eq!(
            violations(&format!("{attr}\n{gate}\nfn a() {{}}\n")),
            vec![2],
            "{attr} before the gate"
        );
        assert_eq!(
            violations(&format!("{gate}\n{attr}\nfn a() {{}}\n")),
            vec![1],
            "{attr} after the gate"
        );
    }
    for attr in ["#[ignore]", "#[ignore = \"x\"]", "# [ ignore = r\"x\" ]"] {
        assert_eq!(
            violations(&format!("{attr}\n{gate}\nfn a() {{}}\n")),
            Vec::<usize>::new(),
            "{attr}"
        );
    }
    // The gate is the whole attribute: a longer attribute that starts like it is not the gate, nor is a comment in it.
    for bad in [
        "#[cfg(feature = \"known-failing\")] fn a() {}\n#[cfg(feature = \"known-failing\", x)]\nfn b() {}\n",
        "#[cfg(feature = /* c */ \"known-failing\")]\nfn b() {}\n",
        "#[cfg(feature = \"known-failing\")\n]\nfn b() {}\n",
    ] {
        assert!(!violations(bad).is_empty(), "{bad:?}");
    }
}

/// Any `\` in a string inside a `cfg` or `cfg_attr` attribute could spell the feature name without the text; such an
/// attribute is a violation, wherever the string sits and whichever way the attribute is spelled.
#[test]
fn a_backslash_in_a_cfg_string_is_a_violation() {
    for (name, bad) in [
        (
            "an escape inside the feature name",
            "#[cfg(feature = \"known\\x2dfailing\")]\nfn a() {}\n",
        ),
        (
            "a string continuation, past the first line",
            "#[cfg(feature = \"known-\\\n  failing\")]\nfn a() {}\n",
        ),
        (
            "an escape in a cfg_attr",
            "#[cfg_attr(unix, cfg(feature = \"\\u{6b}nown-failing\"))]\nfn a() {}\n",
        ),
        (
            "an escape in a nested all()",
            "#[cfg(all(unix, feature = \"known\\u{2d}failing\"))]\nfn a() {}\n",
        ),
        (
            "a raw identifier cfg",
            "#[r#cfg(feature = \"known\\x2dfailing\")]\nfn a() {}\n",
        ),
        (
            "an escape unrelated to the feature, still refused",
            "#[cfg(target_os = \"li\\x6eux\")]\nfn a() {}\n",
        ),
    ] {
        assert_eq!(violations(bad), vec![1], "{name}");
    }
    // An escape in an attribute that is no cfg is not touched.
    let other = "#[doc = \"a\\nb\"]\n#[expect(dead_code, reason = \"x\\\"y\")]\nfn a() {}\n";
    assert_eq!(violations(other), Vec::<usize>::new());
    // The exact gate stays the only accepted spelling.
    let gate = "#[cfg(feature = \"known-failing\")]\nfn h() {}\n";
    assert_eq!(violations(gate), Vec::<usize>::new());
}

/// A `path` attribute pulls in a file the scanner does not read (the extension is not `.rs`, or the directory is not
/// scanned), so any `path` attribute is a violation, at the line of the attribute, also inside a `cfg_attr`.
#[test]
fn a_path_attribute_is_a_violation() {
    for (name, bad, line) in [
        ("on a mod", "#[path = \"hidden.txt\"]\nmod hidden;\n", 1),
        (
            "after other lines",
            "fn a() {}\n\n#[path = \"../x.rs\"] mod m;\n",
            3,
        ),
        ("spaced", "# [ path = \"x\" ]\nmod m;\n", 1),
        (
            "inside cfg_attr",
            "#[cfg_attr(unix, path = \"x.txt\")]\nmod m;\n",
            1,
        ),
        ("a raw identifier", "#[r#path = \"x\"]\nmod m;\n", 1),
        ("a path attribute with a list", "#[path(x)]\nmod m;\n", 1),
        ("a path attribute with no value", "#[path]\nmod m;\n", 1),
        ("an inner attribute", "#![path = \"x.txt\"]\n", 1),
        ("a directory", "#[path = \"d/x.rs\"]\nmod m;\n", 1),
        ("a parent", "#[path = \"../x.rs\"]\nmod m;\n", 1),
        ("an absolute path", "#[path = \"/x.rs\"]\nmod m;\n", 1),
        ("an escape", "#[path = \"x\\u{2e}rs\"]\nmod m;\n", 1),
        ("a raw string", "#[path = r\"x.rs\"]\nmod m;\n", 1),
        ("a hidden extension", "#[path = \"x.rs.txt\"]\nmod m;\n", 1),
        ("no stem", "#[path = \".rs\"]\nmod m;\n", 1),
        (
            "another attribute in it",
            "#[path(x) = \"x.rs\"]\nmod m;\n",
            1,
        ),
    ] {
        assert_eq!(violations(bad), vec![line], "{name}");
    }
    // The crate's own shape, a bare `.rs` file beside the module, is scanned and passes.
    let sibling = "#[cfg(test)]\n#[path = \"x_tests.rs\"]\nmod tests;\n";
    assert_eq!(violations(sibling), Vec::<usize>::new());
    // The word `path` outside an attribute, or in a string or a doc, is no attribute.
    let fine = "fn path() {}\n/// path\n#[doc = \"path\"]\nfn b(path: u8) { let _ = path; }\n#[error(\"x\", y.path.display())]\nfn c() {}\n";
    assert_eq!(violations(fine), Vec::<usize>::new());
}

/// rustc reads `\u{...}` with up to 6 hex digits and any number of underscores that do not lead; nothing else.
#[test]
fn a_unicode_escape_follows_rustcs_limits() {
    for ok in [
        "'\\u{1F600}'",
        "'\\u{0}'",
        "'\\u{10FFFF}'",
        "'\\u{1_F_6_0_0__}'",
        "'\\u{0_0_0_0_0_0}'",
        "'\\u{1________________________2}'",
        "'\\u{1_}'",
    ] {
        assert!(lex(&format!("{ok} x")).is_ok(), "{ok}");
    }
    for bad in [
        "'\\u{_1F600}'",
        "'\\u{1234567}'",
        "'\\u{12_34_567}'",
        "'\\u{}'",
        "'\\u{_}'",
        "'\\u{12G}'",
        "'\\u{12'",
        "'\\u1F600'",
    ] {
        assert!(lex(&format!("{bad} x")).is_err(), "{bad}");
    }
}

/// Whitespace is exactly Rust's `Pattern_White_Space`; any other character is outside Rust source.
#[test]
fn whitespace_is_exactly_rusts_pattern_white_space() {
    use Kind::Ident;
    for c in [
        '\u{9}', '\u{a}', '\u{b}', '\u{c}', '\u{d}', ' ', '\u{85}', '\u{200e}', '\u{200f}',
        '\u{2028}', '\u{2029}',
    ] {
        assert_eq!(
            lexed(&format!("a{c}b")),
            [(Ident, "a"), (Ident, "b")],
            "U+{:04X}",
            u32::from(c)
        );
    }
    for c in [
        '\u{a0}', '\u{1680}', '\u{2000}', '\u{200b}', '\u{202f}', '\u{3000}', '\u{feff}',
    ] {
        assert!(lex(&format!("a{c}b")).is_err(), "U+{:04X}", u32::from(c));
    }
}

// ---- adversary #638 round 4 ----

/// Adversary #638 r4 [major]: `cfg_select!` (stable in the pinned 1.100.0) compares the UNESCAPED value of a cfg string,
/// exactly as `#[cfg]` does, but it is a macro call, not an attribute, so the round-4 rule "a `\` in a string inside a
/// `cfg` or `cfg_attr` attribute" does not reach it, and the text search sees no `known-failing`. Checked with
/// `rustc --edition 2024 --test --cfg 'feature="known-failing"'`: each input builds and RUNS `a` (`1 passed`) with the
/// feature and has 0 tests without it, a gated test with no issue-numbered ignore.
#[test]
fn a_cfg_select_with_an_escaped_feature_name_is_a_violation() {
    let mut missed = Vec::new();
    for (name, bad) in [
        (
            "a \\x2d escape",
            "cfg_select! {\n    feature = \"known\\x2dfailing\" => {\n        #[test]\n        fn a() {}\n    }\n    _ => {}\n}\n",
        ),
        (
            "a unicode escape",
            "cfg_select! {\n    feature = \"\\u{6b}nown-failing\" => {\n        #[test]\n        fn a() {}\n    }\n    _ => {}\n}\n",
        ),
        (
            "a string continuation",
            "cfg_select! {\n    all(feature = \"known-\\\n failing\") => {\n        #[test]\n        fn a() {}\n    }\n    _ => {}\n}\n",
        ),
    ] {
        if violations(bad).is_empty() {
            missed.push(name);
        }
    }
    assert!(missed.is_empty(), "the scanner passed: {missed:#?}");
}

/// Adversary #638 r4 [minor]: the `#[path = "<bare>.rs"]` exception is justified as "a `.rs` source under `src` or
/// `tests`, which the scanner reads", but one such sibling is NOT read: the scanner's own file, which
/// `exclude_own` drops. (The own file is compiled as its own test target anyway, so this widens nothing that was not
/// already unscanned; the claim is still not exactly true.)
#[test]
fn a_path_to_the_scanners_own_unscanned_file_is_a_violation() {
    let text = "#[path = \"known_failing_473.rs\"]\nmod kf;\n";
    assert_eq!(violations(text), vec![1]);
}

/// Controls (pass): the unescaped `cfg_select!` spelling is caught by the text rule.
#[test]
fn adversary_r4_a_plain_cfg_select_is_a_violation() {
    let plain = "cfg_select! {\n    feature = \"known-failing\" => {\n        #[test]\n        fn a() {}\n    }\n    _ => {}\n}\n";
    assert_eq!(violations(plain), vec![2]);
    let raw = "cfg_select! {\n    feature = r\"known-failing\" => { #[test] fn a() {} }\n    _ => {}\n}\n";
    assert_eq!(violations(raw), vec![2]);
}

/// Controls (pass): more shebang rows checked against rustc's `strip_shebang` by hand (`rustc_lexer`: whitespace and
/// non-doc comments are skipped; `/*!` and `/**x` are doc comments; `/*/ */` is a plain comment).
#[test]
fn adversary_r4_shebang_rows() {
    for (text, shebang) in [
        ("#!\r\n[allow(x)]\n", false),
        ("#! /*!*/ [x]\n", true),
        ("#! /*/ */ [x]\n", false),
        ("#! /**", true),
        ("#! /* */ /* */ // c\n /**/ [x]\n", false),
        ("#! \"[\"\n", true),
        ("#!/usr/bin/env -S cargo +nightly -Zscript\n", true),
        ("#!(x)\n", true),
        ("#!!\n[x]\n", true),
    ] {
        let toks = lex(text).unwrap_or_default();
        let first = toks.first().map(|t| t.kind);
        assert_eq!(first == Some(Kind::Comment), shebang, "{text:?}: {toks:?}");
    }
    // A stripped shebang never holds a counted ignore, and an inner attribute after `#!` is still read as code.
    let hidden_ignore =
        "#!x #[ignore = \"#1\"]\n#[cfg(feature = \"known-failing\")]\n#[test]\nfn a() {}\n";
    assert_eq!(violations(hidden_ignore), vec![2]);
    let inner_gate = "#!\n// c\n[cfg(feature = \"known-failing\")]\n#[test]\nfn a() {}\n";
    assert_eq!(violations(inner_gate), vec![3]);
}

/// Controls (pass): an ignore reason counts only from a single-line plain or raw `str`; byte, C and raw-C strings and
/// a split attribute do not, and the gated test is flagged.
#[test]
fn adversary_r4_ignore_reason_controls() {
    let gate = "#[cfg(feature = \"known-failing\")]";
    for ign in [
        "#[ignore = b\"#1\"]",
        "#[ignore = c\"#1\"]",
        "#[ignore = cr\"#1\"]",
        "#[ignore = br\"#1\"]",
        "#[ignore =\n\"#1\"]",
        "#[ignore = \"# 1\"]",
        "#[ignore = \"\\x231\"]",
        "#[cfg_attr(all(), ignore = \"#1\")]",
        "#[r#ignore = \"#1\"]",
    ] {
        let text = format!("#[test]\n{gate}\n{ign}\nfn a() {{}}\n");
        assert_eq!(violations(&text), vec![2], "{ign}");
    }
    let ok = format!("#[test]\n{gate}\n#[ignore = r#\"fails, #12\"#]\nfn a() {{}}\n");
    assert_eq!(violations(&ok), Vec::<usize>::new());
}

/// Controls (pass): `path` exception shapes that must stay refused.
#[test]
fn adversary_r4_path_controls() {
    for bad in [
        "#[cfg_attr(all(), path = \"x.rs\")]\nmod m;\n",
        "#[path = \"x.rs\", path = \"y.txt\"]\nmod m;\n",
        "#[path = \"x.rs\"]\n#[path = \"h.txt\"]\nmod m;\n",
        "#[path = \"x.RS\"]\nmod m;\n",
        "#[path = \"x .rs\"]\nmod m;\n",
        "#[path = \"x\\u{2e}rs.rs\"]\nmod m;\n",
        "#[path = \"\u{430}.rs\"]\nmod m;\n",
        "#[path = c\"x.rs\"]\nmod m;\n",
        "#[path = b\"x.rs\"]\nmod m;\n",
        "#[ path\n= \"h.txt\" ]\nmod m;\n",
    ] {
        assert!(!violations(bad).is_empty(), "{bad:?}");
    }
}

/// #638 r5: every string token of the file is read by its decoded value, in any context (an attribute, a macro argument
/// such as `cfg_select!` or `cfg!`, a plain statement), and a value that holds the feature name, written without its
/// text, is a violation. Rows spell `known-failing` with each escape the lexer accepts.
#[test]
fn an_escaped_spelling_of_the_feature_is_a_violation_in_any_string() {
    for (name, bad) in [
        ("hex escape", "let s = \"known\\x2dfailing\";\n"),
        ("unicode escape", "let s = \"\\u{6b}nown-failing\";\n"),
        (
            "unicode escape with underscores",
            "let s = \"known\\u{0_0_2_d}failing\";\n",
        ),
        (
            "string continuation",
            "let s = \"known-\\\n      failing\";\n",
        ),
        (
            "continuation with CRLF and tabs",
            "let s = \"known-\\\r\n\t \t  failing\";\n",
        ),
        ("byte string", "let s = b\"known\\x2dfailing\";\n"),
        ("c string", "let s = c\"known\\u{2d}failing\";\n"),
        (
            "cfg! macro",
            "let b = cfg!(feature = \"known\\x2dfailing\");\n",
        ),
        (
            "cfg_select! macro",
            "cfg_select! { feature = \"known\\x2dfailing\" => {} _ => {} }\n",
        ),
        (
            "an escaped letter elsewhere in the value",
            "let s = \"\\x6bnown-failing\";\n",
        ),
        (
            "inside a longer string",
            "let s = \"a known\\x2dfailing b\";\n",
        ),
        (
            "an attribute that is no cfg",
            "#[doc = \"known\\x2dfailing\"]\nfn a() {}\n",
        ),
        (
            "inside an accepted-looking gate with a different spelling",
            "#[cfg(feature = \"known\\x2dfailing\")]\nfn a() {}\n",
        ),
    ] {
        assert_eq!(violations(bad), vec![1], "{name}");
    }
    // Controls: a raw string holds its backslashes, so it does not spell the feature; escapes that do not decode to it.
    for (name, ok) in [
        ("a raw string", "let s = r\"known\\x2dfailing\";\n"),
        ("a different escape", "let s = \"known\\x2efailing\";\n"),
        (
            "no hyphen after continuation",
            "let s = \"known\\\n   -x\";\n",
        ),
        ("an escaped quote", "let s = \"known\\\"-failin\";\n"),
        ("an escaped backslash", "let s = \"known\\\\x2dfailing\";\n"),
    ] {
        assert_eq!(violations(ok), Vec::<usize>::new(), "{name}");
    }
}

/// The decoder, row by row (a decoder that skips a class of escape would pass the plain rows above only by luck).
#[test]
fn the_decoder_reads_every_escape() {
    for (lit, want) in [
        ("\"a\\nb\"", "a\nb"),
        ("\"\\r\\t\\0\"", "\r\t\0"),
        ("\"\\\\\\'\\\"\"", "\\'\""),
        ("\"\\x41\"", "A"),
        ("\"\\u{41}\"", "A"),
        ("\"\\u{4_1}\"", "A"),
        ("\"\\u{1_F_6_0_0__}\"", "\u{1F600}"),
        ("\"a\\\n   \t b\"", "ab"),
        ("\"a\\\r\n  b\"", "ab"),
        ("b\"\\x41\"", "A"),
        ("c\"\\u{41}\"", "A"),
        ("r\"\\x41\"", "\\x41"),
        ("r#\"a\"b\"#", "a\"b"),
        ("br##\"\\n\"##", "\\n"),
    ] {
        assert_eq!(decoded_value(lit), want, "{lit}");
    }
}

/// The exact plain literal inside the exact gate is the only exemption; it stays one with other strings around it.
#[test]
fn the_exact_gate_literal_is_the_only_exemption() {
    let ok = "#[cfg(feature = \"known-failing\")]\nfn h() {}\nfn b() { let _ = \"a\\x2db\"; }\n";
    assert_eq!(violations(ok), Vec::<usize>::new());
    // The same literal outside a gate, or in a gate that is not attached properly, is a violation.
    assert_eq!(
        violations("let s = \"known-failing\";\n"),
        vec![1],
        "a plain string"
    );
    assert_eq!(
        violations("#[cfg(feature = \"known-failing\")]\nmod m {}\n"),
        vec![1],
        "a gated mod"
    );
    // A disguised spelling beside a good gate is reported at its own line.
    let both = "#[cfg(feature = \"known-failing\")]\nfn h() {}\nlet s = \"known\\u{2d}failing\";\n";
    assert_eq!(violations(both), vec![3]);
}

/// The scanner's own file is left out of the scan, so no attribute in it may name the feature (the GATE constant and
/// the strings are no attribute); otherwise the exclusion would hide a real gate.
#[test]
fn the_scanners_own_file_holds_no_attribute_naming_the_feature() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(root.join("tests").join(OWN_FILE)).unwrap();
    let toks = lex(&text).unwrap();
    let code: Vec<Tok> = toks
        .iter()
        .copied()
        .filter(|t| t.kind != Kind::Comment)
        .collect();
    let attrs = find_attrs(&code, &text).unwrap();
    assert!(attrs.len() > 40, "found only {} attributes", attrs.len());
    let bad: Vec<usize> = attrs
        .iter()
        .filter(|a| {
            text.get(a.start..a.end)
                .is_some_and(|s| s.contains(FEATURE))
                || toks
                    .iter()
                    .filter(|t| t.kind == Kind::Str && t.start >= a.start && t.end <= a.end)
                    .any(|t| decoded_value(tok_text(&text, t)).contains(FEATURE))
        })
        .map(|a| line_of(&text, a.start))
        .collect();
    assert!(bad.is_empty(), "attributes naming the feature: {bad:?}");
    // The check itself sees a gate: it is not blind.
    let sample = "#[cfg(feature = \"known-failing\")]\nfn a() {}\n";
    let sample_toks = lex(sample).unwrap();
    let found = find_attrs(&sample_toks, sample).unwrap();
    assert!(found.iter().any(|a| {
        sample
            .get(a.start..a.end)
            .is_some_and(|s| s.contains(FEATURE))
    }));
}
