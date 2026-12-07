//! Adversary round 3 (#490): the per-method SEC-10 scan of `impl TokenStore for SharedIndex`.
//! `find` must take the pre-auth share and `find_authenticated` the authenticated share. Each test
//! feeds a variant of the real `wiring/index.rs` in which one method's real lookup is on the wrong
//! share, and expects `check_index_source` to reject it. Every variant compiles when applied to the
//! file (`Caller` and `cell` are in scope in `index.rs`, and `IndexCell::read` is `pub(super)`).

use super::*;

fn current() -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/wiring/index.rs")).unwrap()
}

fn rejected(text: &str) -> bool {
    let text = text.to_owned();
    std::panic::catch_unwind(move || check_index_source("wiring/index.rs", &text)).is_err()
}

const AUTH_CALL: &str = "self.read(move |index| index.find_token(&id))";
const PRE_CALL: &str = "self.read_preauth(move |index| index.find_token(&id))";

/// The real impl block, from its header to its closing brace.
fn token_impl(src: &str) -> &str {
    let start = src.find("impl TokenStore for SharedIndex {").unwrap();
    let len = src[start..].find("\n}\n").unwrap() + 2;
    &src[start..start + len]
}

const MAP: &str = "
            .await
            .map_err(|e| match e {
                RequestError::Unavailable => TokenStoreError::Unavailable,
                RequestError::Failed => TokenStoreError::Failed,
            })?
            .map_err(|_| TokenStoreError::Failed)";

/// Positive control: the real source passes, and each fixture string is found once.
#[test]
fn adv490r3_fixture_matches_the_real_source() {
    let src = current();
    assert_eq!(src.matches(AUTH_CALL).count(), 1);
    assert_eq!(src.matches(PRE_CALL).count(), 1);
    assert!(token_impl(&src).ends_with('}'));
    assert!(!rejected(&src));
}

/// `find_authenticated` calls the cell's own helper with `Caller::PreAuth`: the re-validation is
/// back on the 12 pre-auth permits (an unauthenticated flood starves it, the defect #490 fixes),
/// but the method still contains `.read(` and not `.read_preauth(`, so the scan accepts it.
#[test]
fn adv490r3_find_authenticated_through_the_cell_as_preauth_is_rejected() {
    let src = current();
    let evasive = src.replacen(
        AUTH_CALL,
        "self.cell.read(Caller::PreAuth, move |index| index.find_token(&id))",
        1,
    );
    assert_ne!(evasive, src);
    assert!(
        rejected(&evasive),
        "the scan accepts a re-validation on the pre-auth share via `cell.read(Caller::PreAuth`"
    );
}

/// The mirror for `find`: the unauthenticated lookup calls the cell with
/// `Caller::Authenticated` (the #420 regression: it can take the 4 reserved permits). A dead
/// `.read_preauth(` is not needed; the method simply lacks the helper, so this one is caught.
#[test]
fn adv490r3_find_through_the_cell_as_authenticated_is_rejected() {
    let src = current();
    let evasive = src.replacen(
        PRE_CALL,
        "self.cell.read(Caller::Authenticated, move |index| index.find_token(&id))",
        1,
    );
    assert_ne!(evasive, src);
    assert!(rejected(&evasive));
}

/// `find` "falls back" to the authenticated share when the pre-auth share is exhausted: exactly
/// the flood case, so an unauthenticated caller reaches the 4 reserved permits (#420). `find` is
/// only required to *contain* `.read_preauth(`; a `.read(` beside it is never refused.
#[test]
fn adv490r3_find_falling_back_to_the_authenticated_share_is_rejected() {
    let src = current();
    // Try the pre-auth share, then the authenticated one.
    let fallback = "match self.read_preauth(move |index| index.find_token(&id)).await {
            Err(RequestError::Unavailable) => self.read(move |index| index.find_token(&id)).await,
            other => other,
        }
            .map_err(|e| match e {
                RequestError::Unavailable => TokenStoreError::Unavailable,
                RequestError::Failed => TokenStoreError::Failed,
            })?
            .map_err(|_| TokenStoreError::Failed)";
    let original = format!("{PRE_CALL}{MAP}");
    assert_eq!(src.matches(&original).count(), 1, "fixture");
    let evasive = src.replacen(&original, fallback, 1);
    assert!(
        rejected(&evasive),
        "the scan accepts an unauthenticated `find` that falls back to the reserved permits"
    );
}

