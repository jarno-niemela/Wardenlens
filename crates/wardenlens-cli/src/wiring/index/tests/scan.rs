//! The SEC-10 text scan of `wiring/index.rs`, the sources around it and the rest of the CLI (#509):
//! the pinned forms, the walkers and the per-source rules. The rows that break each clause are in
//! `ticket_509.rs`, `scan_r4.rs` and the `adversary_509_*` files.

use super::*;

// ---- (SEC-10) no bare lock outside the helper and the background callers ----

pub(super) fn wiring_sources(dir: &Path, out: &mut Vec<(String, String)>) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if name != "tests" {
                wiring_sources(&path, out);
            }
        } else if Path::new(&name).extension().is_some_and(|e| e == "rs") && name != "tests.rs" {
            out.push((
                path.display().to_string(),
                fs::read_to_string(&path).unwrap(),
            ));
        }
    }
}

/// True when the `r` at `at` begins a token: nothing identifier-like before it, or only the `b` or
/// `c` of `br"..."` / `cr"..."` that itself begins one.
pub(super) fn token_start(c: &[char], at: usize) -> bool {
    let ident = |ch: char| ch.is_alphanumeric() || ch == '_';
    match at.checked_sub(1).map(|p| c[p]) {
        None => true,
        Some('b' | 'c') => at == 1 || !ident(c[at - 2]),
        Some(p) => !ident(p),
    }
}

/// For a raw string that starts with the `r` at `at` (`r"`, `r#"`, `r##"`, ...): the index just
/// past its closing quote and hashes; `None` when this `r` does not open a raw string (a raw
/// identifier `r#try`, a plain identifier). An unterminated raw string ends at the end of text.
pub(super) fn raw_string_end(c: &[char], at: usize) -> Option<usize> {
    let mut j = at + 1;
    while c.get(j) == Some(&'#') {
        j += 1;
    }
    let hashes = j - at - 1;
    if c.get(j) != Some(&'"') {
        return None;
    }
    j += 1;
    while j < c.len() {
        if c[j] == '"'
            && c[j + 1..]
                .iter()
                .take(hashes)
                .filter(|h| **h == '#')
                .count()
                == hashes
        {
            return Some(j + 1 + hashes);
        }
        j += 1;
    }
    Some(c.len())
}

/// The source without comments (line, and nested block comments) and without any white space.
/// String and character literals are reduced to `""` and `''`, so a `//`, a brace or a banned word
/// inside one is neither a comment nor code.
pub(super) fn code_only(text: &str) -> String {
    let c: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        match (c[i], c.get(i + 1).copied()) {
            ('/', Some('/')) => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
            }
            ('/', Some('*')) => {
                let mut depth = 0_usize;
                while i < c.len() {
                    match (c[i], c.get(i + 1).copied()) {
                        ('/', Some('*')) => {
                            depth += 1;
                            i += 2;
                        }
                        ('*', Some('/')) => {
                            depth -= 1;
                            i += 2;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => i += 1,
                    }
                }
            }
            // A raw string (`r"\"`, `r#"..."#`, `br"..."`): no escapes, ends at `"` and as many `#`
            // as it opened with. Only where `r` starts a token, so `for` or `bar` do not count.
            ('r', Some('"' | '#')) if raw_string_end(&c, i).is_some() && token_start(&c, i) => {
                out.push_str("\"\"");
                i = raw_string_end(&c, i).unwrap_or(c.len());
            }
            ('"', _) => {
                // The contents are dropped (a brace or a banned word in a string is not code).
                out.push_str("\"\"");
                i += 1;
                while i < c.len() && c[i] != '"' {
                    if c[i] == '\\' {
                        i += 1;
                    }
                    i += 1;
                }
                i += 1;
            }
            // A character literal (`'"'`, `'\\''`); a lifetime has no closing quote after one char.
            // An escaped character literal: `'\n'`, `'\''`, `'\"'`, `'\u{1F600}'`.
            ('\'', Some('\\')) => {
                let mut j = i + 3;
                while j < c.len() && c[j] != '\'' {
                    j += 1;
                }
                out.push_str("''");
                i = j + 1;
            }
            ('\'', Some(n)) if n != '\\' && c.get(i + 2) == Some(&'\'') => {
                out.push_str("''");
                i += 3;
            }
            (ch, _) => {
                if !ch.is_whitespace() {
                    out.push(ch);
                }
                i += 1;
            }
        }
    }
    out
}

