//! Adversary round 1 (#410): attacks on the request-path helper that the author's tests do not
//! cover: a panicking closure, the permit wait exactly at the deadline (paused tokio time), the
//! route-level request-then-close loop over real loopback TCP with the authentication lookup on
//! the shared index, and the authentication semantics while the index is wedged.

use super::*;

/// The secret part of another token, put behind `id`: a well-formed token with a wrong secret.
fn wrong_secret_for(id: &TokenId) -> String {
    let other = Token::generate().unwrap().expose();
    let secret = other.splitn(3, '_').nth(2).unwrap().to_owned();
    format!("wl_{id}_{secret}")
}

fn index_router(fx: &Fixture) -> axum::Router {
    wardenlens_api::router(
        Arc::new(fx.index.clone()),
        Directory::new(Vec::new()),
        Links::default(),
        NoStorage,
        fx.index.clone(),
        NoFiles,
    )
}

/// A closure whose work panics (poisoning the index lock while it holds the guard) answers
/// `Failed`, gives its permit back, leaves no outstanding closure, and the next request is served.
#[tokio::test]
async fn a_panicking_closure_returns_its_permit_and_the_poisoned_lock_still_serves() {
    let fx = Fixture::new(spin);
    let r: Result<(), RequestError> = fx
        .index
        .read(|_| panic!("adversary: work panics under the guard"))
        .await;
    assert_eq!(r.err(), Some(RequestError::Failed));
    until("the permit returns", || fx.free_permits() == ADR_PERMITS).await;
    assert_eq!(fx.outstanding(), 0);
    assert!(fx.index.cell.is_poisoned(), "the panic poisoned the lock");
    assert!(
        list_once(&fx.index).await.is_ok(),
        "the request path recovers"
    );
    let id = *fx.token.id();
    assert!(
        TokenStore::find(&fx.index, &id).await.unwrap().is_some(),
        "the lookup recovers"
    );
    // The background lock recovers too.
    drop(fx.index.lock_background());
}

/// The permit wait is exact: one millisecond before the 2 s it still waits, at 2 s it answers
/// `Unavailable` (paused tokio time, no real waiting).
#[tokio::test(start_paused = true)]
async fn the_permit_wait_answers_unavailable_exactly_at_the_deadline() {
    let fx = Fixture::new(spin);
    let mut permits: Vec<_> = (0..ADR_PERMITS)
        .map(|_| fx.index.cell.permits().try_acquire_owned().unwrap())
        .collect();
    let index = fx.index.clone();
    let request = tokio::spawn(async move { list_once(&index).await });
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    tokio::time::advance(Duration::from_millis(1999)).await;
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(!request.is_finished(), "answered before the deadline");
    tokio::time::advance(MS).await;
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(request.is_finished(), "still waiting at the deadline");
    let r = request.await.unwrap();
    assert_eq!(r.err(), Some(SegmentListError::Unavailable));
    assert_eq!(fx.peak(), 0, "no closure started without a permit");
    // A permit freed after the deadline is not taken by the request that gave up.
    drop(permits.pop());
    assert_eq!(fx.free_permits(), 1);
}

/// One request needs a permit for the lookup and then one for the listing, never two at once:
/// with 15 of the 16 permits taken elsewhere it is still served.
#[tokio::test]
async fn one_free_permit_serves_a_request_that_needs_both_the_lookup_and_the_listing() {
    let fx = Fixture::new(spin);
    let _taken: Vec<_> = (0..ADR_PERMITS - 1)
        .map(|_| fx.index.cell.permits().try_acquire_owned().unwrap())
        .collect();
    let served = serve(index_router(&fx)).await;
    let (status, response) = served
        .get("/api/v1/recordings?camera=cam-a", &fx.token.expose())
        .await;
    assert_eq!(status, 200, "{response}");
    served.stop().await;
}

/// While the index is wedged, neither a good nor a wrong secret authenticates: both are `503`
/// with `Retry-After`, never `200`; once it is free, the wrong secret is `401` again.
#[tokio::test]
async fn a_wedged_index_never_authenticates_and_answers_503_not_401() {
    let step = |c: &Arc<FakeClock>| -> Arc<dyn Sleeper> { Arc::new(StepSleeper::new(c)) };
    let fx = Fixture::new(step);
    let served = serve(index_router(&fx)).await;
    let good = fx.token.expose();
    let bad = wrong_secret_for(fx.token.id());
    let held = fx.index.lock_background();
    for secret in [&good, &bad] {
        let (status, response) = served.get("/api/v1/recordings?camera=cam-a", secret).await;
        assert_eq!(status, 503, "{response}");
        assert!(response.contains("retry-after: 5"), "{response}");
    }
    drop(held);
    let (status, _) = served.get("/api/v1/recordings?camera=cam-a", &bad).await;
    assert_eq!(status, 401);
    let (status, _) = served.get("/api/v1/recordings?camera=cam-a", &good).await;
    assert_eq!(status, 200);
    served.stop().await;
    assert_eq!(fx.outstanding(), 0);
}

/// The ticket's test at the route level: the index lock is held, 300 real loopback connections
/// each send `GET /api/v1/recordings` (the lookup on the shared index, then the listing) and close
/// at once. The closures stay at most 16 and fall to 0 after the release.
#[tokio::test]
async fn three_hundred_closed_connections_on_the_recordings_route_leave_at_most_16_closures() {
    let fx = Fixture::new(spin);
    let served = serve(index_router(&fx)).await;
    let secret = fx.token.expose();
    let held = fx.index.lock_background();
    for _ in 0..300 {
        let mut s = TcpStream::connect(served.addr).await.unwrap();
        let req = format!(
            "GET /api/v1/recordings?camera=cam-a&limit=1000 HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {secret}\r\n\r\n"
        );
        s.write_all(req.as_bytes()).await.unwrap();
        drop(s);
        assert!(fx.outstanding() <= ADR_PERMITS, "{}", fx.outstanding());
    }
    // The authentication lookup is the pre-auth caller (#420: 4 of the 16 are reserved for
    // authenticated reads), so with the lock wedged it fills its 12 and no more.
    until("12 lookups wait for the lock", || {
        fx.outstanding() == ADR_PREAUTH_PERMITS
    })
    .await;
    assert_eq!(fx.peak(), ADR_PREAUTH_PERMITS);
    drop(held);
    until("the closures end", || fx.outstanding() == 0).await;
    until("the permits return", || fx.free_permits() == ADR_PERMITS).await;
    assert!(fx.peak() <= ADR_PERMITS);
    served.stop().await;
}
