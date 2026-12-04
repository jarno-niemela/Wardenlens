//! Adversary (#490): the event socket's 30 s re-validation of a bearer token is
//! `TokenStore::find` on this very `SharedIndex` (the router's store, see `wiring::router`). ADR
//! 0007 section 9 puts re-validation lookups **outside** the 16 lookup permits, and the
//! `revalidate.rs` module doc says so ("No permit here"). In production it takes the
//! **unauthenticated share** (the 12 of #420), so lookups an unauthenticated client can hold
//! starve an already-authenticated socket's re-validation, while an authenticated read still
//! finds one of the 4 reserved. Three such periods close every event socket `1011`.
//!
//! Fixed in #490 round 2: re-validation uses `find_authenticated` (the authenticated share), and
//! this test calls it.

use super::*;

/// An unauthenticated flood holds the 12 pre-auth permits (as 12 unknown-token lookups in flight
/// do). An authenticated read is served from the reserve; the socket's re-validation lookup of
/// its own, already-authenticated token must be served as well, not time out as `Unavailable`.
#[tokio::test(start_paused = true)]
async fn adv490_a_preauth_flood_does_not_starve_an_open_sockets_revalidation() {
    let fx = Fixture::new(spin);
    let pre = fx.index.cell.preauth_permits();
    let flood: Vec<_> = (0..ADR_PREAUTH_PERMITS)
        .map(|_| Arc::clone(&pre).try_acquire_owned().unwrap())
        .collect();
    assert_eq!(pre.available_permits(), 0);
    // An authenticated caller still gets a permit (the #420 reserve works).
    let r = tokio::time::timeout(HANG, fx.index.read(|_| 7)).await;
    assert_eq!(r.expect("hang guard"), Ok(7));
    // The re-validation's lookup: exactly what `AuthRevalidator::check` awaits for a token.
    let found = tokio::time::timeout(
        HANG,
        wardenlens_core::token_store::TokenStore::find_authenticated(&fx.index, fx.token.id()),
    )
    .await
    .expect("hang guard");
    drop(flood);
    assert!(
        matches!(found, Ok(Some(_))),
        "the re-validation of an authenticated socket was starved by the pre-auth flood: {found:?}"
    );
}