/// The index just past the `}` that closes the `{` at `open` (code without white space).
pub(super) fn block_end(code: &str, open: usize) -> usize {
    let mut depth = 0_usize;
    for (i, c) in code.bytes().enumerate().skip(open) {
        match c {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
    }
    panic!("unbalanced braces");
}

/// Every item-level `impl` block of `code` as (header, body), by brace matching.
pub(super) fn impl_blocks(code: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    for (at, _) in code.match_indices("impl") {
        // An item starts after a `}`, `;`, `]` or at the top; `-> impl Trait` does not.
        let item = at == 0 || matches!(code.as_bytes()[at - 1], b'}' | b';' | b']');
        let Some(open) = code[at..].find('{').map(|o| o + at) else {
            continue;
        };
        if item {
            out.push((&code[at..open], &code[open..block_end(code, open)]));
        }
    }
    out
}

/// Every `cfg_attr(` attribute of `code` (without white space) that sets a `path` or includes a
/// file: `#[cfg_attr(all(), path = "x.rs")] mod m;` loads a module the walkers never read, though
/// no `#[path` appears.
pub(super) fn cfg_attr_loads_a_file(code: &str) -> bool {
    code.match_indices("cfg_attr(").any(|(at, _)| {
        let mut depth = 0_usize;
        let end = code[at..]
            .bytes()
            .position(|b| {
                match b {
                    b'[' => depth += 1,
                    b']' if depth == 0 => return true,
                    b']' => depth -= 1,
                    _ => {}
                }
                false
            })
            .map_or(code.len(), |e| at + e);
        let attr = &code[at..end];
        attr.contains("path=") || attr.contains("include!")
    })
}

/// The statements of `code` (without white space) that name `wardenlens_api` and a router in the
/// same path: from the crate name to the next `;` or `(`, so a call
/// (`wardenlens_api::router_with_sessions(`), an import with or without a group
/// (`use wardenlens_api::{x, router};`) and a rename (`.. as r;`) each count once. A glob import
/// of the crate and a rename of the crate itself are counted as one each, because they would
/// hide a router builder from the names.
pub(super) fn api_router_uses(code: &str) -> Vec<&str> {
    code.match_indices("wardenlens_api")
        .filter_map(|(at, _)| {
            let end = code[at..].find([';', '(']).map_or(code.len(), |e| at + e);
            let stmt = &code[at..end];
            (stmt.contains("router")
                || stmt.contains("::*")
                || stmt.starts_with("wardenlens_apias"))
            .then_some(stmt)
        })
        .collect()
}

/// What no `wiring/` source may contain, whoever it is (`code` is without white space). `home`
/// is the timed-lock module, which defines `lock_until` and `try_lock`.
pub(super) fn check_banned(path: &str, code: &str, home: bool, index_rs: bool) {
    for needle in [
        "Mutex::lock",
        "::lock(",
        "block_in_place",
        "spawn_blocking::",
        "spawn_blocking as",
        // `include!` pulls another file into this scope, where it is scanned only as a plain file
        // (it would see `cell`'s private fields if it sits in `cell`).
        "include!",
        // The type that reads rows through the background handle's bare lock: `Storage::open`
        // builds it, and an alias of `Storage` would hide that call, not this name.
        "StorageFiles",
        // A macro defined in one module and expanded in another can write a helper that no scan of
        // the expansion site sees; none exists in `wiring/`, so none may be added (#509).
        "macro_rules!",
        // A raw identifier (`r#read`) is a definition the name matches below would not see.
        "r#",
        // A module file chosen by path would put a source outside the scan.
        "#[path",
    ] {
        assert!(
            !code.contains(needle),
            "{path}: `{needle}` is banned in wiring/"
        );
    }
    assert!(
        !cfg_attr_loads_a_file(code),
        "{path}: a `cfg_attr` that sets a `path` or includes a file is banned in wiring/"
    );
    check_test_mods(path, code);
    assert!(
        home || !code.contains("try_lock"),
        "{path}: `try_lock` outside the timed-lock module"
    );
    assert!(
        home || index_rs || !code.contains("lock_until("),
        "{path}: `lock_until(` outside the timed-lock module and the helper"
    );
}

/// `code` without the body of every `impl SegmentIndex for BackgroundIndex` block (the one home
/// of the background lock's callers).
pub(super) fn without_background_impls(code: &str) -> String {
    let mut rest = code.to_owned();
    for (header, body) in impl_blocks(code) {
        if header == "implSegmentIndexforBackgroundIndex" {
            rest = rest.replace(body, "");
        }
    }
    rest
}

/// The methods of an impl `body` (code without white space) at its top level, as (name, text from
/// `fn` to the closing brace), by brace matching: a nested `fn` is part of its method's text,
/// never a method of its own, so it cannot stand in for one.
pub(super) fn top_level_methods(body: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let mut i = 1; // past the impl's `{`
    while i < body.len() {
        if body[i..].starts_with("fn") {
            let name_end = body[i..].find(['(', '<']).map_or(body.len(), |o| o + i);
            let open = body[i..].find('{').map_or(body.len(), |o| o + i);
            let end = block_end(body, open);
            out.push((&body[i + 2..name_end], &body[i..end]));
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

/// The expected source of each pinned method (the pass list, #509). Each is the one form the
/// real file has, compared as `code_only` text, so white space and comments do not matter but
/// every token does. A change to `index.rs` that is meant must change these too, on review.
pub(super) const PIN_FIND: &str =
    "fn find(&self, id: &TokenId) -> Result<Option<TokenRecord>, TokenStoreError> {
        let id = *id;
        self.read_preauth(move |index| index.find_token(&id))
            .await
            .map_err(|e| match e {
                RequestError::Unavailable => TokenStoreError::Unavailable,
                RequestError::Failed => TokenStoreError::Failed,
            })?
            .map_err(|_| TokenStoreError::Failed)
    }";
pub(super) const PIN_FIND_AUTHENTICATED: &str = "fn find_authenticated(
        &self,
        id: &TokenId,
    ) -> Result<Option<TokenRecord>, TokenStoreError> {
        let id = *id;
        self.read(move |index| index.find_token(&id))
            .await
            .map_err(|e| match e {
                RequestError::Unavailable => TokenStoreError::Unavailable,
                RequestError::Failed => TokenStoreError::Failed,
            })?
            .map_err(|_| TokenStoreError::Failed)
    }";
pub(super) const PIN_LIST: &str = "fn list(
        &self,
        camera: &CameraId,
        from: Timestamp,
        to: Timestamp,
        limit: usize,
        cursor: Option<&SegmentCursor>,
    ) -> Result<SegmentPage, SegmentListError> {
        let camera = camera.clone();
        let cursor = cursor.cloned();
        let result = self
            .read(move |index| index.list(&camera, from, to, limit, cursor.as_ref()))
            .await
            .map_err(|e| match e {
                RequestError::Unavailable => SegmentListError::Unavailable,
                RequestError::Failed => SegmentListError::Failed,
            })?;
        result.map_err(|e| match e {
            IndexError::InvalidCursor(_) => SegmentListError::InvalidCursor,
            _ => SegmentListError::Failed,
        })
    }";
pub(super) const PIN_READ: &str = "fn read<R, F>(&self, work: F) -> Result<R, RequestError>
    where
        R: Send + 'static,
        F: FnOnce(&Index) -> R + Send + 'static,
    {
        self.cell.read(Caller::Authenticated, work).await
    }";
pub(super) const PIN_READ_PREAUTH: &str =
    "fn read_preauth<R, F>(&self, work: F) -> Result<R, RequestError>
    where
        R: Send + 'static,
        F: FnOnce(&Index) -> R + Send + 'static,
    {
        self.cell.read(Caller::PreAuth, work).await
    }";
pub(super) const PIN_WRITE: &str = "fn write<R, F>(&self, work: F) -> Result<R, RequestError>
    where
        R: Send + 'static,
        F: FnOnce(&mut Index) -> R + Send + 'static,
    {
        self.cell.write(work).await
    }";
pub(super) const PIN_STRUCT: &str = "#[derive(Clone)]
pub(crate) struct SharedIndex {
    cell: Arc<IndexCell>,
}";
pub(super) const PIN_WITH_TIMING: &str = "fn with_timing(
    index: Index,
    clock: Arc<dyn MonotonicClock>,
    sleeper: Arc<dyn Sleeper>,
) -> (SharedIndex, BackgroundIndex) {
    let cell = Arc::new(IndexCell::new(index, clock, sleeper));
    (
        SharedIndex {
            cell: Arc::clone(&cell),
        },
        BackgroundIndex { cell },
    )
}";
pub(super) const PIN_USE_TOKEN: &str =
    "use wardenlens_core::token_store::{TokenId, TokenRecord, TokenStore, TokenStoreError};";
