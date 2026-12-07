//! Adversary round 3 (#509): variants of `wiring/index.rs` (and of the sources around it) that
//! move a token lookup onto the wrong permit share. Each test passes when the scan refuses the
//! change set.

use super::*;

fn source(rel: &str) -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)).unwrap()
}

fn index_rs() -> String {
    source("src/wiring/index.rs")
}

/// Replaces `from` (present at least once) with `to`, first occurrence only.
fn swap(src: &str, from: &str, to: &str) -> String {
    assert!(src.contains(from), "fixture: {from:?}");
    src.replacen(from, to, 1)
}

fn index_refused(index: &str) -> bool {
    let index = index.to_owned();
    std::panic::catch_unwind(move || check_index_source("wiring/index.rs", &index)).is_err()
}

/// `path` is a wiring source other than `index.rs` and `cell.rs`.
fn wiring_refused(path: &'static str, text: &str) -> bool {
    let code = code_only(text);
    std::panic::catch_unwind(move || check_other_source(path, &code)).is_err()
}

/// `path` is a CLI source outside `wiring/`.
fn cli_refused(path: &'static str, text: &str) -> bool {
    let code = code_only(text);
    std::panic::catch_unwind(move || check_cli_source(path, &code)).is_err()
}

const FIND_CALL: &str = "self.read_preauth(move |index| index.find_token(&id))";
const FIND_AUTH_CALL: &str = "self.read(move |index| index.find_token(&id))";

/// The control: the real sources pass, so each refusal below is the variant's.
#[test]
fn adv509r3_the_real_sources_pass() {
    assert!(!index_refused(&index_rs()));
    assert!(!wiring_refused(
        "wiring/mod.rs",
        &source("src/wiring/mod.rs")
    ));
    assert!(!cli_refused("main.rs", &source("src/main.rs")));
}

// ---- the brief's variants of index.rs (expected refused) ----

/// `find` reaches the authenticated helper through a `use`-style path alias (`Self::read`).
#[test]
fn adv509r3_find_through_a_path_alias_of_read_is_refused() {
    let index = swap(
        &index_rs(),
        FIND_CALL,
        "Self::read(self, move |index| index.find_token(&id))",
    );
    assert!(index_refused(&index));
}

/// `find` calls a free helper fn that takes the authenticated share.
#[test]
fn adv509r3_find_through_a_free_helper_fn_is_refused() {
    let index = swap(
        &index_rs(),
        FIND_CALL,
        "lookup(self, id)",
    ) + "
fn lookup(
    s: &SharedIndex,
    id: TokenId,
) -> impl std::future::Future<Output = Result<Result<Option<TokenRecord>, IndexError>, RequestError>> + '_ {
    s.read(move |index| index.find_token(&id))
}
";
    assert!(index_refused(&index));
}

/// `find` binds the authenticated helper in a closure first.
#[test]
fn adv509r3_find_through_a_closure_is_refused() {
    let index = swap(
        &index_rs(),
        FIND_CALL,
        "(|w| self.read(w))(move |index: &Index| index.find_token(&id))",
    );
    assert!(index_refused(&index));
}

/// A `cfg(not(test))` twin of the token impl with the shares swapped; the tests see the real one.
#[test]
fn adv509r3_a_cfg_not_test_twin_of_the_token_impl_is_refused() {
    let real = index_rs();
    let at = real.find("impl TokenStore for SharedIndex").unwrap();
    let twin = real[at..]
        .replacen(FIND_CALL, "@@", 1)
        .replacen(FIND_AUTH_CALL, FIND_CALL, 1)
        .replacen("@@", FIND_AUTH_CALL, 1);
    let index = format!(
        "{}#[cfg(test)]\n{}\n#[cfg(not(test))]\n{twin}",
        &real[..at],
        &real[at..]
    );
    assert!(index_refused(&index));
}

/// `find_authenticated` removed: the trait's default method calls `find` (the pre-auth share).
#[test]
fn adv509r3_relying_on_the_trait_default_method_is_refused() {
    let real = index_rs();
    let start = real
        .find("    /// The re-validation of an authenticated socket")
        .unwrap();
    let end = real.rfind("\n}").unwrap();
    let index = format!("{}{}", &real[..start], &real[end..]);
    assert!(index_refused(&index));
}

/// `Caller` imported under another name, and the pre-auth helper's variant swapped.
#[test]
fn adv509r3_a_renamed_import_of_caller_is_refused() {
    let index = swap(
        &index_rs(),
        "use self::cell::{Caller, IndexCell,",
        "use self::cell::{Caller as Who, IndexCell,",
    );
    let index = swap(
        &index,
        "self.cell.read(Caller::PreAuth, work)",
        "self.cell.read(Who::Authenticated, work)",
    );
    assert!(index_refused(&index));
}

/// A free `fn read_preauth` at the top level next to the pinned method.
#[test]
fn adv509r3_a_free_fn_named_like_the_helper_is_refused() {
    let index = index_rs()
        + "
async fn read_preauth(s: &SharedIndex) -> Result<(), RequestError> {
    s.read(|_| ()).await
}
";
    assert!(index_refused(&index));
}

// ---- the port impl in another source (claimed refused outside index.rs) ----

/// A wrapper in `wiring/mod.rs` handed to the router as its `TokenStore`, whose `find` is the
/// authenticated re-validation: an unauthenticated flood then takes the 4 reserved permits
/// (#420). The plain spelling is refused; `TokenStore<>` (empty generic arguments, which rustc
/// accepts for a trait without parameters) is not followed directly by `for`, so `names_port`
/// misses it.
const WRAPPER: &str = "
struct Revalidated(SharedIndex);

