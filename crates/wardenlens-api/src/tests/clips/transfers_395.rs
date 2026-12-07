//! Clips and recaps in the shared transfer mechanism (#395; ADR 0008 sections 4, 6, 7 and 11):
//! the per-connection media budget, their own permit class and per-principal cap, the credential
//! re-validation, the stall deadline and the slow-reader floor. Synthetic data only. Time is the
//! paused tokio clock; every wait is on a condition.

use super::*;
use crate::connection::ConnectionControl;
use crate::tests::transfer_support::{Conn, assert_cut_at, read_slowly, settle, until};
use crate::tests::{OUTAGE_FAILED, OUTAGE_NONE, OUTAGE_UNAVAILABLE};

/// The two routes that stream a clip.
#[derive(Debug, Clone, Copy)]
enum Route {
    Clip,
    Recap,
}

const ROUTES: [Route; 2] = [Route::Clip, Route::Recap];

fn shaped(f: impl FnOnce(&mut Limits)) -> Env {
    let mut limits = Limits {
        download_idle: IDLE,
        clip_max_concurrent: 12,
        clip_max_concurrent_per_principal: 12,
        ..LIMITS
    };
    f(&mut limits);
    let e = env_with(limits, ClipLimits::default(), true);
    // Long enough for a fragment of 300 kB each (about 900 kB in all) and an event to recap.
    e.put(1, Tier::Hot, T0, fat(3, 300_000), 3_000);
    e.closed(
        1,
        EventKind::Motion,
        T0 + 1_000,
        T0 + 2_900,
        EndReason::Stopped,
    );
    e
}

impl Env {
    async fn stream(
        &self,
        route: Route,
        auth: &str,
        control: Option<&ConnectionControl>,
    ) -> Response<Body> {
        let uri = match route {
            Route::Clip => format!(
                "/api/v1/cameras/cam-1/clip?from={}&to={}",
                rfc(T0),
                rfc(T0 + 3_000)
            ),
            Route::Recap => "/api/v1/cameras/cam-1/recap".to_owned(),
        };
        let mut req = Request::builder()
            .uri(uri)
            .header(header::AUTHORIZATION, auth)
            .body(Body::empty())
            .unwrap();
        if let Some(c) = control {
            req.extensions_mut().insert(c.clone());
        }
        self.app.clone().oneshot(req).await.unwrap()
    }

    async fn download(&self) -> Response<Body> {
        self.get("/api/v1/recordings/1/file").await
    }

    fn another_auth(&self) -> String {
        let token = Token::generate().unwrap();
        self.store.add(&token, false);
        format!("Bearer {}", token.expose())
    }
}

async fn error_text(resp: Response<Body>) -> String {
    body_string(resp).await
}

// ---- per-connection budget -----------------------------------------------------------------------

/// Clip and recap take one `MediaBudget::try_other` slot each: `budget` are served on one
/// connection, the next is `503 connection_busy` with `Retry-After: 5`, and it took no clip permit
/// and no download permit (the caps equal the budget, so a leaked slot would refuse the next one;
/// a download is still served).
#[tokio::test(start_paused = true)]
async fn clips_and_recaps_take_one_budget_place_and_the_next_is_connection_busy() {
    for route in ROUTES {
        for budget in [3u32, 5, 12] {
            let n = usize::try_from(budget).unwrap();
            let e = shaped(|l| {
                l.max_media_streams_per_connection = budget;
                l.clip_max_concurrent = n;
                l.clip_max_concurrent_per_principal = n;
                l.max_downloads = 1;
                l.max_downloads_per_principal = 1;
            });
            let conn = Conn::new();
            let mut held = Vec::new();
            for i in 0..budget {
                let resp = e.stream(route, &e.auth, Some(&conn.control)).await;
                assert_eq!(resp.status(), StatusCode::OK, "{route:?} {budget}: {i}");
                held.push(resp);
            }
            assert_eq!(e.files.open_handles(), n);
            for _ in 0..3 {
                let refused = e.stream(route, &e.auth, Some(&conn.control)).await;
                assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);
                assert_eq!(hdr(refused.headers(), "retry-after"), Some("5"));
                assert_eq!(error_text(refused).await, r#"{"error":"connection_busy"}"#);
            }
            assert_eq!(e.files.open_handles(), n, "a refusal opened a segment");
            // No download permit was taken either: the single download slot is free (this request
            // carries no connection handle, so the full budget of the clip connection is not in
            // its way).
            let mut dl = e.download().await;
            assert_eq!(dl.status(), StatusCode::OK, "{route:?} {budget}");
            let _ = dl.body_mut().frame().await;
            drop(dl);
            // Freeing one place admits exactly one more clip.
            drop(held.pop());
            until(|| e.files.open_handles() == n - 1).await;
            let again = e.stream(route, &e.auth, Some(&conn.control)).await;
            assert_eq!(again.status(), StatusCode::OK, "{route:?} {budget}: leaked");
            held.push(again);
            assert_eq!(
                e.stream(route, &e.auth, Some(&conn.control)).await.status(),
                StatusCode::SERVICE_UNAVAILABLE
            );
        }
    }
}