pub(super) const PIN_USE_STORAGE: &str = "use wardenlens_core::storage::{
    IndexedSegment, SegmentCursor, SegmentId, SegmentIndex, SegmentListError, SegmentLister,
    SegmentPage, StoredSegment, Tier, TierTotals,
};";
/// The cfg attributes `index.rs` has (and the only ones it may have).
pub(super) const PIN_CFGS: [&str; 2] = [
    "#[cfg(test)]modtests;",
    "#[cfg(test)]useself::cell::{LockTimeout,lock_until};",
];
/// Every `impl .. SharedIndex` header of `index.rs`, and of its child `auth.rs`.
pub(super) const INDEX_IMPLS: [&str; 5] = [
    "implstd::fmt::DebugforSharedIndex",
    "implSegmentLookupforSharedIndex",
    "implSegmentListerforSharedIndex",
    "implTokenStoreforSharedIndex",
    "implSharedIndex",
];
pub(super) const AUTH_IMPLS: [&str; 4] = [
    "implSharedIndex",
    "implUserStoreforSharedIndex",
    "implUserAdminforSharedIndex",
    "implSessionStoreforSharedIndex",
];
/// Every `impl .. SharedIndex` header of the child `events.rs` (#315): the event store and lister.
pub(super) const EVENT_IMPLS: [&str; 3] = [
    "implSharedIndex",
    "implEventStoreforSharedIndex",
    "implEventListerforSharedIndex",
];
pub(super) const PIN_USE_CELL: &str =
    "use self::cell::{Caller, IndexCell, MonotonicClock, RealClock, Sleeper, ThreadSleeper};";

/// The pass list for a port impl (#490, #509). `body` (code without white space) must hold exactly
/// the pinned methods, each in its one expected form: `find` on the pre-auth share, the
/// re-validation and the listing on the authenticated one. A swap, a mix, a respelling of a call
/// (`Self::read(self, ..)`, `<Caller>::PreAuth`, a wrapper, an alias, a macro) or any extra item
/// is refused, whatever the spelling, because only the one form passes.
pub(super) fn check_port_methods(path: &str, header: &str, body: &str) {
    let pins: &[(&str, &str)] = if header == "implTokenStoreforSharedIndex" {
        &[
            ("find", PIN_FIND),
            ("find_authenticated", PIN_FIND_AUTHENTICATED),
        ]
    } else {
        &[("list", PIN_LIST)]
    };
    let methods = top_level_methods(body);
    for (name, pin) in pins {
        let mut found = methods.iter().filter(|(n, _)| n == name);
        let (_, text) = found
            .next()
            .unwrap_or_else(|| panic!("{path}: `{header}` has no `{name}`"));
        assert!(
            found.next().is_none(),
            "{path}: `{header}` has `{name}` twice"
        );
        assert_eq!(
            *text,
            code_only(pin),
            "{path}: `{name}` is not its pinned form"
        );
    }
    let mut expected = String::new();
    for (_, pin) in pins {
        expected.push_str("async");
        expected.push_str(&code_only(pin));
    }
    assert_eq!(
        body,
        format!("{{{expected}}}"),
        "{path}: `{header}` holds more than its pinned methods"
    );
    assert!(
        !body.contains("lock_background"),
        "{path}: `{header}` takes the bare lock"
    );
}

