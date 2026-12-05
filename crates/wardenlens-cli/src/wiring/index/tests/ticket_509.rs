//! #509: the per-method SEC-10 scan of the port impls in `wiring/index.rs`. Each row is a variant
//! of the real source that breaks exactly one clause of the scan, with the message the scan must
//! panic with, so a variant refused for another reason does not count.

use super::*;

fn current() -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/wiring/index.rs")).unwrap()
}

/// The panic message of `check_index_source` on `text`, or `None` when it accepts it.
fn refusal(text: &str) -> Option<String> {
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
fn assert_refused(src: &str, rows: &[(&str, String, &str)]) {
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
            "`find` does not contain `.read_preauth(`",
        ),
        (
            "find: .read( beside it",
            src.replacen(PRE, &format!("{{ let _ = self.read(|_| 0); {PRE} }}"), 1),
            "`find` contains `.read(`",
        ),
        (
            "find: cell.",
            src.replacen(PRE, &format!("{{ let _ = self.cell.len(); {PRE} }}"), 1),
            "`find` contains `cell.`",
        ),
        (
            "find: Caller::",
            src.replacen(PRE, &format!("{{ let _ = Caller::PreAuth; {PRE} }}"), 1),
            "`find` contains `Caller::`",
        ),
        (
            "find: nested fn",
            src.replacen(PRE, &format!("{{ fn g() {{}} {PRE} }}"), 1),
            "`find` contains a nested `fn`",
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
            "`find_authenticated` does not contain `.read(`",
        ),
        (
            "find_authenticated: .read_preauth(",
            src.replacen(AUTH, &format!("{{ let _ = {PRE}; {AUTH} }}"), 1),
            "`find_authenticated` contains `.read_preauth(`",
        ),
        (
            "find_authenticated: Caller::PreAuth",
            src.replacen(AUTH, &format!("{{ let _ = Caller::PreAuth; {AUTH} }}"), 1),
            "`find_authenticated` contains `Caller::PreAuth`",
        ),
        (
            "find_authenticated: cell.",
            src.replacen(AUTH, &format!("{{ let _ = self.cell.len(); {AUTH} }}"), 1),
            "`find_authenticated` contains `cell.`",
        ),
        (
            "find_authenticated: nested fn",
            src.replacen(AUTH, &format!("{{ fn g() {{}} {AUTH} }}"), 1),
            "`find_authenticated` contains a nested `fn`",
        ),
        (
            "token impl: macro_rules!",
            src.replacen(
                FIND_AUTH_FN,
                &format!("    macro_rules! m {{ () => {{}}; }}\n{FIND_AUTH_FN}"),
                1,
            ),
            "`macro_rules!` inside",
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
            "`list` does not contain `.read(`",
        ),
        (
            "lister: only cell.read(Caller::PreAuth",
            src.replacen(
                LIST_CALL,
                ".cell.read(Caller::PreAuth, move |index| index.list(&camera, from, to, limit, cursor.as_ref()))",
                1,
            ),
            "`list` contains `cell.`",
        ),
        (
            "lister: .read_preauth(",
            src.replacen(LIST_ANCHOR, &format!("{LIST_ANCHOR} let _ = {PRE};"), 1),
            "`list` contains `.read_preauth(`",
        ),
        (
            "lister: Caller::",
            src.replacen(LIST_ANCHOR, &format!("{LIST_ANCHOR} let _ = Caller::PreAuth;"), 1),
            "`list` contains `Caller::`",
        ),
        (
            "lister: nested fn",
            src.replacen(LIST_ANCHOR, &format!("{LIST_ANCHOR} fn g() {{}}"), 1),
            "`list` contains a nested `fn`",
        ),
        (
            "lister: macro_rules!",
            src.replacen(
                LIST_ANCHOR,
                &format!("{LIST_ANCHOR} macro_rules! m {{ () => {{}}; }}"),
                1,
            ),
            "`macro_rules!` inside",
        ),
    ];
    assert_refused(&src, &rows);
}

/// A method is the one at the top level of the impl: a nested `fn` named like it, placed first,
/// does not stand in for it, and the scan refuses a method that is missing or appears twice.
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
