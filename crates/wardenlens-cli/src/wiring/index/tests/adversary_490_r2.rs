//! Adversary round 2 (#490): `impl TokenStore for SharedIndex` now has two methods, the pre-auth
//! `find` and the re-validation's `find_authenticated`. The SEC-10 scan (`check_index_source`)
//! asked only that the impl's body contains `.read_preauth(` somewhere (it now checks each method
//! on its own, see round 3); these variants of the real source probe whether it pins which lookup
//! is the pre-auth one.

use super::*;

fn current() -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/wiring/index.rs")).unwrap()
}

fn rejected(text: &str) -> bool {
    let text = text.to_owned();
    std::panic::catch_unwind(move || check_index_source("wiring/index.rs", &text)).is_err()
}

const FIND_PREAUTH: &str =
    "        let id = *id;\n        self.read_preauth(move |index| index.find_token(&id))";
const FIND_AUTH: &str =
    "        let id = *id;\n        self.read(move |index| index.find_token(&id))";

/// The #420 regression, hidden by the new method: the unauthenticated `find` takes the
/// authenticated share (the 4 reserved permits) and the re-validation takes the pre-auth one.
/// The impl body still contains `.read_preauth(`, so a body-wide `contains` cannot see the swap.
#[test]
fn adv490r2_swapping_the_two_shares_in_the_token_impl_is_rejected() {
    let src = current();
    assert_eq!(src.matches(FIND_PREAUTH).count(), 1, "fixture: find");
    assert_eq!(
        src.matches(FIND_AUTH).count(),
        1,
        "fixture: find_authenticated"
    );
    let swapped = src
        .replacen(FIND_PREAUTH, "@@PRE@@", 1)
        .replacen(FIND_AUTH, FIND_PREAUTH, 1)
        .replacen("@@PRE@@", FIND_AUTH, 1);
    assert_ne!(swapped, src);
    assert!(
        rejected(&swapped),
        "the scan accepts an unauthenticated `find` on the authenticated share"
    );
}

/// The re-validation's lookup through the bare lock (the new method is request-path too).
#[test]
fn adv490r2_a_bare_lock_in_find_authenticated_is_rejected() {
    let src = current();
    let evasive = src.replacen(
        "        self.read(move |index| index.find_token(&id))\n            .await",
        "        std::future::ready(Ok(self.lock_background().find_token(&id)))\n            .await",
        1,
    );
    assert_ne!(evasive, src);
    assert!(rejected(&evasive));
}

/// The re-validation's lookup as a `try_lock` spin straight on the index.
#[test]
fn adv490r2_a_try_lock_in_find_authenticated_is_rejected() {
    let src = current();
    let evasive = src.replacen(
        "        self.read(move |index| index.find_token(&id))\n            .await",
        "        std::future::ready(Ok(self.index.try_lock().unwrap().find_token(&id)))\n            .await",
        1,
    );
    assert_ne!(evasive, src);
    assert!(rejected(&evasive));
}
