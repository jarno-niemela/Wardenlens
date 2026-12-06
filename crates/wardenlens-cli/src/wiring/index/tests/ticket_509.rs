//! #509: the per-method SEC-10 scan of the port impls in `wiring/index.rs`. Each row is a variant
//! of the real source that breaks exactly one clause of the scan, with the message the scan must
//! panic with, so a variant refused for another reason does not count.

use super::*;

fn current() -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/wiring/index.rs")).unwrap()
}

/// The panic message of `check_index_source` on `text`, or `None` when it accepts it.
pub(super) fn refusal(text: &str) -> Option<String> {
    let text = text.to_owned();
    let err =
        std::panic::catch_unwind(move || check_index_source("wiring/index.rs", &text)).err()?;
    Some(
        err.downcast_ref::<String>()
            .cloned()
            .or_else(|| err.downcast_ref::<&str>().map(|s| (*s).to_owned()))
            .unwrap_or_default(),
    )
}

const PRE: &str = "self.read_preauth(move |index| index.find_token(&id))";
const AUTH: &str = "self.read(move |index| index.find_token(&id))";
const LIST_ANCHOR: &str = "let camera = camera.clone();";
const LIST_CALL: &str = ".read(move |index| index.list(&camera, from, to, limit, cursor.as_ref()))";
const FIND_AUTH_FN: &str = "    async fn find_authenticated(";

#[test]
fn the_real_source_passes() {
    assert_eq!(refusal(&current()), None);
}