/// The trait position of an impl `header` (code without white space): what follows `impl` and its
/// generics (`impl<T>`), up to the `for` or the `<` of the trait's generic arguments. The `for` is
/// glued to the self type here (`TokenStoreforX`), so every cut at a `for` is a candidate path.
pub(super) fn trait_candidates(header: &str) -> Vec<&str> {
    let mut rest = header.strip_prefix("impl").unwrap_or(header);
    if rest.starts_with('<') {
        // Skip the generics by angle matching; the `>` of a `->` does not close one.
        let (mut depth, mut end, mut brace) = (0_usize, rest.len(), 0_usize);
        for (i, b) in rest.bytes().enumerate() {
            match b {
                // A const argument `{ N < 2 }` has angle brackets of its own.
                b'{' => brace += 1,
                b'}' => brace = brace.saturating_sub(1),
                _ if brace > 0 => {}
                b'<' => depth += 1,
                b'>' if !rest[..i].ends_with('-') => {
                    depth -= 1;
                    if depth == 0 {
                        end = i + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        rest = &rest[end..];
    }
    let run = rest
        .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':'))
        .map_or(rest, |e| &rest[..e]);
    let mut out = vec![run];
    out.extend(run.match_indices("for").map(|(i, _)| &run[..i]));
    out
}

/// True when `header` implements a trait whose path ends in `word`, whatever follows it: `for`,
/// generic arguments (`TokenStore<>`), a path (`core::token_store::TokenStore`), generics before
/// it (`impl<T>`). `TokenStoreError` is another name.
pub(super) fn names_port(header: &str, word: &str) -> bool {
    trait_candidates(header)
        .iter()
        .any(|path| path.rsplit("::").next() == Some(word))
}

/// True when the `impl` at `at` of `code` (without white space) is a type, not an item: it
/// follows a `:`, `(`, `,`, `&`, `&mut`, `<`, `=` or `->` (`fn f(x: impl Trait)`, `Vec<impl Trait>`,
/// `-> impl Trait`), where no impl block can start.
pub(super) fn impl_is_a_type(code: &str, at: usize) -> bool {
    let before = &code[..at];
    before.ends_with("->")
        || before.ends_with("&mut")
        || before.ends_with([':', '(', ',', '&', '<', '='])
}

/// Where the header of the `impl` at `at` ends: the `{` of its body, found by matching `<>`, `()`,
/// `[]` and `{}` together. A `{` inside open angle brackets, parentheses or brackets (a const
/// argument `Width<{ 2 - 1 }>`, an array length) is part of the header. `Err` holds the text
/// scanned when the header cannot be parsed: a `;` or the end of the text comes first, or a `}`
/// closes nothing.
pub(super) fn header_end(code: &str, at: usize) -> Result<usize, &str> {
    let bytes = code.as_bytes();
    let (mut angle, mut group, mut brace) = (0_usize, 0_usize, 0_usize);
    for (i, b) in bytes.iter().enumerate().skip(at) {
        match b {
            b'{' if angle == 0 && group == 0 && brace == 0 => return Ok(i),
            b'{' => brace += 1,
            b'}' if brace > 0 => brace -= 1,
            b'}' => return Err(&code[at..=i]),
            _ if brace > 0 => {}
            b'(' | b'[' => group += 1,
            b')' | b']' => group = group.saturating_sub(1),
            b'<' => angle += 1,
            // The `>` of a `->` closes nothing.
            b'>' if !code[..i].ends_with('-') => angle = angle.saturating_sub(1),
            // The `;` of an array type `[u8; N]` is inside a group.
            b';' if group == 0 => return Err(&code[at..=i]),
            _ => {}
        }
    }
    Err(&code[at..])
}

/// Every `impl` item of `code`, as (position, header, position of the `{` that opens its body).
/// A header that cannot be parsed and names a port trait or `SharedIndex` is refused here (fail
/// closed); one that names neither (`fn implement();`) cannot be an impl of either.
pub(super) fn impl_headers(code: &str) -> Vec<(usize, &str, usize)> {
    let mut out = Vec::new();
    for (at, _) in code.match_indices("impl") {
        if impl_is_a_type(code, at) {
            continue;
        }
        match header_end(code, at) {
            Ok(open) => out.push((at, &code[at..open], open)),
            Err(scanned) => assert!(
                !["TokenStore", "SegmentLister", "SharedIndex"]
                    .iter()
                    .any(|n| scanned.contains(n)),
                "an `impl` header that cannot be parsed names a port or `SharedIndex`: {scanned:?}"
            ),
        }
    }
    out
}

/// Every `impl` header of `code` that implements a port trait, as (position, header, body),
/// wherever it sits: after any character, in a nested module, path-qualified, behind an attribute.
pub(super) fn port_impls(code: &str) -> Vec<(usize, &str, &str)> {
    impl_headers(code)
        .into_iter()
        .filter(|(_, header, _)| {
            names_port(header, "TokenStore") || names_port(header, "SegmentLister")
        })
        .map(|(at, header, open)| (at, header, &code[open..block_end(code, open)]))
        .collect()
}

/// Every `impl` header of `code` that names `SharedIndex` at all (any trait, any spelling), as
/// (position, header, body).
pub(super) fn shared_index_impls(code: &str) -> Vec<(usize, &str, &str)> {
    impl_headers(code)
        .into_iter()
        .filter(|(_, header, _)| header.contains("SharedIndex"))
        .map(|(at, header, open)| (at, header, &code[open..block_end(code, open)]))
        .collect()
}

/// Every impl naming `SharedIndex` in `code` is one of `allowed`, once each, at the top level.
pub(super) fn check_shared_index_impls(path: &str, code: &str, allowed: &[&str]) {
    let found = shared_index_impls(code);
    for (_, header, _) in &found {
        assert!(
            allowed.contains(header),
            "{path}: `{header}` is not an allowed impl for `SharedIndex`"
        );
    }
    for header in allowed {
        let n = found.iter().filter(|(_, h, _)| h == header).count();
        assert_eq!(n, 1, "{path}: `{header}` count");
    }
    for (at, header, _) in &found {
        assert!(
            depth_at(code, *at) == 0,
            "{path}: `{header}` is nested (cfg)"
        );
    }
}

/// `before` (code without white space) without a trailing visibility: `pub`, `pub(crate)`,
/// `pub(super)`, `pub(self)` or `pub(in path)`.
pub(super) fn strip_vis(before: &str) -> &str {
    if let Some(open) = before
        .strip_suffix(')')
        .and_then(|b| b.rfind("pub("))
        .filter(|open| !before[open + 4..].contains('('))
    {
        return &before[..open];
    }
    before.strip_suffix("pub").unwrap_or(before)
}

/// True when the attributes right before the end of `before` include `#[cfg(test)]` (any others,
/// such as `#[expect(..)]`, may sit between it and the item).
pub(super) fn gated_by_cfg_test(mut before: &str) -> bool {
    while before.ends_with(']') {
        let (mut depth, mut start) = (0_usize, None);
        for (i, b) in before.bytes().enumerate().rev() {
            match b {
                b']' => depth += 1,
                b'[' => {
                    depth -= 1;
                    if depth == 0 {
                        start = i.checked_sub(1).filter(|p| before.as_bytes()[*p] == b'#');
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(start) = start else { return false };
        if &before[start..] == "#[cfg(test)]" {
            return true;
        }
        before = &before[..start];
    }
    false
}

/// Every test module is test-only: `mod tests;`, an inline `mod tests {` and `mod r#tests` all
/// need `#[cfg(test)]` on them. The walkers skip the file or directory such a module loads, so an
/// ungated one is production code nobody scans (the children of an inline one included).
pub(super) fn check_test_mods(path: &str, code: &str) {
    for needle in ["modtests;", "modtests{", "modr#tests"] {
        for (at, _) in code.match_indices(needle) {
            let before = strip_vis(&code[..at]);
            assert!(
                gated_by_cfg_test(before),
                "{path}: `{needle}` without `#[cfg(test)]` (the scan skips what it loads)"
            );
        }
    }
}

/// The rules for a CLI source (`code` is [`code_only`] of it; `wiring/` sources have their own,
/// which include these bans): it may not implement anything for `SharedIndex` or a port trait
/// (whatever its path, generics or `where` clause), rename a port trait or the handle, define a
/// macro or a raw identifier, choose a module file by path, or hide an ungated test module.
pub(super) fn check_cli_source(path: &str, code: &str) {
    assert!(
        shared_index_impls(code).is_empty() && port_impls(code).is_empty(),
        "{path}: an impl for `SharedIndex` or a port outside wiring/"
    );
    for needle in ["SharedIndexas", "TokenStoreas", "SegmentListeras"] {
        assert!(!code.contains(needle), "{path}: `{needle}`");
    }
    for needle in ["macro_rules!", "r#", "#[path", "include!"] {
        assert!(
            !code.contains(needle),
            "{path}: `{needle}` is banned in the CLI"
        );
    }
    assert!(
        !cfg_attr_loads_a_file(code),
        "{path}: a `cfg_attr` that sets a `path` or includes a file is banned in the CLI"
    );
    check_no_router(path, code);
    check_test_mods(path, code);
}

/// Only `wiring/mod.rs` builds a router (`check_router_store` pins its two calls): any other
/// source naming a `wardenlens_api` router builder (a call, an import, a group import, a rename of
/// the crate or a glob) could hand the API its own token store.
pub(super) fn check_no_router(path: &str, code: &str) {
    let uses = api_router_uses(code);
    assert!(
        uses.is_empty(),
        "{path}: a `wardenlens_api` router builder outside wiring/mod.rs: {uses:?}"
    );
}

/// Every source of the CLI outside `src/wiring` (the top-level directory only: a nested module
/// that happens to be called `wiring` is scanned), test modules aside (every `mod tests` is gated
/// by [`check_test_mods`], so what it loads is test code).
pub(super) fn cli_sources(root: &Path, out: &mut Vec<(String, String)>) {
    walk_cli(root, &root.join("wiring"), out);
}

fn walk_cli(dir: &Path, skip: &Path, out: &mut Vec<(String, String)>) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if name != "tests" && path != skip {
                walk_cli(&path, skip, out);
            }
        } else if Path::new(&name).extension().is_some_and(|e| e == "rs") && name != "tests.rs" {
            out.push((
                path.display().to_string(),
                fs::read_to_string(&path).unwrap(),
            ));
        }
    }
}

/// The brace depth at byte `at` of `code`.
pub(super) fn depth_at(code: &str, at: usize) -> i64 {
    code[..at].bytes().fold(0_i64, |d, b| {
        d + i64::from(b == b'{') - i64::from(b == b'}')
    })
}

/// The start of every definition `fn NAME` followed by `<` or `(` (`code` without white space).
pub(super) fn fn_defs<'a>(code: &'a str, name: &str) -> Vec<&'a str> {
    let key = format!("fn{name}");
    code.match_indices(&key)
        .filter(|(at, _)| code[at + key.len()..].starts_with(['<', '(']))
        .filter_map(|(at, _)| {
            let open = code[at..].find('{')? + at;
            Some(&code[at..block_end(code, open)])
        })
        .collect()
}

/// The structure of `index.rs` that decides which permit share a request takes, as pass lists
/// (#509). Threat model: the scan guards against ACCIDENTAL regressions of the #420 kind (a
/// lookup moved onto the wrong share) and against a single-file edit a reviewer could miss. It is
/// text, not a type check: it covers what follows, and nothing else.
///
/// Covered (each is refused by a named row in `ticket_509.rs`, `scan_r4.rs` or an
/// `adversary_509_*` file):
///
/// - in `index.rs`: each port method, the three inherent helpers (`read`, `read_preauth`,
///   `write`), the whole inherent `impl SharedIndex`, `with_timing`, `struct SharedIndex` and the
///   `use` lines that import the port traits are pinned to their exact `code_only` text; every
///   `impl .. SharedIndex` (whatever the trait is called) is in the allowed set, once each, at the
///   top level; `type` aliases and inline modules (with or without a visibility) are refused;
///   `Caller` is named 3 times; the only `cfg` are the two the file has today;
/// - in every `wiring/` source, `index.rs` and `cell.rs` included: `macro_rules!`, `r#`, `#[path`,
///   `include!` and a `cfg_attr` that sets a `path` or includes a file are refused; no port impl
///   and no impl naming `SharedIndex` outside `index.rs` (`auth.rs` and `events.rs` have their allowed sets); the `as`
///   renames of the port traits and the handle; no `wardenlens_api` router builder outside
///   `wiring/mod.rs`; `Caller` and `IndexCell` are refused outside `index.rs`/`cell.rs`; and in
///   `wiring/mod.rs` the token store handed to the router is pinned (`check_router_store`), the
///   two router calls being the whole count of router uses (an import or rename adds one);
/// - impl headers are cut at the `{` that opens the body, matching `<>`, `()`, `[]` and `{}`
///   together (a braced const argument is part of the header); a header that cannot be parsed and
///   names a port or `SharedIndex` is refused; `impl Trait` after `:`, `(`, `,`, `&`, `<`, `=` or
///   `->` is a type;
/// - in every other CLI source (`src/` but `src/wiring`, found by path): the same bans, and
///   `include!` / `cfg_attr(.. path ..)` crate-wide;
/// - every test module (`mod tests;`, `mod tests {`, `mod r#tests`) in a CLI source carries
///   `#[cfg(test)]`, which is why the walkers may skip the files and directories they load;
/// - the behaviour: `a_router_built_by_build_router_takes_the_pre_auth_share_for_token_lookups`
///   floods the router `build_router` builds, for both `Sessions` variants, so a wrapper handed to
///   the router that picks the wrong share fails whatever its spelling.
///
/// Out of scope, stated: a macro from another crate; a build script or proc macro; a share change
/// made inside `wardenlens_api` itself (a wrapper from another crate passed to the router is
/// caught by `check_router_store` and the behavioural test above); an attribute that loads a
/// module file and is spelled through another macro (`#[path`, `include!` and `cfg_attr` with a
/// `path` are refused in the text); the share `auth.rs`'s own helpers pick (behavioural tests;
/// `auth.rs` may contain no `cfg`); `cfg(test)`-only code in other crates; anything the compiler
/// rejects.
pub(super) fn check_ports(path: &str, code: &str) {
    assert!(
        PIN_CFGS.iter().all(|c| code.matches(c).count() == 1) && code.matches("cfg").count() == 2,
        "{path}: a `cfg` other than the two `index.rs` has"
    );
    check_shared_index_impls(path, code, &INDEX_IMPLS);
    check_structure(path, code);
    check_use_lines(path, code);
    let ports = port_impls(code);
    for (at, header, _) in &ports {
        assert!(
            !code[..*at].ends_with([']', ')']),
            "{path}: `{header}` is behind an attribute (cfg)"
        );
    }
    for (name, header) in [
        ("TokenStore", "implTokenStoreforSharedIndex"),
        ("SegmentLister", "implSegmentListerforSharedIndex"),
    ] {
        let named: Vec<_> = ports.iter().filter(|(_, h, _)| h.contains(name)).collect();
        assert!(
            named.iter().all(|(_, h, _)| *h == header),
            "{path}: a `{name}` impl other than `{header}`"
        );
        assert_eq!(named.len(), 1, "{path}: `{header}` count");
    }
    for (header, body) in ports.iter().map(|(_, h, b)| (h, b)) {
        check_port_methods(path, header, body);
    }
    assert_eq!(
        code.matches("Caller").count(),
        3,
        "{path}: `Caller` is named only by its import and the two helpers"
    );
    for (name, pin) in [("read", PIN_READ), ("read_preauth", PIN_READ_PREAUTH)] {
        let defs = fn_defs(code, name);
        assert_eq!(defs.len(), 1, "{path}: `{name}` is defined once");
        assert_eq!(
            defs[0],
            code_only(pin),
            "{path}: `{name}` is not its pinned form"
        );
    }
}

/// `struct SharedIndex`, the inherent impl and `with_timing` as pinned; no `type` alias at the top
/// level and no inline module.
pub(super) fn check_structure(path: &str, code: &str) {
    let pin_struct = code_only(PIN_STRUCT);
    assert_eq!(
        code.matches("structSharedIndex").count(),
        1,
        "{path}: `struct SharedIndex` count"
    );
    assert_eq!(
        code.matches(pin_struct.as_str()).count(),
        1,
        "{path}: `struct SharedIndex` is not its pinned form"
    );
    let inherent: Vec<_> = shared_index_impls(code)
        .into_iter()
        .filter(|(_, h, _)| *h == "implSharedIndex")
        .collect();
    let mut expected = String::from("{");
    for pin in [PIN_READ, PIN_READ_PREAUTH, PIN_WRITE] {
        expected.push_str("pub(crate)async");
        expected.push_str(&code_only(pin));
    }
    expected.push('}');
    assert_eq!(
        inherent.first().map(|(_, _, b)| *b),
        Some(expected.as_str()),
        "{path}: `impl SharedIndex` is not its pinned form"
    );
    let with_timing = fn_defs(code, "with_timing");
    assert_eq!(
        with_timing.first().copied(),
        Some(code_only(PIN_WITH_TIMING).as_str()),
        "{path}: `with_timing` is not its pinned form"
    );
    assert_eq!(with_timing.len(), 1, "{path}: `with_timing` count");
    for (at, _) in code.match_indices("type") {
        let before = strip_vis(&code[..at]);
        let item = before.is_empty() || before.ends_with([';', '}', ']']);
        let named = code[at + 4..].starts_with(|c: char| c.is_alphabetic() || c == '_');
        assert!(
            !(item && named && depth_at(code, at) == 0),
            "{path}: a `type` alias"
        );
    }
    for (at, _) in code.match_indices("mod") {
        let before = strip_vis(&code[..at]);
        let item = before.is_empty() || before.ends_with([';', '{', '}', ']']);
        let rest = &code[at + 3..];
        if item && rest.starts_with(|c: char| c.is_alphabetic() || c == '_') {
            let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '_'));
            assert!(
                end.is_some_and(|e| rest[e..].starts_with(';')),
                "{path}: an inline module"
            );
        }
    }
}

