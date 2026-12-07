//! Adversary round 4 (#509): variants of the CLI sources that put a port impl (or a router)
//! where the scan claims none can be, yet pass it. Each test passes when the scan refuses.

use super::*;

fn source(rel: &str) -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)).unwrap()
}

fn index_refused(index: &str) -> bool {
    let index = index.to_owned();
    std::panic::catch_unwind(move || check_index_source("wiring/index.rs", &index)).is_err()
}

fn cell_refused(cell: &str) -> bool {
    let cell = cell.to_owned();
    std::panic::catch_unwind(move || check_cell_source("wiring/index/cell.rs", &cell)).is_err()
}

fn wiring_refused(path: &'static str, text: &str) -> bool {
    let code = code_only(text);
    std::panic::catch_unwind(move || check_other_source(path, &code)).is_err()
}

fn cli_refused(path: &'static str, text: &str) -> bool {
    let code = code_only(text);
    std::panic::catch_unwind(move || check_cli_source(path, &code)).is_err()
}

/// A wrapper whose `find` is the authenticated re-validation (#420), with a generic bound that
/// holds a braced const argument *before* the trait name. Compiles clean under `-D warnings`
/// (`{ 2 - 1 }` is not an unnecessary brace). `port_impls` cuts the header at the first `{`, so
/// it sees `impl<T:Width<` and `trait_candidates` never closes the generics: no trait name.
const BRACED: &str = "
pub(crate) trait Width<const N: usize> {}
impl<const N: usize> Width<N> for u8 {}
pub(crate) struct Revalidated<T>(SharedIndex, std::marker::PhantomData<T>);
impl<T: Width<{ 2 - 1 }>> TokenStore for Revalidated<T> {
    async fn find(&self, id: &TokenId) -> Result<Option<TokenRecord>, TokenStoreError> {
        self.0.find_authenticated(id).await
    }
    async fn find_authenticated(
        &self,
        id: &TokenId,
    ) -> Result<Option<TokenRecord>, TokenStoreError> {
        self.0.find_authenticated(id).await
    }
}
";

fn plain() -> String {
    BRACED.replace(
        "impl<T: Width<{ 2 - 1 }>> TokenStore",
        "impl<T: Width<1>> TokenStore",
    )
}

/// The control: the same wrapper without the braces is refused everywhere.
#[test]
fn adv509r4_control_the_unbraced_wrapper_is_refused_everywhere() {
    let p = plain();
    assert!(cli_refused(
        "commands/serve.rs",
        &(source("src/commands/serve.rs") + &p)
    ));
    assert!(wiring_refused(
        "wiring/mod.rs",
        &(source("src/wiring/mod.rs") + &p)
    ));
    assert!(index_refused(&(source("src/wiring/index.rs") + &p)));
}

#[test]
fn adv509r4_a_port_impl_with_a_braced_const_bound_outside_wiring_is_refused() {
    let text = source("src/commands/serve.rs") + BRACED;
    assert!(
        cli_refused("commands/serve.rs", &text),
        "`impl<T: Width<{{ 2 - 1 }}>> TokenStore for ..` outside wiring passed the scan"
    );
}

#[test]
fn adv509r4_a_port_impl_with_a_braced_const_bound_in_wiring_mod_is_refused() {
    let text = source("src/wiring/mod.rs") + BRACED;
    assert!(
        wiring_refused("wiring/mod.rs", &text),
        "`impl<T: Width<{{ 2 - 1 }}>> TokenStore for ..` in wiring/mod.rs passed the scan"
    );
}

#[test]
fn adv509r4_a_second_port_impl_with_a_braced_const_bound_in_index_rs_is_refused() {
    let text = source("src/wiring/index.rs") + BRACED;
    assert!(
        index_refused(&text),
        "a second `TokenStore` impl (braced bound) in index.rs passed the scan"
    );
}

/// The same trick hides an impl for the handle itself (`From<PhantomData<T>>` constrains `T`).
#[test]
fn adv509r4_an_impl_for_the_handle_with_a_braced_const_bound_outside_wiring_is_refused() {
    let text = source("src/commands/serve.rs")
        + "
pub(crate) trait Width<const N: usize> {}
impl<T: Width<{ 2 - 1 }>> From<std::marker::PhantomData<T>> for crate::wiring::SharedIndex {
    fn from(_: std::marker::PhantomData<T>) -> Self {
        unimplemented!()
    }
}
";
    assert!(
        cli_refused("commands/serve.rs", &text),
        "an impl for `SharedIndex` with a braced bound outside wiring passed the scan"
    );
}

/// `cell.rs` gets only `check_cell_source` (lock sites), and `cli_sources` skips `src/wiring`:
/// a port impl there is checked by nobody, though the doc says "no port impl outside
/// `index.rs`" for every `wiring/` source.
#[test]
fn adv509r4_a_port_impl_in_cell_rs_is_refused() {
    let wrapper = plain().replace("SharedIndex", "super::SharedIndex");
    let text = source("src/wiring/index/cell.rs") + &wrapper;
    assert!(
        cell_refused(&text),
        "`impl TokenStore for Revalidated` in cell.rs passed the scan"
    );
}

/// Likewise an impl for `SharedIndex` in `cell.rs` (not in any allowed set).
#[test]
fn adv509r4_an_impl_for_the_handle_in_cell_rs_is_refused() {
    let text = source("src/wiring/index/cell.rs")
        + "
impl std::ops::Deref for super::SharedIndex {
    type Target = IndexCell;
    fn deref(&self) -> &IndexCell {
        &self.cell
    }
}
";
    assert!(
        cell_refused(&text),
        "`impl Deref for SharedIndex` in cell.rs passed the scan"
    );
}

/// `include!` is refused in `wiring/` only: outside it, a file the walkers never read (not `.rs`,
/// or under a `tests/` directory) becomes production code, with any port impl in it.
#[test]
fn adv509r4_include_outside_wiring_is_refused() {
    for target in ["revalidated.in", "tests/revalidated.rs"] {
        let text = source("src/commands/serve.rs") + &format!("\ninclude!(\"{target}\");\n");
        assert!(
            cli_refused("commands/serve.rs", &text),
            "`include!(\"{target}\")` outside wiring passed the scan"
        );
    }
}

/// `check_router_store` says `build_router` "builds no router elsewhere", but the router count is
/// checked only in `wiring/mod.rs`: any other CLI source may build one with its own store.
#[test]
fn adv509r4_a_router_built_outside_wiring_is_refused() {
    let text = source("src/commands/serve.rs")
        + "
pub(crate) fn other_router(store: Arc<dyn TokenStore>) {
    let _ = wardenlens_api::router_with_sessions(store);
}
";
    assert!(
        cli_refused("commands/serve.rs", &text),
        "a `wardenlens_api::router_with_sessions` call outside wiring/mod.rs passed the scan"
    );
}
