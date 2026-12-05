//! The recordings download in the shared transfer mechanism (#395; ADR 0008 sections 4, 6 and 7):
//! the per-connection media budget, the per-principal cap, the credential re-validation, the stall
//! deadline through the connection handle and the slow-reader floor. Synthetic data only. Time is
//! the paused tokio clock; every wait is on a condition.

use tokio::task::JoinSet;

use super::*;
use crate::connection::ConnectionControl;
use crate::tests::transfer_support::{BIG, Conn, assert_cut_at, read_slowly, settle, until};
use crate::tests::{OUTAGE_FAILED, OUTAGE_NONE, OUTAGE_UNAVAILABLE};

fn shaped(f: impl FnOnce(&mut Limits)) -> Env {
    let mut limits = Limits {
        download_idle: IDLE,
        max_downloads: 32,
        max_downloads_per_principal: 16,
        ..LIMITS
    };
    f(&mut limits);
    env_with(FakeLister::default(), limits)
}

impl Env {
    async fn dl(&self, auth: &str, control: Option<&ConnectionControl>) -> Response<Body> {
        self.send(Method::GET, auth, control).await
    }

    async fn send(
        &self,
        method: Method,
        auth: &str,
        control: Option<&ConnectionControl>,
    ) -> Response<Body> {
        let mut req = Request::builder()
            .method(method)
            .uri("/api/v1/recordings/1/file");
        if !auth.is_empty() {
            req = req.header(header::AUTHORIZATION, auth);
        }
        let mut req = req.body(Body::empty()).unwrap();
        if let Some(c) = control {
            req.extensions_mut().insert(c.clone());
        }
        self.app.clone().oneshot(req).await.unwrap()
    }

    fn another_auth(&self) -> String {
        let token = Token::generate().unwrap();
        self.store.add(&token, false);
        format!("Bearer {}", token.expose())
    }
}

use axum::http::Method;

const BUDGETS: [u32; 3] = [3, 5, 12];

// ---- per-connection budget -----------------------------------------------------------------------