// ---- permit class and per-principal cap -------------------------------------------------------

/// Eight stalled clips (the largest `clip.max_concurrent`) do not make a download answer `503`, and
/// the ninth clip is refused with the clip answer.
#[tokio::test(start_paused = true)]
async fn eight_stalled_clips_do_not_refuse_a_download() {
    let e = shaped(|l| {
        l.clip_max_concurrent = 8;
        l.clip_max_concurrent_per_principal = 16;
        l.max_downloads = 8;
        l.max_downloads_per_principal = 8;
    });
    let held: Vec<_> = {
        let mut v = Vec::new();
        for _ in 0..8 {
            v.push(e.stream(Route::Clip, &e.auth, None).await);
        }
        v
    };
    assert!(held.iter().all(|r| r.status() == StatusCode::OK));
    let ninth = e.stream(Route::Clip, &e.auth, None).await;
    assert_eq!(ninth.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(hdr(ninth.headers(), "retry-after"), Some("5"));
    let dl = e.download().await;
    assert_eq!(
        dl.status(),
        StatusCode::OK,
        "a download was refused by clips"
    );
    drop((held, dl));
}

/// And the other way: a full set of downloads does not refuse a clip.
#[tokio::test(start_paused = true)]
async fn a_full_download_class_does_not_refuse_a_clip() {
    let e = shaped(|l| {
        l.max_downloads = 2;
        l.max_downloads_per_principal = 16;
    });
    let held = [e.download().await, e.download().await];
    assert_eq!(e.download().await.status(), StatusCode::SERVICE_UNAVAILABLE);
    let clip = e.stream(Route::Clip, &e.auth, None).await;
    assert_eq!(clip.status(), StatusCode::OK);
    drop((held, clip));
}

/// The per-principal clip cap for every value of its range: `per` served, the next `429` with
/// `Retry-After: 5` and no slot taken, another principal served.
#[tokio::test(start_paused = true)]
async fn the_per_principal_clip_cap_is_429_at_limit_plus_one() {
    for route in ROUTES {
        for per in [1usize, 2, 4] {
            let e = shaped(|l| l.clip_max_concurrent_per_principal = per);
            let mut held = Vec::new();
            for i in 0..per {
                let resp = e.stream(route, &e.auth, None).await;
                assert_eq!(resp.status(), StatusCode::OK, "{route:?} {per}: {i}");
                held.push(resp);
            }
            let refused = e.stream(route, &e.auth, None).await;
            assert_eq!(
                refused.status(),
                StatusCode::TOO_MANY_REQUESTS,
                "{route:?} {per}"
            );
            assert_eq!(hdr(refused.headers(), "retry-after"), Some("5"));
            assert_eq!(e.files.open_handles(), per, "a refusal opened a segment");
            let other = e.stream(route, &e.another_auth(), None).await;
            assert_eq!(
                other.status(),
                StatusCode::OK,
                "{route:?} {per}: another principal"
            );
            drop(held.pop());
            until(|| e.files.open_handles() == per).await;
            assert_eq!(
                e.stream(route, &e.auth, None).await.status(),
                StatusCode::OK,
                "{route:?} {per}: the refusal took a slot"
            );
            drop((held, other));
        }
    }
}

// ---- credential re-validation (ADR 0008 section 11) ------------------------------------------

/// A definite revoke truncates a clip or recap body (an error, never a clean end) within the
/// period; the slot comes back.
#[tokio::test(start_paused = true)]
async fn a_revoked_credential_truncates_a_clip_or_recap_body() {
    for route in ROUTES {
        let e = shaped(|_| {});
        // A clip long enough to outlive a 30 s period at 16 KiB/s.
        e.put(2, Tier::Hot, T0 + 10_000, fat(8, 300_000), 8_000);
        e.closed(
            2,
            EventKind::Motion,
            T0 + 11_000,
            T0 + 17_900,
            EndReason::Stopped,
        );
        let conn = Conn::new();
        let uri = match route {
            Route::Clip => format!(
                "/api/v1/cameras/cam-1/clip?from={}&to={}",
                rfc(T0 + 10_000),
                rfc(T0 + 18_000)
            ),
            Route::Recap => "/api/v1/cameras/cam-1/recap".to_owned(),
        };
        let mut req = Request::builder()
            .uri(uri)
            .header(header::AUTHORIZATION, &e.auth)
            .body(Body::empty())
            .unwrap();
        req.extensions_mut().insert(conn.control.clone());
        let resp = e.app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{route:?}");
        let declared: usize = hdr(resp.headers(), "content-length")
            .unwrap()
            .parse()
            .unwrap();
        e.store.revoke_all();
        let read = read_slowly(resp, |_| {}).await;
        assert!(read.failed, "{route:?}: a revoked clip ends in an error");
        assert!(read.got.len() < declared, "{route:?}");
        assert!(
            read.elapsed >= Duration::from_secs(30),
            "{route:?}: {:?}",
            read.elapsed
        );
        assert!(
            read.elapsed < Duration::from_secs(45),
            "{route:?}: {:?}",
            read.elapsed
        );
        until(|| e.files.open_handles() == 0).await;
        // A revoke truncates this body; it does not take the whole connection down.
        settle().await;
        assert!(
            !conn.was_aborted(),
            "{route:?}: a revoke aborted the connection"
        );
    }
}

/// A store that fails or times out keeps the clip for two periods; the third in a row aborts the
/// connection and truncates the body.
#[tokio::test(start_paused = true)]
async fn the_third_failed_period_aborts_a_clip() {
    for outage in [OUTAGE_FAILED, OUTAGE_UNAVAILABLE] {
        let e = shaped(|_| {});
        e.put(2, Tier::Hot, T0 + 10_000, fat(30, 300_000), 30_000);
        let conn = Conn::new();
        let uri = format!(
            "/api/v1/cameras/cam-1/clip?from={}&to={}",
            rfc(T0 + 10_000),
            rfc(T0 + 40_000)
        );
        let mut req = Request::builder()
            .uri(&uri)
            .header(header::AUTHORIZATION, &e.auth)
            .body(Body::empty())
            .unwrap();
        req.extensions_mut().insert(conn.control.clone());
        let resp = e.app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{outage}");
        e.store.set_outage(outage);
        let read = read_slowly(resp, |_| {}).await;
        assert!(read.failed, "{outage}");
        assert!(
            read.elapsed >= Duration::from_secs(90),
            "{outage}: {:?}",
            read.elapsed
        );
        assert!(
            read.elapsed < Duration::from_secs(115),
            "{outage}: {:?}",
            read.elapsed
        );
        until(|| conn.was_aborted()).await;
    }
}

/// Two failed periods, a good one and two more keep a clip whole: only three in a row end it.
#[tokio::test(start_paused = true)]
async fn failed_periods_that_are_not_consecutive_keep_the_clip() {
    let e = shaped(|_| {});
    // 30 fragments of 300 kB: 9 MB at 16 KiB/s is far more than the 180 s the windows need.
    e.put(2, Tier::Hot, T0 + 10_000, fat(30, 300_000), 30_000);
    let resp = e
        .get(&format!(
            "/api/v1/cameras/cam-1/clip?from={}&to={}",
            rfc(T0 + 10_000),
            rfc(T0 + 40_000)
        ))
        .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let windows = [(25u64, 65u64), (115, 155)];
    let store = Arc::clone(&e.store);
    let started = tokio::time::Instant::now();
    let read = read_slowly(resp, move |t| {
        let s = t.as_secs();
        let bad = windows.iter().any(|(from, to)| (*from..*to).contains(&s));
        store.set_outage(if bad { OUTAGE_FAILED } else { OUTAGE_NONE });
        // Enough to have crossed both windows, then stop reading: the point is made.
        if started.elapsed() > Duration::from_secs(200) {
            store.set_outage(OUTAGE_NONE);
        }
    })
    .await;
    assert!(!read.failed, "two failed periods are not a revoke");
    assert!(read.elapsed > Duration::from_secs(150));
}

// ---- stall deadline and the floor --------------------------------------------------------------

/// A clip chunk the client never takes aborts the connection (R9) and the clip's slot is kept until
/// the connection has ended.
#[tokio::test(start_paused = true)]
async fn a_stalled_clip_aborts_the_connection_and_holds_its_slot_until_it_ends() {
    let e = shaped(|_| {});
    let mut conn = Conn::new();
    let resp = e.stream(Route::Clip, &e.auth, Some(&conn.control)).await;
    assert_eq!(resp.status(), StatusCode::OK);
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

/// The floor for a clip: one frame every 29 s (each accepted chunk resets the 30 s idle timeout)
/// is cut within two windows; one every 5 s is not.
#[tokio::test(start_paused = true)]
async fn a_clip_reader_below_the_floor_is_cut() {
    for (period, cut) in [(5u64, false), (29, true)] {
        let e = shaped(|l| l.download_idle = Duration::from_secs(30));
        e.put(2, Tier::Hot, T0 + 10_000, fat(30, 300_000), 30_000);
        let conn = Conn::new();
        let uri = format!(
            "/api/v1/cameras/cam-1/clip?from={}&to={}",
            rfc(T0 + 10_000),
            rfc(T0 + 40_000)
        );
        let mut req = Request::builder()
            .uri(&uri)
            .header(header::AUTHORIZATION, &e.auth)
            .body(Body::empty())
            .unwrap();
        req.extensions_mut().insert(conn.control.clone());
        let mut resp = e.app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let started = tokio::time::Instant::now();
        let mut failed = false;
        // About 140 frames of 64 KiB in the 9 MB clip; the fast reader needs them all.
        for _ in 0..200 {
            match resp.body_mut().frame().await {
                Some(Ok(_)) => {}
                Some(Err(_)) => {
                    failed = true;
                    break;
                }
                None => break,
            }
            settle().await;
            tokio::time::advance(Duration::from_secs(period)).await;
            if !cut && started.elapsed() > Duration::from_secs(120) {
                break;
            }
        }
        assert_eq!(failed, cut, "period {period} s");
        if cut {
            until(|| conn.was_aborted()).await;
            assert!(
                started.elapsed() <= Duration::from_secs(120),
                "{:?}",
                started.elapsed()
            );
        } else {
            assert!(!conn.was_aborted(), "period {period} s");
        }
    }
}

/// The maximum duration for a clip: not cut a second before the limit, cut at it.
#[tokio::test(start_paused = true)]
async fn a_clip_is_cut_at_its_maximum_duration_and_not_a_second_before() {
    let e = shaped(|l| {
        l.max_transfer = Duration::from_secs(100);
        l.download_idle = Duration::from_secs(30);
    });
    e.put(2, Tier::Hot, T0 + 10_000, fat(30, 300_000), 30_000);
    let conn = Conn::new();
    let uri = format!(
        "/api/v1/cameras/cam-1/clip?from={}&to={}",
        rfc(T0 + 10_000),
        rfc(T0 + 40_000)
    );
    let mut req = Request::builder()
        .uri(&uri)
        .header(header::AUTHORIZATION, &e.auth)
        .body(Body::empty())
        .unwrap();
    req.extensions_mut().insert(conn.control.clone());
    let mut resp = e.app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_cut_at(&mut resp, &conn, 100).await;
    drop(resp);
}

// ---- documentation -----------------------------------------------------------------------------

/// The `503` of `/clip` and `/recap` names `connection_busy`, and the `429` is documented.
#[tokio::test]
async fn the_openapi_503_of_clip_and_recap_names_connection_busy() {
    let e = env();
    let doc: serde_json::Value =
        serde_json::from_str(&body_string(e.get("/api/v1/openapi.json").await).await).unwrap();
    for path in ["/api/v1/cameras/{id}/clip", "/api/v1/cameras/{id}/recap"] {
        let op = &doc["paths"][path]["get"]["responses"];
        let text = op["503"]["description"].as_str().unwrap();
        assert!(text.contains("connection_busy"), "{path}: {text}");
        assert!(op["429"].is_object(), "{path}");
    }
}
