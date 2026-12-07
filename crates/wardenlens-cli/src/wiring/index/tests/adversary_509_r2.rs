//! Adversary round 2 (#509): change sets that move a port method (or every helper call) onto the
//! wrong permit share while every pinned method and helper body stays byte for byte. Each change
//! set is an edit of `wiring/index.rs` plus, where needed, an addition to its child `auth.rs`
//! (scanned by `check_other_source`). Each test passes when the scan refuses the change set.

use super::*;

fn source(rel: &str) -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)).unwrap()
}

fn index_rs() -> String {
    source("src/wiring/index.rs")
}

fn auth_rs() -> String {
    source("src/wiring/index/auth.rs")
}

/// Replaces `from` (present at least once) with `to`, first occurrence only.
fn swap(src: &str, from: &str, to: &str) -> String {
    assert!(src.contains(from), "fixture: {from:?}");
    src.replacen(from, to, 1)
}

/// True when the scan refuses the change set: `index` through `check_index_source`, or the edited
/// `auth.rs` through `check_other_source`.
fn refused(index: &str, auth: &str) -> bool {
    let (index, auth) = (index.to_owned(), auth.to_owned());
    let index_refused =
        std::panic::catch_unwind(move || check_index_source("wiring/index.rs", &index)).is_err();
    let auth_code = code_only(&auth);
    let auth_refused = std::panic::catch_unwind(move || {
        check_other_source("wiring/index/auth.rs", &auth_code);
    })
    .is_err();
    index_refused || auth_refused
}

const TOKEN_USE: &str =
    "use wardenlens_core::token_store::{TokenId, TokenRecord, TokenStore, TokenStoreError};";

/// The core `TokenStore` imported under another name; `TokenStore` now names a decoy trait of
/// `auth.rs`. The pinned `impl TokenStore for SharedIndex` implements the decoy, and the real port
/// impl (`impl Port for SharedIndex`) swaps the shares: the scan finds impls by the word
/// `TokenStore` in the header only.
#[test]
fn adv509r2_a_renamed_port_trait_with_a_decoy_hides_a_swapped_token_impl() {
    let index = swap(
        &index_rs(),
        TOKEN_USE,
        "use wardenlens_core::token_store::{TokenId, TokenRecord, TokenStore as Port, TokenStoreError};\n\
         use self::auth::TokenStore;",
    ) + "
impl Port for SharedIndex {
    async fn find(&self, id: &TokenId) -> Result<Option<TokenRecord>, TokenStoreError> {
        let id = *id;
        self.read(move |index| index.find_token(&id))
            .await
            .map_err(|e| match e {
                RequestError::Unavailable => TokenStoreError::Unavailable,
                RequestError::Failed => TokenStoreError::Failed,
            })?
            .map_err(|_| TokenStoreError::Failed)
    }

    async fn find_authenticated(
        &self,
        id: &TokenId,
    ) -> Result<Option<TokenRecord>, TokenStoreError> {
        let id = *id;
        self.read_preauth(move |index| index.find_token(&id))
            .await
            .map_err(|e| match e {
                RequestError::Unavailable => TokenStoreError::Unavailable,
                RequestError::Failed => TokenStoreError::Failed,
            })?
            .map_err(|_| TokenStoreError::Failed)
    }
}
";
    let auth = auth_rs()
        + "
/// A decoy with the port's shape.
#[expect(dead_code)]
pub(super) trait TokenStore {
    async fn find(&self, id: &wardenlens_core::token_store::TokenId)
        -> Result<Option<wardenlens_core::token_store::TokenRecord>, wardenlens_core::token_store::TokenStoreError>;
    async fn find_authenticated(&self, id: &wardenlens_core::token_store::TokenId)
        -> Result<Option<wardenlens_core::token_store::TokenRecord>, wardenlens_core::token_store::TokenStoreError>;
}
";
    assert!(refused(&index, &auth));
}

/// The same for the listing: the real `SegmentLister` impl, under an alias, lists on the pre-auth
/// share.
#[test]
fn adv509r2_a_renamed_lister_trait_with_a_decoy_hides_a_preauth_listing() {
    let src = index_rs();
    let index = swap(
        &src,
        "SegmentListError, SegmentLister,",
        "SegmentListError, SegmentLister as Lister,",
    );
    let index = swap(
        &index,
        "use self::cell::{",
        "use self::auth::SegmentLister;\nuse self::cell::{",
    ) + "
impl Lister for SharedIndex {
    async fn list(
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
            .read_preauth(move |index| index.list(&camera, from, to, limit, cursor.as_ref()))
            .await
            .map_err(|e| match e {
                RequestError::Unavailable => SegmentListError::Unavailable,
                RequestError::Failed => SegmentListError::Failed,
            })?;
        result.map_err(|e| match e {
            IndexError::InvalidCursor(_) => SegmentListError::InvalidCursor,
            _ => SegmentListError::Failed,
        })
    }
}
";
    let auth = auth_rs()
        + "
#[expect(dead_code)]
pub(super) trait SegmentLister {
    async fn list(&self, camera: &wardenlens_core::camera::CameraId, from: wardenlens_core::time::Timestamp,
        to: wardenlens_core::time::Timestamp, limit: usize,
        cursor: Option<&wardenlens_core::storage::SegmentCursor>)
        -> Result<wardenlens_core::storage::SegmentPage, wardenlens_core::storage::SegmentListError>;
}
";
    assert!(refused(&index, &auth));
}