/// Every `use` that names a port trait is one of the two pinned lines (no `as`, no other path).
pub(super) fn check_use_lines(path: &str, code: &str) {
    let pins = [code_only(PIN_USE_TOKEN), code_only(PIN_USE_STORAGE)];
    assert!(
        !code.contains("TokenStoreas") && !code.contains("SegmentListeras"),
        "{path}: a port trait renamed with `as`"
    );
    assert!(
        !code.contains("SharedIndexas") && !code.contains("IndexCellas"),
        "{path}: `SharedIndex` or `IndexCell` renamed with `as`"
    );
    for pin in &pins {
        assert_eq!(
            code.matches(pin.as_str()).count(),
            1,
            "{path}: `{pin}` count"
        );
    }
    assert_eq!(
        code.matches(code_only(PIN_USE_CELL).as_str()).count(),
        1,
        "{path}: the `cell` import"
    );
    for (at, _) in code.match_indices("use") {
        let item = at == 0
            || code[..at].ends_with([';', '{', '}', ']', ')'])
            || code[..at].ends_with("pub");
        let stmt = code[at..].find(';').map_or(code.len(), |e| e + at + 1);
        let stmt = &code[at..stmt];
        let names = stmt.contains("TokenStore") || stmt.contains("SegmentLister");
        assert!(
            !(item && names) || pins.iter().any(|p| p == stmt),
            "{path}: a `use` of a port trait other than the pinned lines"
        );
    }
}