/// Every (label, variant, message) row differs from the real source and is refused with the message.
pub(super) fn assert_refused(src: &str, rows: &[(&str, String, &str)]) {
    let mut wrong = Vec::new();
    for (label, variant, message) in rows {
        let got = refusal(variant);
        if variant == src || !got.as_deref().is_some_and(|m| m.contains(message)) {
            wrong.push(format!(
                "{label}: expected a refusal containing {message:?}, got {:?}",
                got.map(|g| g.chars().take(160).collect::<String>())
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn the_find_clauses_each_refuse_their_variant() {
    let src = current();
    let rows = vec![
        (
            "find: no pre-auth call",
            src.replacen(PRE, "std::future::ready(Ok(None::<TokenRecord>))", 1),
            "`find` is not its pinned form",
        ),
        (
            "find: .read( beside it",
            src.replacen(PRE, &format!("{{ let _ = self.read(|_| 0); {PRE} }}"), 1),
            "`find` is not its pinned form",
        ),
        (
            "find: cell.",
            src.replacen(PRE, &format!("{{ let _ = self.cell.len(); {PRE} }}"), 1),
            "`find` is not its pinned form",
        ),
        (
            "find: Caller::",
            src.replacen(PRE, &format!("{{ let _ = Caller::PreAuth; {PRE} }}"), 1),
            "`find` is not its pinned form",
        ),
        (
            "find: nested fn",
            src.replacen(PRE, &format!("{{ fn g() {{}} {PRE} }}"), 1),
            "`find` is not its pinned form",
        ),
    ];
    assert_refused(&src, &rows);
}

#[test]
fn the_find_authenticated_clauses_each_refuse_their_variant() {
    let src = current();
    assert_eq!(src.matches(FIND_AUTH_FN).count(), 1);
    let rows = vec![
        (
            "find_authenticated: no .read(",
            src.replacen(AUTH, "std::future::ready(Ok(None::<TokenRecord>))", 1),
            "`find_authenticated` is not its pinned form",
        ),
        (
            "find_authenticated: .read_preauth(",
            src.replacen(AUTH, &format!("{{ let _ = {PRE}; {AUTH} }}"), 1),
            "`find_authenticated` is not its pinned form",
        ),
        (
            "find_authenticated: Caller::PreAuth",
            src.replacen(AUTH, &format!("{{ let _ = Caller::PreAuth; {AUTH} }}"), 1),
            "`find_authenticated` is not its pinned form",
        ),
        (
            "find_authenticated: cell.",
            src.replacen(AUTH, &format!("{{ let _ = self.cell.len(); {AUTH} }}"), 1),
            "`find_authenticated` is not its pinned form",
        ),
        (
            "find_authenticated: nested fn",
            src.replacen(AUTH, &format!("{{ fn g() {{}} {AUTH} }}"), 1),
            "`find_authenticated` is not its pinned form",
        ),
        (
            "token impl: macro_rules!",
            src.replacen(
                FIND_AUTH_FN,
                &format!("    macro_rules! m {{ () => {{}}; }}\n{FIND_AUTH_FN}"),
                1,
            ),
            "`macro_rules!` is banned",
        ),
    ];
    assert_refused(&src, &rows);
}

#[test]
fn the_lister_clauses_each_refuse_their_variant() {
    let src = current();
    assert_eq!(src.matches(LIST_ANCHOR).count(), 1);
    assert_eq!(src.matches(LIST_CALL).count(), 1);
    let rows = vec![
        (
            "lister: no .read(",
            src.replacen(LIST_CALL, ".len()", 1),
            "`list` is not its pinned form",
        ),
        (
            "lister: only cell.read(Caller::PreAuth",
            src.replacen(
                LIST_CALL,
                ".cell.read(Caller::PreAuth, move |index| index.list(&camera, from, to, limit, cursor.as_ref()))",
                1,
            ),
            "`list` is not its pinned form",
        ),
        (
            "lister: .read_preauth(",
            src.replacen(LIST_ANCHOR, &format!("{LIST_ANCHOR} let _ = {PRE};"), 1),
            "`list` is not its pinned form",
        ),
        (
            "lister: Caller::",
            src.replacen(LIST_ANCHOR, &format!("{LIST_ANCHOR} let _ = Caller::PreAuth;"), 1),
            "`list` is not its pinned form",
        ),
        (
            "lister: nested fn",
            src.replacen(LIST_ANCHOR, &format!("{LIST_ANCHOR} fn g() {{}}"), 1),
            "`list` is not its pinned form",
        ),
        (
            "lister: macro_rules!",
            src.replacen(
                LIST_ANCHOR,
                &format!("{LIST_ANCHOR} macro_rules! m {{ () => {{}}; }}"),
                1,
            ),
            "`macro_rules!` is banned",
        ),
    ];
    assert_refused(&src, &rows);
}

/// A method is the one at the top level of the impl: a nested `fn` named like it does not stand
/// in for it (a nested `fn find` hiding a swap is in `adversary_490_r3`), and the scan refuses a
/// method that is missing or appears twice.
#[test]
fn a_method_is_found_by_its_braces_not_by_its_name() {
    let src = current();
    // `find` renamed away: the scan reports it missing instead of finding a nested one.
    let gone = src.replacen("async fn find(", "async fn find_x(", 1);
    let got = refusal(&gone);
    assert!(
        got.as_deref().is_some_and(|m| m.contains("has no `find`")),
        "{got:?}"
    );
    let twice = src.replacen(
        FIND_AUTH_FN,
        &format!(
            "    async fn find_authenticated(&self, id: &TokenId) -> u8 {{ 0 }}\n{FIND_AUTH_FN}"
        ),
        1,
    );
    let got = refusal(&twice);
    assert!(
        got.as_deref()
            .is_some_and(|m| m.contains("`find_authenticated` twice")),
        "{got:?}"
    );
}

const PORT_IMPL: &str = "impl TokenStore for SharedIndex {";
const READ_DEF: &str = "pub(crate) async fn read<R, F>(";

/// The pass-list rules around the port impls: where they may sit, what may stand beside them.
#[test]
fn the_port_impls_are_found_anywhere_and_refused_with_cfg_or_beside_a_second() {
    let src = current();
    let real = {
        let start = src.find(PORT_IMPL).unwrap();
        src[start..start + src[start..].find("\n}\n").unwrap() + 2].to_owned()
    };
    let rows: Vec<(&str, String, &str)> = vec![
        (
            "a cfg attribute on the impl",
            src.replacen(PORT_IMPL, &format!("#[cfg(not(test))]\n{PORT_IMPL}"), 1),
            "a `cfg` other than the two",
        ),
        (
            "a cfg_attr on the impl",
            src.replacen(
                PORT_IMPL,
                &format!("#[cfg_attr(test, allow(unused))]\n{PORT_IMPL}"),
                1,
            ),
            "a `cfg` other than the two",
        ),
        (
            "the impl inside a module",
            src.replacen(&real, &format!("mod m {{\nuse super::*;\n{real}\n}}"), 1),
            "is nested (cfg)",
        ),
        (
            "a second impl of the same port",
            format!(
                "{src}\n{}",
                real.replacen(PORT_IMPL, "impl TokenStore for SharedIndex {", 1)
            ),
            "count",
        ),
        (
            "a path-qualified header",
            src.replacen(PORT_IMPL, "impl self::TokenStore for SharedIndex {", 1),
            "is not an allowed impl for `SharedIndex`",
        ),
        (
            "a header after `unsafe`",
            format!("{src}\nunsafe impl TokenStore for Other {{}}"),
            "a `TokenStore` impl other than",
        ),
    ];
    assert_refused(&src, &rows);
}

/// The helpers the port methods call, and what may stand in the file beside them.
#[test]
fn the_helpers_and_the_rest_of_the_file_are_pinned() {
    let src = current();
    let rows: Vec<(&str, String, &str)> = vec![
        (
            "a renamed import of Caller",
            src.replacen(
                "use self::cell::{Caller, IndexCell,",
                "use self::cell::{Caller as Who, IndexCell,",
                1,
            ),
            "the `cell` import",
        ),
        (
            "a second definition of the pre-auth helper",
            format!(
                "{src}\nstruct W;\nimpl W {{ pub(crate) async fn read_preauth<R, F>(&self, work: F) -> Result<R, RequestError> {{ todo!() }} }}"
            ),
            "`read_preauth` is defined once",
        ),
        (
            "a second definition of the read helper",
            format!("{src}\nstruct W;\nimpl W {{ {READ_DEF}&self) {{}} }}"),
            "`read` is defined once",
        ),
        (
            "the read helper on the pre-auth share",
            src.replacen(
                "self.cell.read(Caller::Authenticated, work)",
                "self.cell.read(Caller::PreAuth, work)",
                1,
            ),
            "`impl SharedIndex` is not its pinned form",
        ),
        (
            "an extra mention of Caller",
            format!("{src}\nconst _: fn() = || {{ let _ = Caller::PreAuth; }};"),
            "`Caller` is named only by",
        ),
        (
            "a module-level macro",
            format!("{src}\nmacro_rules! m {{ () => {{}}; }}"),
            "`macro_rules!` is banned",
        ),
        (
            "a cfg! call",
            format!("{src}\nconst C: bool = cfg!(test);"),
            "a `cfg` other than the two",
        ),
        (
            "a macro call inside a port method",
            src.replacen("let id = *id;", "let id = *id; let _ = line!();", 1),
            "is not its pinned form",
        ),
        (
            "an extra method in the impl",
            src.replacen(
                "    async fn find_authenticated(",
                "    async fn extra(&self) {}\n\n    async fn find_authenticated(",
                1,
            ),
            "holds more than its pinned methods",
        ),
        (
            "a non-ASCII source",
            format!("{src}\n// caf\u{e9}\n"),
            "not ASCII",
        ),
    ];
    assert_refused(&src, &rows);
}

/// Only `wiring/index.rs` may implement a port for the shared index: another wiring source that
/// does is refused, whatever the header looks like.
#[test]
fn a_port_impl_in_another_wiring_source_is_refused() {
    for header in [
        "impl TokenStore for SharedIndex { }",
        "impl crate::wiring::TokenStore for super::SharedIndex { }",
        "impl SegmentLister for Alias { }",
        "mod m { impl TokenStore for Alias { } }",
    ] {
        let code = code_only(header);
        let err = std::panic::catch_unwind(move || check_other_source("wiring/x.rs", &code))
            .err()
            .and_then(|e| e.downcast_ref::<String>().cloned())
            .unwrap_or_default();
        assert!(err.contains("a port impl"), "{header}: {err:?}");
    }
}

const CELL_USE: &str = "use self::cell::{Caller, IndexCell,";
const INHERENT: &str = "impl SharedIndex {\n";
const READ_PRE: &str = "pub(crate) async fn read_preauth<R, F>(&self, work: F) -> Result<R, RequestError>\n    where\n        R: Send + 'static,\n        F: FnOnce(&Index) -> R + Send + 'static,\n    {\n        self.cell.read(Caller::PreAuth, work).await\n    }";

fn auth_source() -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/wiring/index/auth.rs"))
        .unwrap()
}

/// Round 3: the structure around the pinned bodies (cfg, raw identifiers, renamed traits, the
/// handle's own type, aliases, modules) is a pass list too.
#[test]
fn the_structure_around_the_pinned_bodies_is_pinned() {
    let src = current();
    let rows: Vec<(&str, String, &str)> = vec![
        (
            "a raw identifier on a cfg(not(test)) helper",
            format!(
                "{src}\n#[cfg(not(test))]\nimpl SharedIndex {{ {} }}",
                READ_PRE.replace("fn read_preauth", "fn r#read_preauth")
            ),
            "`r#` is banned",
        ),
        (
            "a raw identifier alone",
            src.replacen("self.read_preauth(move", "self.r#read_preauth(move", 1),
            "`r#` is banned",
        ),
        (
            "cfg on the inherent impl",
            src.replacen(INHERENT, &format!("#[cfg(not(test))]\n{INHERENT}"), 1),
            "a `cfg` other than the two",
        ),
        (
            "cfg on the struct",
            src.replacen(
                "pub(crate) struct SharedIndex",
                "#[cfg(test)]\npub(crate) struct SharedIndex",
                1,
            ),
            "a `cfg` other than the two",
        ),
        (
            "cfg on with_timing",
            src.replacen("fn with_timing(", "#[cfg(not(test))]\nfn with_timing(", 1),
            "a `cfg` other than the two",
        ),
        (
            "one of the two known cfg removed",
            src.replacen("#[cfg(test)]\nmod tests;", "mod tests;", 1),
            "without `#[cfg(test)]`",
        ),
    ];
    assert_refused(&src, &rows);
}

/// Round 3: impls for the handle, and the port trait imports.
#[test]
fn every_impl_for_the_handle_and_every_port_import_is_pinned() {
    let src = current();
    let rows: Vec<(&str, String, &str)> = vec![
        (
            "an impl of a renamed trait for the handle",
            format!("{src}\nimpl Port for SharedIndex {{}}"),
            "is not an allowed impl for `SharedIndex`",
        ),
        (
            "an impl with a where clause for the handle",
            format!("{src}\nimpl<T> Port<T> for SharedIndex where T: Send {{}}"),
            "is not an allowed impl for `SharedIndex`",
        ),
        (
            "the token trait renamed on import",
            src.replacen(
                "TokenRecord, TokenStore, TokenStoreError",
                "TokenRecord, TokenStore as Port, TokenStoreError",
                1,
            ),
            "renamed with `as`",
        ),
        (
            "the lister trait renamed on import",
            src.replacen("SegmentLister,\n", "SegmentLister as Lister,\n", 1),
            "renamed with `as`",
        ),
        (
            "another path for a port trait",
            src.replacen(
                CELL_USE,
                &format!("use self::auth::TokenStore;\n{CELL_USE}"),
                1,
            ),
            "a `use` of a port trait other than the pinned lines",
        ),
        (
            "an alias of the handle",
            src.replacen(
                CELL_USE,
                &format!("use self::cell::IndexCell as Cell2;\n{CELL_USE}"),
                1,
            ),
            "renamed with `as`",
        ),
    ];
    assert_refused(&src, &rows);
}

/// Round 3: the handle's own type, aliases, modules and the pinned helper impl.
#[test]
fn the_handle_struct_aliases_modules_and_helper_impl_are_pinned() {
    let src = current();
    let rows: Vec<(&str, String, &str)> = vec![
        (
            "a type alias",
            format!("{src}\ntype CellHandle = Arc<IndexCell>;"),
            "a `type` alias",
        ),
        (
            "the handle's cell of another type",
            src.replacen("cell: Arc<IndexCell>,", "cell: CellHandle,", 1),
            "`struct SharedIndex` is not its pinned form",
        ),
        (
            "a second struct SharedIndex",
            format!("{src}\nstruct SharedIndex;"),
            "`struct SharedIndex` count",
        ),
        (
            "a second with_timing",
            format!("{src}\nfn with_timing() {{}}"),
            "`with_timing` count",
        ),
        (
            "a second inherent impl",
            format!("{src}\nimpl SharedIndex {{}}"),
            "`implSharedIndex` count",
        ),
        (
            "with_timing changed",
            src.replacen(
                "let cell = Arc::new(IndexCell::new(index, clock, sleeper));",
                "let cell = Arc::new(IndexCell::new(index, clock, sleeper)); let _x = 1;",
                1,
            ),
            "`with_timing` is not its pinned form",
        ),
        (
            "an inline module",
            format!("{src}\nmod extra {{}}"),
            "an inline module",
        ),
        (
            "a macro expanded inside the inherent impl",
            src.replacen(INHERENT, &format!("{INHERENT}    auth::helpers!();\n"), 1),
            "`impl SharedIndex` is not its pinned form",
        ),
        (
            "the write helper changed",
            src.replacen(
                "self.cell.write(work).await",
                "self.cell.write(work).await.map_err(|e| e)",
                1,
            ),
            "`impl SharedIndex` is not its pinned form",
        ),
    ];
    assert_refused(&src, &rows);
}

/// The panic message of `check_other_source` on `text` as the source at `path`, or `None`.
fn other_refusal(path: &'static str, text: &str) -> Option<String> {
    let code = code_only(text);
    std::panic::catch_unwind(move || check_other_source(path, &code))
        .err()
        .map(|e| e.downcast_ref::<String>().cloned().unwrap_or_default())
}

/// Every row (label, path, source, message) is refused by `check_other_source` with the message.
fn check_rows(rows: &[(&str, &'static str, String, &str)]) {
    for (label, path, text, message) in rows {
        let got = other_refusal(path, text);
        assert!(
            got.as_deref().is_some_and(|m| m.contains(message)),
            "{label}: {got:?}"
        );
    }
}

/// The other sources: `macro_rules!`, `Caller`, `cfg` in `auth.rs`, a hidden `mod tests;`, and the
/// port-trait word rule (`TokenStoreError` is not the port).
#[test]
fn the_other_wiring_sources_are_pinned_too() {
    let auth = auth_source();
    let rows: Vec<(&str, &'static str, String, &str)> = vec![
        (
            "macro_rules! in auth.rs",
            "wiring/index/auth.rs",
            format!("{auth}\nmacro_rules! m {{ () => {{}}; }}"),
            "`macro_rules!` is banned",
        ),
        (
            "macro_rules! in another source",
            "wiring/x.rs",
            "macro_rules! m { () => {}; }".to_owned(),
            "`macro_rules!` is banned",
        ),
        (
            "#[path in a wiring source",
            "wiring/x.rs",
            "#[path = \"y.rs\"]\nmod y;".to_owned(),
            "`#[path` is banned",
        ),
        (
            "an extra impl for the handle in auth.rs",
            "wiring/index/auth.rs",
            format!("{auth}\nimpl Port for SharedIndex {{}}"),
            "is not an allowed impl for `SharedIndex`",
        ),
        (
            "an auth impl missing from auth.rs",
            "wiring/index/auth.rs",
            auth.replacen(
                "impl UserAdmin for SharedIndex",
                "impl UserAdmin for Other",
                1,
            ),
            "`implUserAdminforSharedIndex` count",
        ),
        (
            "a raw identifier elsewhere",
            "wiring/x.rs",
            "fn r#read() {}".to_owned(),
            "`r#` is banned",
        ),
    ];
    check_rows(&rows);
}

/// Round 3: `Caller`, `IndexCell`, trait renames, `cfg` in `auth.rs` and impls elsewhere.
#[test]
fn the_other_sources_may_not_name_the_cell_or_the_handle_impls() {
    let auth = auth_source();
    let rows: Vec<(&str, &'static str, String, &str)> = vec![
        (
            "Caller outside index.rs",
            "wiring/x.rs",
            "fn f(_: Caller) {}".to_owned(),
            "`Caller` outside",
        ),
        (
            "IndexCell outside index.rs",
            "wiring/index/auth.rs",
            format!("{auth}\nstruct W(IndexCell);"),
            "`IndexCell` outside",
        ),
        (
            "a trait rename elsewhere",
            "wiring/x.rs",
            "use a::TokenStore as P;".to_owned(),
            "`TokenStoreas`",
        ),
        (
            "cfg in auth.rs",
            "wiring/index/auth.rs",
            format!("{auth}\n#[cfg(not(test))]\nfn f() {{}}"),
            "`cfg` in auth.rs",
        ),
        (
            "mod tests; without cfg",
            "wiring/x.rs",
            "mod tests;".to_owned(),
            "without `#[cfg(test)]`",
        ),
        (
            "an impl for the handle in another source",
            "wiring/x.rs",
            "impl Port for SharedIndex {}".to_owned(),
            "an impl for `SharedIndex` outside",
        ),
    ];
    check_rows(&rows);
    // Accepted: the real auth.rs, a gated `mod tests;`, and an impl for the error type.
    assert_eq!(other_refusal("wiring/index/auth.rs", &auth), None);
    assert_eq!(
        other_refusal(
            "wiring/x.rs",
            "#[cfg(test)]\npub(in crate::wiring) mod tests;"
        ),
        None
    );
    assert_eq!(
        other_refusal("wiring/x.rs", "impl From<X> for TokenStoreError { }"),
        None
    );
}

/// A source outside `wiring/` is scanned too (`no_source_outside_wiring_implements_for_the_shared
/// _index` walks them all): these are what it refuses.
#[test]
fn a_source_outside_wiring_may_not_implement_for_the_shared_index() {
    for (text, message) in [
        ("impl Port for SharedIndex {}", "an impl for `SharedIndex`"),
        ("impl TokenStore for Other {}", "an impl for `SharedIndex`"),
        ("use a::SharedIndex as S;", "`SharedIndexas`"),
        ("#[path = \"x.rs\"]\nmod m;", "`#[path`"),
        ("mod tests;", "without `#[cfg(test)]`"),
    ] {
        let code = code_only(text);
        let err = std::panic::catch_unwind(move || check_cli_source("src/x.rs", &code))
            .err()
            .and_then(|e| e.downcast_ref::<String>().cloned())
            .unwrap_or_default();
        assert!(err.contains(message), "{text}: {err:?}");
    }
}