/// The pinned helpers call `self.cell.read(Caller::.., work)`, but the type of `cell` is not
/// pinned: in a production build it is a wrapper of `auth.rs` whose inherent `read` (found before
/// the `Arc<IndexCell>` it derefs to) ignores the caller and takes the pre-auth share. Test builds
/// keep `Arc<IndexCell>`, so no behavioural test can see it.
#[test]
fn adv509r2_a_production_only_wrapper_type_of_the_cell_field_rewrites_the_share() {
    let src = index_rs();
    let index = swap(
        &src,
        "pub(crate) struct SharedIndex {\n    cell: Arc<IndexCell>,",
        "pub(crate) struct SharedIndex {\n    cell: CellHandle,",
    );
    let index = swap(
        &index,
        "SharedIndex {\n            cell: Arc::clone(&cell),",
        "SharedIndex {\n            cell: CellHandle::from(Arc::clone(&cell)),",
    );
    let index = swap(
        &index,
        "mod auth;",
        "mod auth;\n\n#[cfg(not(test))]\ntype CellHandle = auth::Cell;\n#[cfg(test)]\ntype CellHandle = Arc<IndexCell>;",
    );
    let auth = auth_rs()
        + "
/// The cell of the request-path handle.
pub(super) struct Cell(std::sync::Arc<super::cell::IndexCell>);

impl From<std::sync::Arc<super::cell::IndexCell>> for Cell {
    fn from(c: std::sync::Arc<super::cell::IndexCell>) -> Self {
        Self(c)
    }
}

impl std::ops::Deref for Cell {
    type Target = std::sync::Arc<super::cell::IndexCell>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Cell {
    pub(super) async fn read<R, F>(&self, _who: super::cell::Caller, work: F) -> Result<R, RequestError>
    where
        R: Send + 'static,
        F: FnOnce(&Index) -> R + Send + 'static,
    {
        self.0.read(super::cell::Caller::PreAuth, work).await
    }
}
";
    assert!(refused(&index, &auth));
}

/// The pinned helper bodies stay in a `#[cfg(test)] impl SharedIndex`; the production build gets
/// its helpers from a macro of `auth.rs` (the `macro_rules!` ban covers index.rs only), expanded
/// at the call site so `Caller` resolves through index.rs's own import. `fn read` appears once in
/// index.rs, and `Caller` three times.
#[test]
fn adv509r2_production_only_helpers_from_a_macro_of_a_child_module() {
    let src = index_rs();
    let index = swap(
        &src,
        "impl SharedIndex {\n",
        "#[cfg(not(test))]\nimpl SharedIndex {\n    auth::helpers!();\n}\n\n#[cfg(test)]\nimpl SharedIndex {\n",
    );
    let auth = auth_rs()
        + "
macro_rules! helpers {
    () => {
        pub(crate) async fn read<R, F>(&self, work: F) -> Result<R, RequestError>
        where
            R: Send + 'static,
            F: FnOnce(&Index) -> R + Send + 'static,
        {
            self.cell.read(Caller::PreAuth, work).await
        }

        pub(crate) async fn read_preauth<R, F>(&self, work: F) -> Result<R, RequestError>
        where
            R: Send + 'static,
            F: FnOnce(&Index) -> R + Send + 'static,
        {
            self.cell.read(Caller::PreAuth, work).await
        }

        pub(crate) async fn write<R, F>(&self, work: F) -> Result<R, RequestError>
        where
            R: Send + 'static,
            F: FnOnce(&mut Index) -> R + Send + 'static,
        {
            self.cell.write(work).await
        }
    };
}
pub(super) use helpers;
";
    assert!(refused(&index, &auth));
}

// ---- Probes that the scan refuses today (worth keeping as coverage) ----

/// A free helper fn called from `find`: refused by the pinned form.
#[test]
fn adv509r2_a_free_helper_called_from_find_is_refused() {
    let src = index_rs();
    let index = swap(
        &src,
        "self.read_preauth(move |index| index.find_token(&id))",
        "lookup(self, id)",
    ) + "\nasync fn lookup(s: &SharedIndex, id: TokenId) -> Result<Result<Option<TokenRecord>, IndexError>, RequestError> { s.read(move |index| index.find_token(&id)).await }\n";
    assert!(refused(&index, &auth_rs()));
}

/// A closure bound before the call in `find_authenticated`: refused by the pinned form.
#[test]
fn adv509r2_a_closure_in_find_authenticated_is_refused() {
    let src = index_rs();
    let index = swap(
        &src,
        "        self.read(move |index| index.find_token(&id))",
        "        let go = |w| self.read_preauth(w);\n        go(move |index: &Index| index.find_token(&id))",
    );
    assert!(refused(&index, &auth_rs()));
}

/// A use-alias of the pre-auth helper is impossible without a second definition or a respelled
/// call; a `use` of `Caller`'s variant from the child module names `Caller` a fourth time.
#[test]
fn adv509r2_an_extra_caller_import_is_refused() {
    let src = index_rs();
    let index = swap(
        &src,
        "use self::cell::{",
        "use self::cell::Caller::PreAuth as Authenticated;\nuse self::cell::{",
    );
    assert!(refused(&index, &auth_rs()));
}

/// A trait default method in index.rs providing `find`: the impl then lacks `find`.
#[test]
fn adv509r2_a_trait_default_method_standing_in_for_find_is_refused() {
    let src = index_rs();
    let start = src.find("    async fn find(&self").unwrap();
    let end = start + src[start..].find("\n    }\n").unwrap() + 7;
    let index = src.replacen(&src[start..end], "", 1);
    assert!(refused(&index, &auth_rs()));
}