/// The rules for `wiring/index.rs`: the mutex is private to `cell`, so what is left to check is
/// that nothing here names it, and that the port impls use the helper wherever they sit.
pub(super) fn check_index_source(path: &str, text: &str) {
    assert!(text.is_ascii(), "{path}: the source is not ASCII");
    let code = code_only(text);
    check_banned(path, &code, false, false);
    check_no_router(path, &code);
    assert_eq!(
        without_background_impls(&code)
            .matches("lock_background")
            .count(),
        0,
        "{path}: `lock_background` outside `impl SegmentIndex for BackgroundIndex`"
    );
    for needle in [".lock()", "spawn_blocking", "lock_until(", "Mutex<Index>"] {
        assert!(
            !code.contains(needle),
            "{path}: `{needle}` belongs in cell.rs"
        );
    }
    let blocks = impl_blocks(&code);
    assert_eq!(
        blocks
            .iter()
            .filter(|(h, _)| *h == "implSegmentIndexforBackgroundIndex")
            .count(),
        1,
        "{path}: the background impl"
    );
    // The request-path handle is not a `SegmentIndex` (the compile-time test pins it too).
    assert!(
        !code.contains("SegmentIndexforSharedIndex"),
        "{path}: `SharedIndex` implements `SegmentIndex`"
    );
    check_ports(path, &code);
}