/// At the limit and one over: `budget` downloads on one connection are served, the next is `503
/// connection_busy` with `Retry-After: 5`, and it took no permit and opened nothing (the global
/// and per-principal caps equal the budget, so a leaked slot would refuse the next request).
#[tokio::test(start_paused = true)]
async fn the_budget_admits_budget_downloads_and_refuses_the_next_without_a_permit() {
    for budget in BUDGETS {
        let n = usize::try_from(budget).unwrap();
        let e = shaped(|l| {
            l.max_media_streams_per_connection = budget;
            l.max_downloads = n;
            l.max_downloads_per_principal = n;
        });
        e.files.put(1, Tier::Hot, &pattern(500_000));
        let conn = Conn::new();
        let mut held = Vec::new();
        for i in 0..budget {
            let resp = e.dl(&e.auth, Some(&conn.control)).await;
            assert_eq!(resp.status(), StatusCode::OK, "{budget}: download {i}");
            held.push(resp);
        }
        assert_eq!(e.files.open_handles(), n);
        for _ in 0..3 {
            let refused = e.dl(&e.auth, Some(&conn.control)).await;
            assert_eq!(
                refused.status(),
                StatusCode::SERVICE_UNAVAILABLE,
                "{budget}"
            );
            assert_eq!(
                header_str(refused.headers(), header::RETRY_AFTER),
                Some("5")
            );
            assert_eq!(body_string(refused).await, r#"{"error":"connection_busy"}"#);
        }
        assert_eq!(e.files.open_handles(), n, "a refusal opened a segment");
        // The refusals held nothing: freeing one place admits exactly one more.
        drop(held.pop());
        until(|| e.files.open_handles() == n - 1).await;
        let again = e.dl(&e.auth, Some(&conn.control)).await;
        assert_eq!(again.status(), StatusCode::OK, "{budget}: a slot leaked");
        held.push(again);
        assert_eq!(
            e.dl(&e.auth, Some(&conn.control)).await.status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
}

/// The budget is per connection, a body that is dropped (the peer reset the stream, or the
/// connection closed) gives its place back, and a request with no connection handle is not
/// counted.
#[tokio::test(start_paused = true)]
async fn the_guard_is_released_when_the_body_drops_and_another_connection_is_not_counted() {
    let e = shaped(|l| l.max_media_streams_per_connection = 3);
    e.files.put(1, Tier::Hot, &pattern(500_000));
    let (a, b) = (Conn::new(), Conn::new());
    let mut on_a = Vec::new();
    for _ in 0..3 {
        on_a.push(e.dl(&e.auth, Some(&a.control)).await);
    }
    assert_eq!(
        e.dl(&e.auth, Some(&a.control)).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    // Another connection has its own budget; no handle at all is not budgeted.
    let on_b = e.dl(&e.auth, Some(&b.control)).await;
    let bare = e.dl(&e.auth, None).await;
    assert_eq!(
        (on_b.status(), bare.status()),
        (StatusCode::OK, StatusCode::OK)
    );
    // A peer reset: the body is dropped after the first frame was taken.
    let mut first = on_a.remove(0);
    let _ = first.body_mut().frame().await.unwrap().unwrap();
    drop(first);
    let mut served = None;
    for _ in 0..10_000 {
        let resp = e.dl(&e.auth, Some(&a.control)).await;
        if resp.status() == StatusCode::OK {
            served = Some(resp);
            break;
        }
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        settle().await;
    }
    assert!(served.is_some(), "the dropped body kept its place");
    drop((on_a, on_b, bare));
}

/// Concurrent admission never exceeds the budget: 24 requests race for 5 places on one
/// connection (the interleaving of the tasks at their await points; the atomic word itself is
/// hammered by threads in `connection::media`); exactly 5 are served, the rest are
/// `connection_busy`.
#[tokio::test(start_paused = true)]
async fn concurrent_requests_never_take_more_than_the_budget() {
    let e = Arc::new(shaped(|l| l.max_media_streams_per_connection = 5));
    e.files.put(1, Tier::Hot, &pattern(500_000));
    let conn = Conn::new();
    let mut set = JoinSet::new();
    for _ in 0..24 {
        let (e, control) = (Arc::clone(&e), conn.control.clone());
        set.spawn(async move { e.dl(&e.auth, Some(&control)).await });
    }
    let mut served = Vec::new();
    let mut refused = 0;
    while let Some(done) = set.join_next().await {
        let resp = done.unwrap();
        match resp.status() {
            StatusCode::OK => served.push(resp),
            StatusCode::SERVICE_UNAVAILABLE => refused += 1,
            other => panic!("{other}"),
        }
    }
    assert_eq!((served.len(), refused), (5, 19));
}

// ---- per-principal cap ---------------------------------------------------------------------------

/// Limit and limit + 1 for every per-principal cap: `per` downloads are served, the next is `429`
/// with `Retry-After: 5` and opens nothing; another principal is still served; freeing one admits
/// the first principal again.
#[tokio::test(start_paused = true)]
async fn the_per_principal_cap_is_429_at_limit_plus_one_for_every_cap() {
    for per in [1usize, 2, 4, 16] {
        let e = shaped(|l| l.max_downloads_per_principal = per);
        e.files.put(1, Tier::Hot, &pattern(500_000));
        let mut held = Vec::new();
        for i in 0..per {
            let resp = e.dl(&e.auth, None).await;
            assert_eq!(resp.status(), StatusCode::OK, "{per}: download {i}");
            held.push(resp);
        }
        let refused = e.dl(&e.auth, None).await;
        assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS, "{per}");
        assert_eq!(
            header_str(refused.headers(), header::RETRY_AFTER),
            Some("5")
        );
        assert_eq!(e.files.open_handles(), per, "a refusal opened a segment");
        let other = e.dl(&e.another_auth(), None).await;
        assert_eq!(other.status(), StatusCode::OK, "{per}: another principal");
        drop(held.pop());
        until(|| e.files.open_handles() == per).await;
        assert_eq!(e.dl(&e.auth, None).await.status(), StatusCode::OK, "{per}");
        drop((held, other));
    }
}

/// The global cap is still `503` with `Retry-After: 5` (a principal under its own cap), and the
/// per-principal cap is checked first when both are reached.
#[tokio::test(start_paused = true)]
async fn the_global_cap_is_503_and_the_per_principal_cap_comes_first() {
    let e = shaped(|l| {
        l.max_downloads = 2;
        l.max_downloads_per_principal = 1;
    });
    e.files.put(1, Tier::Hot, &pattern(500_000));
    let (a, b) = (e.another_auth(), e.another_auth());
    let first = e.dl(&a, None).await;
    let second = e.dl(&b, None).await;
    assert_eq!(
        (first.status(), second.status()),
        (StatusCode::OK, StatusCode::OK)
    );
    // `a` holds its share and the service is full: the principal's answer wins.
    assert_eq!(e.dl(&a, None).await.status(), StatusCode::TOO_MANY_REQUESTS);
    // A third principal only meets the global cap.
    let third = e.dl(&e.another_auth(), None).await;
    assert_eq!(third.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(header_str(third.headers(), header::RETRY_AFTER), Some("5"));
}

// ---- credential re-validation --------------------------------------------------------------------

/// A definite revoke ends the body: truncated (an error, never a clean end), a true prefix, within
/// the period after the revoke, and the slot comes back.
#[tokio::test(start_paused = true)]
async fn a_revoked_credential_truncates_the_body_within_a_period() {
    let e = shaped(|_| {});
    let data = pattern(BIG);
    e.files.put(1, Tier::Hot, &data);
    let conn = Conn::new();
    let resp = e.dl(&e.auth, Some(&conn.control)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    e.store.revoke_all();
    let read = read_slowly(resp, |_| {}).await;
    assert!(read.failed, "a revoked download ends in an error");
    assert!(read.got.len() < data.len());
    assert_eq!(read.got, data[..read.got.len()], "a true prefix");
    assert!(
        read.elapsed >= Duration::from_secs(30),
        "{:?}",
        read.elapsed
    );
    assert!(read.elapsed < Duration::from_secs(45), "{:?}", read.elapsed);
    until(|| e.files.open_handles() == 0).await;
    // A revoke truncates this body; it does not take the whole connection down.
    settle().await;
    assert!(!conn.was_aborted(), "a revoke aborted the connection");
}

/// A store that fails or times out is not a revoke: two failed periods keep the body, and a
/// success resets the count, so two more later still keep it. Both kinds of failure.
#[tokio::test(start_paused = true)]
async fn failed_periods_keep_the_body_until_the_third_in_a_row() {
    for outage in [OUTAGE_FAILED, OUTAGE_UNAVAILABLE] {
        let e = shaped(|_| {});
        let data = pattern(BIG);
        e.files.put(1, Tier::Hot, &data);
        let resp = e.dl(&e.auth, None).await;
        // Failed periods at the ticks of 30 s and 60 s, a good one at 90 s, failed ones at 120 s and
        // 150 s, good again after.
        let windows = [(25u64, 65u64), (115, 155)];
        let store = Arc::clone(&e.store);
        let read = read_slowly(resp, move |t| {
            let s = t.as_secs();
            let bad = windows.iter().any(|(from, to)| (*from..*to).contains(&s));
            store.set_outage(if bad { outage } else { OUTAGE_NONE });
        })
        .await;
        assert!(
            !read.failed,
            "{outage}: two failed periods are not a revoke"
        );
        assert_eq!(read.got, data, "{outage}");
    }
}

/// The third failed period in a row aborts the connection (R9) and the body is truncated, in the
/// window of ADR 0007 section 9: not before 90 s from the lookup, and well before a fourth period.
#[tokio::test(start_paused = true)]
async fn the_third_failed_period_aborts_the_connection_and_truncates_the_body() {
    for outage in [OUTAGE_FAILED, OUTAGE_UNAVAILABLE] {
        let e = shaped(|_| {});
        let data = pattern(BIG);
        e.files.put(1, Tier::Hot, &data);
        let conn = Conn::new();
        let resp = e.dl(&e.auth, Some(&conn.control)).await;
        e.store.set_outage(outage);
        let read = read_slowly(resp, |_| {}).await;
        assert!(read.failed, "{outage}");
        assert!(read.got.len() < data.len());
        assert!(
            read.elapsed >= Duration::from_secs(90),
            "{outage}: {:?}",
            read.elapsed
        );
        // The third tick, the 5 s the pump waits for the connection to end, and the scheduling lag
        // of a reader that only yields at its own awaits.
        assert!(
            read.elapsed < Duration::from_secs(115),
            "{outage}: {:?}",
            read.elapsed
        );
        until(|| conn.was_aborted()).await;
    }
}

// ---- stall deadline and the floor ----------------------------------------------------------------

/// A chunk the client never takes aborts the connection (R9), and the slot is kept until the
/// connection has ended, so what the stalled body pins is not released before the slot is.
#[tokio::test(start_paused = true)]
async fn a_stalled_download_aborts_the_connection_and_holds_its_slot_until_it_ends() {
    let e = shaped(|_| {});
    e.files.put(1, Tier::Hot, &pattern(500_000));
    let mut conn = Conn::new();
    let resp = e.dl(&e.auth, Some(&conn.control)).await;
    advance_until(IDLE, || conn.was_aborted()).await;
    settle().await;
    assert_eq!(
        e.files.open_handles(),
        1,
        "released before the connection ended"
    );
    conn.end();
    until(|| e.files.open_handles() == 0).await;
    drop(resp);
}

/// With no connection handle (no accept loop) a stall still ends the pump, as before.
#[tokio::test(start_paused = true)]
async fn a_stalled_download_without_a_connection_handle_still_ends() {
    let e = shaped(|_| {});
    e.files.put(1, Tier::Hot, &pattern(500_000));
    let resp = e.dl(&e.auth, None).await;
    advance_until(IDLE, || e.files.open_handles() == 0).await;
    drop(resp);
}

/// The floor: in each 30 s window the reader must take 256 KiB. A reader taking a frame every 5 s
/// finishes; one taking a frame every 20 s or 29 s (each accepted byte would reset the 30 s idle
/// timeout for ever) has the connection aborted within two windows, and the slot comes back.
#[tokio::test(start_paused = true)]
async fn a_reader_below_the_floor_is_cut_and_one_above_it_is_not() {
    for (period, cut) in [(5u64, false), (20, true), (29, true)] {
        let e = shaped(|l| l.download_idle = Duration::from_secs(30));
        let data = pattern(4 * 1024 * 1024);
        e.files.put(1, Tier::Hot, &data);
        let conn = Conn::new();
        let mut resp = e.dl(&e.auth, Some(&conn.control)).await;
        let started = tokio::time::Instant::now();
        let mut got = 0usize;
        let mut failed = false;
        for _ in 0..200 {
            match resp.body_mut().frame().await {
                Some(Ok(f)) => got += f.into_data().unwrap().len(),
                Some(Err(_)) => {
                    failed = true;
                    break;
                }
                None => break,
            }
            // The pump's read lands before the clock moves: producer time is not the reader's.
            settle().await;
            tokio::time::advance(Duration::from_secs(period)).await;
        }
        assert_eq!(failed, cut, "period {period} s");
        if cut {
            until(|| conn.was_aborted()).await;
            assert!(got < data.len(), "period {period} s");
            // Two windows, the grace for the connection to end, and the reader's own pace.
            assert!(
                started.elapsed() <= Duration::from_secs(120),
                "{period} s: cut after {:?}",
                started.elapsed()
            );
            until(|| e.files.open_handles() == 0).await;
        } else {
            assert_eq!(got, data.len());
            assert!(!conn.was_aborted(), "period {period} s");
        }
    }
}

/// The maximum duration: a reader that keeps well above the floor is not cut a second before the
/// limit and is cut at it, and the slot comes back.
#[tokio::test(start_paused = true)]
async fn a_download_is_cut_at_its_maximum_duration_and_not_a_second_before() {
    let e = shaped(|l| {
        l.max_transfer = Duration::from_secs(100);
        l.download_idle = Duration::from_secs(30);
    });
    e.files.put(1, Tier::Hot, &pattern(BIG));
    let conn = Conn::new();
    let mut resp = e.dl(&e.auth, Some(&conn.control)).await;
    assert_cut_at(&mut resp, &conn, 100).await;
    drop(resp);
}

/// After the last chunk is queued the body's deadline is the idle timeout or the maximum duration,
/// whichever comes first: with a 10 s limit and a 30 s idle timeout a reader that stops one chunk
/// short is cut at 10 s.
#[tokio::test(start_paused = true)]
async fn a_stalled_last_chunk_is_cut_at_the_maximum_duration_when_that_comes_first() {
    let e = shaped(|l| {
        l.max_transfer = Duration::from_secs(10);
        l.download_idle = Duration::from_secs(30);
    });
    e.files.put(1, Tier::Hot, &pattern(3 * 64 * 1024));
    let conn = Conn::new();
    let mut resp = e.dl(&e.auth, Some(&conn.control)).await;
    for _ in 0..2 {
        let _ = resp.body_mut().frame().await.unwrap().unwrap();
    }
    settle().await;
    tokio::time::advance(Duration::from_secs(9)).await;
    settle().await;
    assert!(!conn.was_aborted(), "cut before the limit");
    tokio::time::advance(Duration::from_secs(1)).await;
    until(|| conn.was_aborted()).await;
    drop(resp);
}

// ---- HEAD ----------------------------------------------------------------------------------------

/// `HEAD` inherits the `GET` row (ADR 0009 section 6): the same `401` without a credential, and an
/// authorised one answers the headers and holds nothing once its body is dropped.
#[tokio::test(start_paused = true)]
async fn head_has_the_get_verdict_and_holds_no_slot_after_its_body_is_dropped() {
    let e = shaped(|l| {
        l.max_media_streams_per_connection = 3;
        l.max_downloads = 1;
        l.max_downloads_per_principal = 1;
    });
    e.files.put(1, Tier::Hot, &pattern(500_000));
    let conn = Conn::new();
    for method in [Method::GET, Method::HEAD] {
        let resp = e.send(method.clone(), "", Some(&conn.control)).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{method}");
        assert_eq!(e.files.open_handles(), 0);
    }
    for round in 0..4 {
        let resp = e.send(Method::HEAD, &e.auth, Some(&conn.control)).await;
        assert_eq!(resp.status(), StatusCode::OK, "round {round}");
        assert_eq!(
            header_str(resp.headers(), header::CONTENT_LENGTH),
            Some("500000")
        );
        drop(resp);
        until(|| e.files.open_handles() == 0).await;
    }
    // The one slot and the budget are free: a GET is served.
    assert_eq!(
        e.dl(&e.auth, Some(&conn.control)).await.status(),
        StatusCode::OK
    );
}
