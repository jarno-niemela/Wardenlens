//! #447: the user and session ports on the request handle take the right permits. The lookups made
//! before the caller is known (the login's user scan, the session lookup by cookie) are the
//! pre-auth callers and cannot take the 4 reserved permits; the others are authenticated.

use wardenlens_core::auth_store::{SessionStore, UserStore};
use wardenlens_core::session::SessionDigest;
use wardenlens_core::user::UserId;

use super::*;

/// Holds the lock, floods the handle with `n` calls of `call`, and returns how many closures
/// are waiting for the lock once the count settles.
async fn flood<F, Fut>(fx: &Fixture, n: usize, call: F) -> (usize, Vec<tokio::task::JoinHandle<()>>)
where
    F: Fn(SharedIndex) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let tasks: Vec<_> = (0..n)
        .map(|_| tokio::spawn(call(fx.index.clone())))
        .collect();
    until("the closures wait for the lock", || {
        fx.outstanding() >= ADR_PREAUTH_PERMITS
    })
    .await;
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    (fx.outstanding(), tasks)
}

async fn finish(fx: &Fixture, tasks: Vec<tokio::task::JoinHandle<()>>) {
    for t in tasks {
        let _ = tokio::time::timeout(HANG, t).await.unwrap();
    }
    until("everything ends", || fx.outstanding() == 0).await;
}

/// The login's user scan and the cookie's session lookup are pre-auth: a flood of either holds
/// 12 closures and leaves the 4 reserved permits free.
#[tokio::test]
async fn the_login_scan_and_the_cookie_lookup_cannot_take_the_reserved_permits() {
    for which in ["users", "session"] {
        let fx = Fixture::new(spin);
        let held = fx.background.lock_background();
        let (waiting, tasks) = flood(&fx, 40, move |index| async move {
            if which == "users" {
                let _ = UserStore::list(&index).await;
            } else {
                let _ = SessionStore::find(&index, &SessionDigest::from_bytes([1; 32])).await;
            }
        })
        .await;
        assert_eq!(waiting, ADR_PREAUTH_PERMITS, "{which}");
        assert_eq!(fx.free_permits(), ADR_AUTH_RESERVE, "{which}: 4 stay free");
        drop(held);
        finish(&fx, tasks).await;
    }
}

/// Every other port call is authenticated: a flood holds all 16 permits.
#[tokio::test]
async fn the_authenticated_calls_may_take_every_permit() {
    let fx = Fixture::new(spin);
    let held = fx.background.lock_background();
    let id = UserId::new(1).unwrap();
    let (_, tasks) = flood(&fx, 40, move |index| async move {
        let _ = UserStore::find(&index, id).await;
    })
    .await;
    until("all 16 permits are in use", || {
        fx.outstanding() == ADR_PERMITS
    })
    .await;
    assert_eq!(fx.free_permits(), 0);
    drop(held);
    finish(&fx, tasks).await;
}