/// The rules for `wiring/index/cell.rs`, the one home of the mutex: no child modules (a child
/// could read its private fields), and each of the lock, the `try_lock` of the timed wait and the
/// blocking closure exactly once, at its sanctioned site.
pub(super) fn check_cell_source(path: &str, text: &str) {
    let code = code_only(text);
    check_banned(path, &code, true, true);
    assert!(
        port_impls(&code).is_empty(),
        "{path}: a port impl (`TokenStore`, `SegmentLister`) outside wiring/index.rs"
    );
    check_shared_index_impls_elsewhere(path, &code);
    check_no_router(path, &code);
    for needle in ["TokenStoreas", "SegmentListeras", "SharedIndexas"] {
        assert!(!code.contains(needle), "{path}: `{needle}` in cell.rs");
    }
    for (at, _) in code.match_indices("mod") {
        let item = at == 0
            || code[..at].ends_with([';', '{', '}', ']', ')'])
            || code[..at].ends_with("pub");
        let named = code[at + 3..].starts_with(|c: char| c.is_alphabetic() || c == '_');
        assert!(!(item && named), "{path}: cell declares a module");
    }
    let inside = |needle: &str, home: &str| {
        assert_eq!(code.matches(needle).count(), 1, "{path}: `{needle}` count");
        let at = code.find(needle).unwrap();
        let start = code.find(home).unwrap_or_else(|| panic!("{path}: {home}"));
        let open = start + code[start..].find('{').unwrap();
        assert!(
            (open..block_end(&code, open)).contains(&at),
            "{path}: `{needle}` is not inside `{home}`"
        );
    };
    inside(".lock(", "fnlock_background(");
    inside("try_lock", "fnlock_until<");
    inside("spawn_blocking", "asyncfnrun<");
    inside("lock_until(", "fnlocked<");
    inside(".with_busy_timeout(", "fnlocked<");
    assert_eq!(code.matches("fnlock_background(").count(), 1, "{path}");
    // Only the definition names it: no other fn of the cell may call the bare lock.
    assert!(
        !code.contains(".lock_background") && !code.contains("::lock_background"),
        "{path}: a call of `lock_background` inside the cell"
    );
}

