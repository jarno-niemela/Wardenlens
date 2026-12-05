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
    for (label, variant, message) in rows {
        assert!(variant != src, "{label}: the variant changed nothing");
        let got = refusal(variant);
        assert!(
            got.as_deref().is_some_and(|m| m.contains(message)),
            "{label}: expected a refusal containing {message:?}, got {got:?}"
        );
    }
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
            "`macro_rules!` in index.rs",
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
            "`macro_rules!` in index.rs",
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
            "nested or behind an attribute",
        ),
        (
            "a cfg_attr on the impl",
            src.replacen(
                PORT_IMPL,
                &format!("#[cfg_attr(test, allow(unused))]\n{PORT_IMPL}"),
                1,
            ),
            "`cfg!(` or `cfg_attr`",
        ),
        (
            "the impl inside a module",
            src.replacen(&real, &format!("mod m {{\nuse super::*;\n{real}\n}}"), 1),
            "nested or behind an attribute",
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
            "a `TokenStore` impl other than",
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
            "`read` is not its pinned form",
        ),
        (
            "an extra mention of Caller",
            format!("{src}\nconst _: fn() = || {{ let _ = Caller::PreAuth; }};"),
            "`Caller` is named only by",
        ),
        (
            "a module-level macro",
            format!("{src}\nmacro_rules! m {{ () => {{}}; }}"),
            "`macro_rules!` in index.rs",
        ),
        (
            "a cfg! call",
            format!("{src}\nconst C: bool = cfg!(test);"),
            "`cfg!(` or `cfg_attr`",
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