/// A nested `async fn` inside `find_authenticated` ends the scanned method early (the method runs
/// "to the next `asyncfn`"), so whatever the nested helper does is unseen. Here the re-validation
/// falls back to the pre-auth share through it.
#[test]
fn adv490r3_a_nested_async_fn_hides_the_preauth_share_in_find_authenticated() {
    let src = current();
    let original = format!("{AUTH_CALL}{MAP}");
    assert_eq!(src.matches(&original).count(), 1, "fixture");
    let evasive_body = "if let Ok(found) = self.read(move |index| index.find_token(&id)).await {
            return found.map_err(|_| TokenStoreError::Failed);
        }
        async fn retry(s: &SharedIndex, id: TokenId) -> Result<Option<TokenRecord>, TokenStoreError> {
            s.read_preauth(move |index| index.find_token(&id))
                .await
                .map_err(|_| TokenStoreError::Unavailable)?
                .map_err(|_| TokenStoreError::Failed)
        }
        retry(self, id).await";
    let evasive = src.replacen(&original, evasive_body, 1);
    assert_ne!(evasive, src);
    assert!(
        rejected(&evasive),
        "a nested `async fn` hides a `.read_preauth(` in `find_authenticated`"
    );
}

/// The full swap of round 2, hidden: `find_authenticated` comes first in the impl and holds a
/// nested `async fn find(..)` helper (its pre-auth fallback). `method("find")` locates the first
/// `fnfind(`, the nested helper, and sees its `.read_preauth(`; the real `find`, later, takes the
/// authenticated share (#420) and is never looked at.
#[test]
fn adv490r3_a_nested_fn_named_find_hides_a_full_swap() {
    let src = current();
    let imp = token_impl(&src);
    let evasive_impl = format!(
        "impl TokenStore for SharedIndex {{
    async fn find_authenticated(
        &self,
        id: &TokenId,
    ) -> Result<Option<TokenRecord>, TokenStoreError> {{
        let id = *id;
        if let Ok(found) = self.read(move |index| index.find_token(&id)).await {{
            return found.map_err(|_| TokenStoreError::Failed);
        }}
        async fn find(s: &SharedIndex, id: TokenId) -> Result<Option<TokenRecord>, TokenStoreError> {{
            s.read_preauth(move |index| index.find_token(&id))
                .await
                .map_err(|_| TokenStoreError::Unavailable)?
                .map_err(|_| TokenStoreError::Failed)
        }}
        find(self, id).await
    }}

    async fn find(&self, id: &TokenId) -> Result<Option<TokenRecord>, TokenStoreError> {{
        let id = *id;
        {AUTH_CALL}{MAP}
    }}
}}"
    );
    let evasive = src.replacen(imp, &evasive_impl, 1);
    assert_ne!(evasive, src);
    assert!(
        rejected(&evasive),
        "the scan accepts an unauthenticated `find` on the authenticated share"
    );
}

// ---- coverage: evasions the scan does catch ---------------------------------------------------

/// A doc comment, a line comment, a block comment or a string holding `.read_preauth(` does not
/// stand in for the call: `find` on the authenticated share is still refused.
#[test]
fn adv490r3_the_token_in_a_comment_or_string_does_not_satisfy_find() {
    let src = current();
    for decoy in [
        "/// Uses `.read_preauth(` (see ADR 0007).\n        ",
        "// .read_preauth(\n        ",
        "/* .read_preauth( */ ",
        "let _ = \".read_preauth(\";\n        ",
        "let _ = r#\".read_preauth(\"#;\n        ",
    ] {
        let evasive = src.replacen(PRE_CALL, &format!("{decoy}{AUTH_CALL}"), 1);
        assert_ne!(evasive, src);
        assert!(rejected(&evasive), "decoy {decoy:?}");
    }
}

/// `find_authenticated` delegating to `find` (an indirect helper call, the pre-auth share) is
/// refused, in each spelling.
#[test]
fn adv490r3_find_authenticated_delegating_to_find_is_rejected() {
    let src = current();
    let original = format!("{AUTH_CALL}{MAP}");
    for delegate in [
        "self.find(&id).await",
        "TokenStore::find(self, &id).await",
        "<Self as TokenStore>::find(self, &id).await",
        "Self::read_preauth(self, move |index| index.find_token(&id)).await.map_err(|_| TokenStoreError::Failed)?.map_err(|_| TokenStoreError::Failed)",
    ] {
        let evasive = src.replacen(&original, delegate, 1);
        assert_ne!(evasive, src);
        assert!(rejected(&evasive), "delegate {delegate:?}");
    }
}