/// True when `code` (without white space) has a statement other than a `use` that ends with the
/// type name `Storage` (a `type Opener = ...Storage;` alias).
pub(super) fn storage_type_alias(code: &str) -> bool {
    code.match_indices("Storage;").any(|(at, _)| {
        let word_start =
            at == 0 || !code[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_');
        let stmt = code[..at].rfind([';', '{', '}']).map_or(0, |i| i + 1);
        let head = &code[stmt..at];
        word_start && !head.starts_with("use") && !head.starts_with("pubuse")
    })
}

/// Whether `path` is `wiring/index/<name>`: a whole path component each, so `sub_index/events.rs`
/// and `awiring/index/events.rs` are not (#601; `ends_with("index/events.rs")` accepted both). The
/// real walk gives absolute paths; the tests of the scan also give the relative one.
pub(super) fn is_wiring_index_file(path: &str, name: &str) -> bool {
    let tail = format!("wiring/index/{name}");
    path == tail || path.ends_with(&format!("/{tail}"))
}

/// `auth.rs` implements the auth ports for `SharedIndex` and `events.rs` the event ports (each its
/// allowed set); no other source implements anything for it.
pub(super) fn check_shared_index_impls_elsewhere(path: &str, code: &str) {
    if is_wiring_index_file(path, "auth.rs") {
        check_shared_index_impls(path, code, &AUTH_IMPLS);
    } else if is_wiring_index_file(path, "events.rs") {
        check_shared_index_impls(path, code, &EVENT_IMPLS);
    } else {
        assert!(
            shared_index_impls(code).is_empty(),
            "{path}: an impl for `SharedIndex` outside index.rs, auth.rs and events.rs"
        );
    }
}

/// `build_router` hands the router the `SharedIndex` itself as its token store, in the one line it
/// builds it, and builds no router elsewhere: a wrapper that re-validates every lookup would give
/// the pre-auth lookups the authenticated share (#420). The behavioural test is the backstop.
pub(super) fn check_router_store(path: &str, code: &str) {
    let defs = fn_defs(code, "build_router");
    assert_eq!(defs.len(), 1, "{path}: `build_router` is defined once");
    let def = defs[0];
    assert!(
        def.contains("index:&SharedIndex,directory:&Directory,"),
        "{path}: `build_router` does not take the `SharedIndex`"
    );
    assert_eq!(
        def.matches("let(store,recordings)=(Arc::new(index.clone()),index.clone());")
            .count(),
        1,
        "{path}: the token store line of `build_router` is not its pinned form"
    );
    assert_eq!(
        (
            def.matches("store").count(),
            def.matches("Arc::clone(&store)").count()
        ),
        (3, 2),
        "{path}: `store` is used only by the pinned line and the two routers"
    );
    for needle in ["router_with_sessions(", "router_with_sessions_unavailable("] {
        assert_eq!(code.matches(needle).count(), 1, "{path}: `{needle}` count");
    }
    // The two calls, and nothing else: an import, a group import or a rename counts too.
    assert_eq!(
        api_router_uses(code).len(),
        2,
        "{path}: a router built outside `build_router`"
    );
}

/// The rules for every other wiring source (`code` is [`code_only`] of it).
pub(super) fn check_other_source(path: &str, code: &str) {
    assert!(
        !code.contains("lock_background"),
        "{path} calls the background lock"
    );
    check_banned(path, code, false, false);
    assert!(
        port_impls(code).is_empty(),
        "{path}: a port impl (`TokenStore`, `SegmentLister`) outside wiring/index.rs"
    );
    check_shared_index_impls_elsewhere(path, code);
    if !path.ends_with("wiring/mod.rs") {
        check_no_router(path, code);
    }
    for needle in [
        "Caller",
        "IndexCell",
        "TokenStoreas",
        "SegmentListeras",
        "SharedIndexas",
    ] {
        assert!(
            !code.contains(needle),
            "{path}: `{needle}` outside index.rs and cell.rs"
        );
    }
    assert!(
        !(is_wiring_index_file(path, "auth.rs") || is_wiring_index_file(path, "events.rs"))
            || !code.contains("cfg"),
        "{path}: `cfg` in auth.rs or events.rs (their helpers pick the share)"
    );
    // `Storage::open` and `open_with` build a `StorageFiles` that reads rows through the
    // background handle's bare lock; the service uses `open_on`, which requires a lookup.
    // These are `test-support`-only in `wardenlens-storage`, so the type system keeps them out of a
    // production build; the text scan is the backstop, including the spellings that hide the call.
    for needle in [
        "Storage::open(",
        "Storage::open_with(",
        "::open::<",
        "::open_with::<",
        "Storageas",
    ] {
        assert!(
            !code.contains(needle),
            "{path}: `{needle}`: a request-path `StorageFiles` without a lookup"
        );
    }
    assert!(!storage_type_alias(code), "{path}: an alias of `Storage`");
    // The background handle is named only where it is built and handed to the recorders and the
    // storage loop (`wiring/mod.rs`).
    assert!(
        path.ends_with("wiring/mod.rs") || !code.contains("BackgroundIndex"),
        "{path} names `BackgroundIndex`"
    );
}

#[test]
pub(super) fn no_source_outside_wiring_implements_for_the_shared_index() {
    let mut files = Vec::new();
    cli_sources(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    assert!(files.len() > 10, "the scan found the sources");
    for (path, text) in &files {
        check_cli_source(path, &code_only(text));
    }
}

#[test]
pub(super) fn a_bare_lock_on_the_shared_index_appears_only_in_the_sanctioned_places() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/wiring");
    let mut files = Vec::new();
    wiring_sources(&root, &mut files);
    assert!(files.len() > 5, "the scan found the sources");
    let (mut seen_index, mut seen_cell) = (false, false);
    for (path, text) in &files {
        let code = code_only(text);
        if path.ends_with("wiring/index.rs") {
            seen_index = true;
            check_index_source(path, text);
        } else if path.ends_with("wiring/index/cell.rs") {
            seen_cell = true;
            check_cell_source(path, text);
        } else {
            check_other_source(path, &code);
            if path.ends_with("wiring/mod.rs") {
                check_router_store(path, &code);
            }
        }
        // The mutex type is named only where it lives.
        if !path.ends_with("wiring/index/cell.rs") {
            assert!(
                !code.contains("Mutex<Index>"),
                "{path}: `Mutex<Index>` outside cell.rs"
            );
        }
    }
    assert!(seen_cell);
    assert!(seen_index);
}
