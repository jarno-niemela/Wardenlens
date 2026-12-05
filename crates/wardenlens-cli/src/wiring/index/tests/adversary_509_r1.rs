//! Adversary round 1 (#509): variants of `wiring/index.rs` that put a token or list lookup on the
//! wrong permit share (the #420 regression) while passing the per-method SEC-10 scan. Each test
//! should pass when the scan is sound: it expects `check_index_source` to refuse the variant.

use super::*;

fn current() -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/wiring/index.rs")).unwrap()
}

fn rejected(text: &str) -> bool {
    let text = text.to_owned();
    std::panic::catch_unwind(move || check_index_source("wiring/index.rs", &text)).is_err()
}

const PRE: &str = "self.read_preauth(move |index| index.find_token(&id))";
const AUTH: &str = "self.read(move |index| index.find_token(&id))";
const TOKEN_IMPL: &str = "impl TokenStore for SharedIndex {";
const LIST_SELF: &str = "let result = self";
const LIST_CALL: &str = ".read(move |index| index.list(&camera, from, to, limit, cursor.as_ref()))";
const USE_CELL: &str = "use self::cell::{Caller, IndexCell,";

/// Replaces `from` (present exactly once) with `to`.
fn swap(src: &str, from: &str, to: &str) -> String {
    assert_eq!(src.matches(from).count(), 1, "fixture: {from:?}");
    src.replacen(from, to, 1)
}

/// The real `impl TokenStore for SharedIndex { .. }`, header to closing brace.
fn token_impl(src: &str) -> String {
    let start = src.find(TOKEN_IMPL).unwrap();
    let len = src[start..].find("\n}\n").unwrap() + 2;
    src[start..start + len].to_owned()
}

/// The token impl with the two lookups exchanged: `find` on the authenticated share (it can take
/// the 4 reserved permits) and `find_authenticated` on the pre-auth share.
fn swapped_token_impl(src: &str) -> String {
    token_impl(src)
        .replacen(PRE, "@PRE@", 1)
        .replacen(AUTH, PRE, 1)
        .replacen("@PRE@", AUTH, 1)
}

fn variants() -> Vec<(&'static str, String)> {
    let src = current();
    vec![
        (
            // The inherent helpers exchange their shares: `find` (through `read_preauth`) takes the
            // authenticated share, `find_authenticated` and `list` (through `read`) the pre-auth
            // one. Every port method is untouched, so the per-method scan has nothing to see.
            "inherent_helper_swap",
            swap(
                &swap(
                    &src,
                    "self.cell.read(Caller::PreAuth, work).await",
                    "self.cell.read(Caller::@SWAP@, work).await",
                ),
                "self.cell.read(Caller::Authenticated, work).await",
                "self.cell.read(Caller::PreAuth, work).await",
            )
            .replacen("@SWAP@", "Authenticated", 1),
        ),
        (
            // `<Caller>::PreAuth` is not `Caller::PreAuth`, and `&self.cell)` is not `cell.`; the
            // `.read(` is the cell's own, with the pre-auth share.
            "find_authenticated_qualified_caller",
            swap(
                &src,
                AUTH,
                "Arc::clone(&self.cell).read(<Caller>::PreAuth, move |index| index.find_token(&id))",
            ),
        ),
        (
            // A renamed import of `Caller` and a binding of the cell.
            "find_authenticated_renamed_caller",
            swap(
                &swap(
                    &src,
                    USE_CELL,
                    "use self::cell::{Caller, Caller as Who, IndexCell,",
                ),
                AUTH,
                "{ let c = &self.cell; c.read(Who::PreAuth, move |index| index.find_token(&id)) }",
            ),
        ),
        (
            // The lister on the pre-auth share, the same way.
            "list_qualified_caller",
            swap(
                &swap(&src, LIST_SELF, "let result = Arc::clone(&self.cell)"),
                LIST_CALL,
                ".read(<Caller>::PreAuth, move |index| index.list(&camera, from, to, limit, cursor.as_ref()))",
            ),
        ),
    ]
}