impl TokenStore<> for Revalidated {
    async fn find(&self, id: &TokenId) -> Result<Option<TokenRecord>, TokenStoreError> {
        self.0.find_authenticated(id).await
    }
}
";

#[test]
fn adv509r3_control_a_plainly_spelled_wrapper_port_impl_is_refused() {
    let text = source("src/wiring/mod.rs") + &WRAPPER.replace("TokenStore<>", "TokenStore");
    assert!(wiring_refused("wiring/mod.rs", &text));
}

#[test]
fn adv509r3_a_wrapper_port_impl_with_empty_generic_args_is_refused() {
    let text = source("src/wiring/mod.rs") + WRAPPER;
    assert!(
        wiring_refused("wiring/mod.rs", &text),
        "`impl TokenStore<> for Revalidated` outside index.rs passed the scan"
    );
}

#[test]
fn adv509r3_a_segment_lister_wrapper_with_empty_generic_args_is_refused() {
    let text = source("src/wiring/mod.rs")
        + "
struct Lister(SharedIndex);
impl SegmentLister<> for Lister {}
";
    assert!(wiring_refused("wiring/mod.rs", &text));
}

/// Outside `wiring/`, the port trait renamed with `as` hides the impl from `names_port`
/// (`TokenStoreas` is refused only in `wiring/`).
#[test]
fn adv509r3_a_renamed_port_trait_outside_wiring_is_refused() {
    let text = source("src/commands/serve.rs")
        + "
use wardenlens_core::token_store::TokenStore as Store;
pub(crate) struct Revalidated(crate::wiring::SharedIndex);
impl Store for Revalidated {
    async fn find(&self, id: &TokenId) -> Result<Option<TokenRecord>, TokenStoreError> {
        self.0.find_authenticated(id).await
    }
}
";
    assert!(
        cli_refused("commands/serve.rs", &text),
        "`impl Store for ..` (TokenStore as Store) outside wiring passed the scan"
    );
}

/// A macro defined at the crate root (outside `wiring/`, where `macro_rules!` is not refused)
/// and expanded in `wiring/mod.rs`: the expansion is the wrapper port impl, which no scan sees.
/// The doc of `check_ports` states this case is caught.
#[test]
fn adv509r3_a_crate_root_macro_expanding_a_port_impl_in_wiring_is_refused() {
    let main = source("src/main.rs").replacen(
        "mod wiring;",
        "macro_rules! revalidated {
    ($port:ident) => {
        struct Revalidated(SharedIndex);
        impl $port for Revalidated {
            async fn find(&self, id: &TokenId) -> Result<Option<TokenRecord>, TokenStoreError> {
                self.0.find_authenticated(id).await
            }
        }
    };
}
mod wiring;",
        1,
    );
    assert!(main.contains("macro_rules!"), "fixture");
    let wiring = source("src/wiring/mod.rs") + "\nrevalidated!(TokenStore);\n";
    assert!(
        cli_refused("main.rs", &main) || wiring_refused("wiring/mod.rs", &wiring),
        "a crate-root macro expanding a port impl in wiring/ passed the scan"
    );
}

// ---- scan coverage: production modules the walkers skip ----

/// An inline `mod tests { .. }` that is not `#[cfg(test)]` declares a production child whose
/// file sits under a `tests/` directory, which `wiring_sources` skips; only `mod tests;` is
/// checked for its `#[cfg(test)]`.
#[test]
fn adv509r3_an_ungated_inline_tests_module_in_wiring_is_refused() {
    let text =
        source("src/wiring/http.rs") + "\npub(crate) mod tests {\n    pub(crate) mod store;\n}\n";
    assert!(
        wiring_refused("wiring/http.rs", &text),
        "an ungated `mod tests {{ mod store; }}` (file under the skipped tests/) passed"
    );
}

/// Outside `wiring/`, `r#` is not refused: `mod r#tests;` loads `tests.rs`, which `cli_sources`
/// skips, and it is not `#[cfg(test)]`.
#[test]
fn adv509r3_an_ungated_raw_tests_module_outside_wiring_is_refused() {
    let text = source("src/commands/serve.rs") + "\nmod r#tests;\n";
    assert!(
        cli_refused("commands/serve.rs", &text),
        "an ungated `mod r#tests;` (file skipped by cli_sources) passed"
    );
}

/// `cli_sources` skips every directory named `wiring`, not only `src/wiring`, so a module
/// `commands/wiring/` is scanned by neither walker.
#[test]
fn adv509r3_cli_sources_skips_only_the_top_level_wiring_directory() {
    let base = std::env::temp_dir().join(format!("adv509r3-{}", std::process::id()));
    let nested = base.join("commands/wiring");
    fs::create_dir_all(&nested).unwrap();
    fs::write(base.join("commands/mod.rs"), "mod wiring;\n").unwrap();
    fs::write(
        nested.join("mod.rs"),
        WRAPPER.replace("TokenStore<>", "TokenStore"),
    )
    .unwrap();
    let mut files = Vec::new();
    cli_sources(&base, &mut files);
    fs::remove_dir_all(&base).unwrap();
    assert!(
        files
            .iter()
            .any(|(p, _)| p.ends_with("commands/wiring/mod.rs")),
        "`commands/wiring/mod.rs` is not scanned: {files:?}"
    );
}
