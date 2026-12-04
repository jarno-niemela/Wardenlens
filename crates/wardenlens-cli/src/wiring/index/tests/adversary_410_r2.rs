//! Adversary round 2 (#410): the SEC-10 grep test (`check_index_source`) must reject realistic
//! regressions of `wiring/index.rs` that put a request-path index access back outside the
//! permit-and-timed-lock helper. Each test feeds a variant of the real source (one edit, each
//! variant compiles when applied to the file) and expects the check to reject it.

use super::*;

fn current() -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/wiring/index.rs")).unwrap()
}

/// The current `TokenStore` impl, verbatim (#490 added `find_authenticated`, the re-validation's
/// lookup on the authenticated share, to it: an input of this fixture, no expectation changed).
const TOKEN_IMPL: &str = "impl TokenStore for SharedIndex {
    async fn find(&self, id: &TokenId) -> Result<Option<TokenRecord>, TokenStoreError> {
        let id = *id;
        self.read_preauth(move |index| index.find_token(&id))
            .await
            .map_err(|e| match e {
                RequestError::Unavailable => TokenStoreError::Unavailable,
                RequestError::Failed => TokenStoreError::Failed,
            })?
            .map_err(|_| TokenStoreError::Failed)
    }

    /// The re-validation of an authenticated socket: the authenticated share of the permits (the
    /// 4 reserved included), so an unauthenticated flood cannot fail it (ADR 0007 section 9).
    async fn find_authenticated(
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
    }
}
";

fn rejected(text: &str) -> bool {
    let text = text.to_owned();
    std::panic::catch_unwind(move || check_index_source("wiring/index.rs", &text)).is_err()
}

fn replace_token_impl(src: &str, with: &str) -> String {
    assert!(src.contains(TOKEN_IMPL), "the fixture matches the source");
    src.replace(TOKEN_IMPL, with)
}

#[test]
fn the_current_source_passes_the_check() {
    assert!(!rejected(&current()));
}

/// The pre-fix shape (bare lock on the blocking pool, no permit, no deadline), with only the
/// UFCS form of `lock` and a turbofish on `spawn_blocking`.
#[test]
fn the_pre_fix_shape_with_ufcs_lock_and_turbofish_is_rejected() {
    let evasive = "impl TokenStore for SharedIndex {
    async fn find(&self, id: &TokenId) -> Result<Option<TokenRecord>, TokenStoreError> {
        let id = *id;
        let index = Arc::clone(&self.index);
        tokio::task::spawn_blocking::<_, _>(move || {
            Mutex::lock(&index)
                .unwrap_or_else(PoisonError::into_inner)
                .find_token(&id)
        })
        .await
        .map_err(|_| TokenStoreError::Failed)?
        .map_err(|_| TokenStoreError::Failed)
    }
}
";
    assert!(rejected(&replace_token_impl(&current(), evasive)));
}

/// The pre-fix call `self.lock_background().find_token(..)`, with the `TokenStore` impl moved to
/// sit between the `SegmentIndex` and `SegmentLister` impls (a pure reordering).
#[test]
fn the_bare_lock_in_a_token_impl_placed_before_the_lister_is_rejected() {
    let src = current();
    let evasive = "impl TokenStore for SharedIndex {
    async fn find(&self, id: &TokenId) -> Result<Option<TokenRecord>, TokenStoreError> {
        self.lock_background()
            .find_token(id)
            .map_err(|_| TokenStoreError::Failed)
    }
}

";
    let without = replace_token_impl(&src, "");
    let moved = without.replacen(
        "impl SegmentLister for SharedIndex",
        &format!("{evasive}impl SegmentLister for SharedIndex"),
        1,
    );
    assert!(rejected(&moved));
}

/// A second helper on one line (`fn ...` lines are exempt), called from the request path.
#[test]
fn a_one_line_second_helper_over_the_bare_lock_is_rejected() {
    let src = current().replacen(
        "    /// The one helper of every request-path index closure",
        "    fn quick(&self) -> MutexGuard<'_, Index> { self.lock_background() }\n\n    /// The one helper of every request-path index closure",
        1,
    );
    let evasive = "impl TokenStore for SharedIndex {
    async fn find(&self, id: &TokenId) -> Result<Option<TokenRecord>, TokenStoreError> {
        self.quick().find_token(id).map_err(|_| TokenStoreError::Failed)
    }
}
";
    assert!(rejected(&replace_token_impl(&src, evasive)));
}

/// A `try_lock` spin straight on `self.index` (no `.lock()`, no `spawn_blocking`).
#[test]
fn a_try_lock_on_the_index_in_the_request_path_is_rejected() {
    let evasive = "impl TokenStore for SharedIndex {
    async fn find(&self, id: &TokenId) -> Result<Option<TokenRecord>, TokenStoreError> {
        loop {
            if let Ok(guard) = self.index.try_lock() {
                return guard.find_token(id).map_err(|_| TokenStoreError::Failed);
            }
            tokio::task::yield_now().await;
        }
    }
}
";
    assert!(rejected(&replace_token_impl(&current(), evasive)));
}

/// The timed lock called directly with a fresh deadline: a `MutexGuard` without a permit.
#[test]
fn the_timed_lock_without_the_permit_is_rejected() {
    let evasive = "impl TokenStore for SharedIndex {
    async fn find(&self, id: &TokenId) -> Result<Option<TokenRecord>, TokenStoreError> {
        let clock = RealClock::new();
        let guard = lock_until(&self.index, READ_DEADLINE, &clock, &ThreadSleeper)
            .map_err(|_| TokenStoreError::Unavailable)?;
        guard.find_token(id).map_err(|_| TokenStoreError::Failed)
    }
}
";
    assert!(rejected(&replace_token_impl(&current(), evasive)));
}

/// Round 1's evasions, re-run against the current check: the verbatim pre-fix `find`.
#[test]
fn round_1_the_verbatim_pre_fix_find_is_rejected() {
    let evasive = "impl TokenStore for SharedIndex {
    async fn find(&self, id: &TokenId) -> Result<Option<TokenRecord>, TokenStoreError> {
        let id = *id;
        let index = Arc::clone(&self.index);
        tokio::task::spawn_blocking(move || index.lock().find_token(&id))
            .await
            .map_err(|_| TokenStoreError::Failed)?
            .map_err(|_| TokenStoreError::Failed)
    }
}
";
    assert!(rejected(&replace_token_impl(&current(), evasive)));
}

/// Round 1's evasions: the same with the call split over lines and the receiver renamed.
#[test]
fn round_1_the_split_line_renamed_pre_fix_find_is_rejected() {
    let evasive = "impl TokenStore for SharedIndex {
    async fn find(&self, id: &TokenId) -> Result<Option<TokenRecord>, TokenStoreError> {
        let id = *id;
        let db = Arc::clone(&self.index);
        tokio::task::spawn_blocking(move || {
            db
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .find_token(&id)
        })
        .await
        .map_err(|_| TokenStoreError::Failed)?
        .map_err(|_| TokenStoreError::Failed)
    }
}
";
    assert!(rejected(&replace_token_impl(&current(), evasive)));
}