fn more_variants() -> Vec<(&'static str, String)> {
    let src = current();
    vec![
        (
            // A wrapper type outside the port impls whose `read_preauth` is the authenticated read.
            "find_wrapper_type",
            swap(
                &swap(
                    &src,
                    TOKEN_IMPL,
                    &format!(
                        "struct Via<'a>(&'a SharedIndex);\n\nimpl Via<'_> {{\n    async fn read_preauth<R, F>(&self, work: F) -> Result<R, RequestError>\n    where\n        R: Send + 'static,\n        F: FnOnce(&Index) -> R + Send + 'static,\n    {{\n        self.0.read(work).await\n    }}\n}}\n\n{TOKEN_IMPL}"
                    ),
                ),
                PRE,
                "Via(self).read_preauth(move |index| index.find_token(&id))",
            ),
        ),
        (
            // A module-level macro (only `macro_rules!` inside the impl is refused) that rewrites
            // `.read_preauth(` into `.read(`.
            "find_module_macro",
            swap(
                &swap(
                    &src,
                    TOKEN_IMPL,
                    &format!(
                        "macro_rules! via {{\n    ($s:tt . read_preauth ($($t:tt)*)) => {{ $s.read($($t)*) }};\n}}\n\n{TOKEN_IMPL}"
                    ),
                ),
                PRE,
                "via!(self.read_preauth(move |index| index.find_token(&id)))",
            ),
        ),
        (
            // An alias of the authenticated helper, and a dead mention of the pre-auth one.
            "find_alias_of_read",
            swap(
                &src,
                PRE,
                "{ let _ = || self.read_preauth(|_| ()); let via = Self::read; via(self, move |index| index.find_token(&id)) }",
            ),
        ),
    ]
}

fn decoy_variants() -> Vec<(&'static str, String)> {
    let src = current();
    vec![
        (
            // The scanned impl is a `#[cfg(test)]` decoy; production gets a swapped impl whose
            // header is path-qualified, so it is not recognised as a port.
            "cfg_test_decoy_qualified_header",
            {
                let real = token_impl(&src);
                let bad = swapped_token_impl(&src).replacen(
                    TOKEN_IMPL,
                    "impl self::TokenStore for SharedIndex {",
                    1,
                );
                swap(
                    &src,
                    &real,
                    &format!("#[cfg(test)]\n{real}\n\n#[cfg(not(test))]\n{bad}"),
                )
            },
        ),
        (
            // The same, with the production impl first in a child module (after a `{`, so it is
            // not an item to `impl_blocks`).
            "cfg_test_decoy_module_impl",
            {
                let real = token_impl(&src);
                let bad = swapped_token_impl(&src);
                swap(
                    &src,
                    &real,
                    &format!(
                        "#[cfg(test)]\n{real}\n\n#[cfg(not(test))]\nmod production {{\n{bad}\n\nuse super::{{RequestError, SharedIndex, TokenId, TokenRecord, TokenStore, TokenStoreError}};\n}}"
                    ),
                )
            },
        ),
    ]
}

fn all_variants() -> Vec<(&'static str, String)> {
    let mut all = variants();
    all.extend(more_variants());
    all.extend(decoy_variants());
    all
}

fn assert_variant_rejected(name: &str) {
    let all = all_variants();
    let (_, text) = all.iter().find(|(n, _)| *n == name).unwrap();
    assert!(rejected(text), "the scan accepts variant `{name}`");
}

#[test]
fn adv509r1_swapped_inherent_helpers_are_rejected() {
    assert_variant_rejected("inherent_helper_swap");
}

#[test]
fn adv509r1_find_authenticated_via_qualified_caller_path_is_rejected() {
    assert_variant_rejected("find_authenticated_qualified_caller");
}

#[test]
fn adv509r1_find_authenticated_via_renamed_caller_import_is_rejected() {
    assert_variant_rejected("find_authenticated_renamed_caller");
}

#[test]
fn adv509r1_list_via_qualified_caller_path_is_rejected() {
    assert_variant_rejected("list_qualified_caller");
}

#[test]
fn adv509r1_find_through_a_wrapper_named_read_preauth_is_rejected() {
    assert_variant_rejected("find_wrapper_type");
}

#[test]
fn adv509r1_find_through_a_module_level_macro_is_rejected() {
    assert_variant_rejected("find_module_macro");
}

#[test]
fn adv509r1_find_through_an_alias_of_read_is_rejected() {
    assert_variant_rejected("find_alias_of_read");
}

#[test]
fn adv509r1_a_cfg_test_decoy_beside_a_qualified_impl_is_rejected() {
    assert_variant_rejected("cfg_test_decoy_qualified_header");
}

#[test]
fn adv509r1_a_cfg_test_decoy_beside_a_module_impl_is_rejected() {
    assert_variant_rejected("cfg_test_decoy_module_impl");
}
