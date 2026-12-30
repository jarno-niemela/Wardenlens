//! #877 (ADR 0020 section 1): a login lasts while it is used. The cookie and its `Max-Age`, the one
//! route that sends it again, and what a use, a jumping clock and a logout in the same moment do.

use super::layer_293::{concrete, full_app, to};
use super::*;
use crate::access::{Access, ROUTES};

const SECOND: i64 = 1000;
const DAY: i64 = 86_400 * SECOND;
const D400: i64 = 400 * DAY;

/// A service with these limits and the user alice.
fn with_limits(limits: SessionLimits) -> Harness {
    let mut cfg = config(true, true, Environment::Production);
    cfg.limits = limits;
    let h = harness_with(Fake::default(), cfg);
    let hash = h.codec.hash(&SecretString::from(PW.to_owned())).unwrap();
    h.fake.add_user(1, "alice", &hash, Role::Viewer);
    h
}

fn limits(idle: u64, absolute: u64) -> SessionLimits {
    SessionLimits::new(idle, absolute).unwrap()
}

fn set_clock(h: &Harness, since_t0: i64) {
    let now = T0.checked_add(since_t0).unwrap();
    h.clock.0.store(now, Ordering::SeqCst);
}

async fn bootstrap(h: &Harness, l: &Login) -> Response<Body> {
    send(h, with_session(req(Method::GET, "/api/v1/session"), l)).await
}

/// `(last_seen, expires_at)` of the stored session, relative to `T0`.
fn times(h: &Harness) -> (i64, i64) {
    h.fake.with(|d| {
        let s = &d.sessions[0];
        let since = |t: UnixMs| t.as_i64().checked_sub(T0).unwrap();
        (since(s.last_seen), since(s.expires_at))
    })
}

fn cookie(l: &Login, max_age: i64) -> String {
    format!(
        "{COOKIE_NAME}={}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={max_age}",
        l.cookie_value
    )
}

/// ACCEPTANCE: with the defaults a login lasts 400 days from its last use, for as many years as
/// it is used, and the token and the id stay the same.
#[tokio::test]
async fn a_login_used_once_in_400_days_never_ends_and_keeps_its_id_and_token() {
    let h = with_limits(SessionLimits::DEFAULT);
    let resp = send(&h, login_req("alice", PW)).await;
    let first = set_cookies(&resp).remove(0);
    assert!(
        first.ends_with("; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=34560000"),
        "{first}"
    );
    let body = json_of(resp).await;
    assert_eq!(body["idle_expires_at_ms"], T0 + D400);
    // Without an absolute limit the field repeats the other one, so an old page can read it.
    assert_eq!(body["absolute_expires_at_ms"], T0 + D400);
    h.fake.with(|d| d.sessions.clear());

    let l = log_in(&h, "alice").await;
    let mut now = 0;
    for _ in 0..10 {
        now += D400 - 1;
        set_clock(&h, now);
        let resp = bootstrap(&h, &l).await;
        assert_eq!(resp.status(), StatusCode::OK, "{now}");
        assert_eq!(set_cookies(&resp), vec![cookie(&l, 34_560_000)]);
        let body = json_of(resp).await;
        assert_eq!(body["csrf_token"], l.csrf);
        assert_eq!(body["idle_expires_at_ms"], T0 + now + D400);
        assert_eq!(times(&h), (now, now + D400));
    }
    set_clock(&h, now + D400);
    assert_eq!(bootstrap(&h, &l).await.status(), StatusCode::UNAUTHORIZED);
}

/// `Max-Age` is the time left to the absolute limit, rounded up to a second and at most 400 days,
/// also when the clock jumped back behind the login.
#[tokio::test]
async fn the_max_age_is_the_time_left_to_the_absolute_limit() {
    let week = limits(604_800, 604_800);
    let longest = limits(34_560_000, 34_560_000);
    for (limits, now, max_age) in [
        (week, 0, 604_800),
        (week, 1, 604_800),
        (week, SECOND, 604_799),
        (week, 3 * DAY, 4 * 86_400),
        (week, 7 * DAY - 1, 1),
        (week, -DAY, 8 * 86_400),
        (longest, DAY, 399 * 86_400),
        (longest, -1, 34_560_000),
        (longest, -DAY, 34_560_000),
        // The idle limit is not in it: the server ends the session, the cookie may stay.
        (super::short_limits(), 0, 604_800),
        (SessionLimits::DEFAULT, 399 * DAY, 34_560_000),
        (self::limits(600, 0), 0, 34_560_000),
    ] {
        let h = with_limits(limits);
        let l = log_in(&h, "alice").await;
        set_clock(&h, now);
        let resp = bootstrap(&h, &l).await;
        assert_eq!(
            set_cookies(&resp),
            vec![cookie(&l, max_age)],
            "{limits:?} {now}"
        );
    }
}

/// ACCEPTANCE: the cookie is renewed by `GET /api/v1/session` and by no other route, over the
/// whole route table.
#[tokio::test]
async fn only_the_bootstrap_sends_the_cookie_again() {
    let mut renewed = Vec::new();
    for r in ROUTES.iter().filter(|r| r.access != Access::Public) {
        let h = with_limits(SessionLimits::DEFAULT);
        let app = full_app(&h, ROUTES);
        let l = log_in(&h, "alice").await;
        set_clock(&h, DAY);
        let resp = to(
            &app,
            unsafe_headers(req(r.method.clone(), concrete(r.path)), &l),
        )
        .await;
        assert_ne!(resp.status(), StatusCode::UNAUTHORIZED, "{}", r.path);
        if set_cookies(&resp).iter().any(|c| !c.contains("Max-Age=0")) {
            renewed.push((r.method.clone(), r.path));
        }
    }
    assert_eq!(renewed, vec![(Method::GET, "/api/v1/session")]);
}

/// Every other route is still a use: it moves both times, only without the cookie.
#[tokio::test]
async fn any_accepted_request_moves_the_end_and_a_refused_one_does_not() {
    let h = with_limits(SessionLimits::DEFAULT);
    let app = full_app(&h, ROUTES);
    let l = log_in(&h, "alice").await;
    set_clock(&h, DAY);
    // The CSRF rule is unchanged: without the token the logout is refused, and is no use.
    let logout = with_session(req(Method::DELETE, "/api/v1/session"), &l).h("origin", ORIGIN_OK);
    assert_eq!(to(&app, logout).await.status(), StatusCode::FORBIDDEN);
    assert_eq!(times(&h), (0, D400));
    let cameras = with_session(req(Method::GET, "/api/v1/cameras"), &l);
    assert_eq!(to(&app, cameras).await.status(), StatusCode::OK);
    assert_eq!(times(&h), (DAY, DAY + D400));
}

/// ACCEPTANCE: not written at every request: only when the last use is 60 s old.
#[tokio::test]
async fn both_times_move_at_60_seconds_and_not_a_millisecond_before() {
    let h = with_limits(limits(3600, 7200));
    let l = log_in(&h, "alice").await;
    let hour = 3600 * SECOND;
    set_clock(&h, 60 * SECOND - 1);
    bootstrap(&h, &l).await;
    assert_eq!(times(&h), (0, hour));
    assert_eq!(h.fake.with(|d| d.flushes), 0);
    set_clock(&h, 60 * SECOND);
    let body = json_of(bootstrap(&h, &l).await).await;
    assert_eq!(times(&h), (60 * SECOND, 60 * SECOND + hour));
    assert_eq!(h.fake.with(|d| d.flushes), 1);
    assert_eq!(body["idle_expires_at_ms"], T0 + 60 * SECOND + hour);
    assert_eq!(body["absolute_expires_at_ms"], T0 + 2 * hour);
    // Near the absolute limit both fields name it.
    set_clock(&h, hour);
    bootstrap(&h, &l).await;
    set_clock(&h, hour + 60 * SECOND);
    let body = json_of(bootstrap(&h, &l).await).await;
    assert_eq!(body["idle_expires_at_ms"], T0 + 2 * hour);
    assert_eq!(body["absolute_expires_at_ms"], T0 + 2 * hour);
}

/// A clock that jumps back does not move the times back, and the session goes on; one that jumps
/// past the end ends it; outside 2000 to 2099 the answer is `503` and the session stays.
#[tokio::test]
async fn a_clock_that_jumps_both_ways() {
    let h = with_limits(SessionLimits::DEFAULT);
    let l = log_in(&h, "alice").await;
    set_clock(&h, 10 * DAY);
    assert_eq!(bootstrap(&h, &l).await.status(), StatusCode::OK);
    let before = times(&h);
    set_clock(&h, -300 * DAY);
    assert_eq!(bootstrap(&h, &l).await.status(), StatusCode::OK);
    assert_eq!(times(&h), before);
    for outside in [0, UnixMs::MIN.as_i64() - 1, UnixMs::MAX.as_i64() + 1] {
        h.clock.0.store(outside, Ordering::SeqCst);
        let resp = bootstrap(&h, &l).await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE, "{outside}");
        assert_eq!(set_cookies(&resp), Vec::<String>::new(), "{outside}");
    }
    set_clock(&h, 410 * DAY);
    assert_eq!(bootstrap(&h, &l).await.status(), StatusCode::UNAUTHORIZED);
    // Back again: nothing brought it back or removed it meanwhile, so it still works.
    set_clock(&h, 11 * DAY);
    assert_eq!(bootstrap(&h, &l).await.status(), StatusCode::OK);
}

/// A new end after 2099 cannot be stored: the session keeps the end it has.
#[tokio::test]
async fn a_use_whose_end_would_be_past_2099_changes_nothing() {
    let h = with_limits(SessionLimits::DEFAULT);
    let l = log_in(&h, "alice").await;
    let last = UnixMs::MAX.as_i64();
    h.fake.with(|d| d.sessions[0].expires_at = UnixMs::MAX);
    h.clock.0.store(last - D400 + 1, Ordering::SeqCst);
    assert_eq!(bootstrap(&h, &l).await.status(), StatusCode::OK);
    assert_eq!(times(&h), (0, last - T0));
    h.clock.0.store(last - D400, Ordering::SeqCst);
    assert_eq!(bootstrap(&h, &l).await.status(), StatusCode::OK);
    assert_eq!(times(&h), (last - D400 - T0, last - T0));
}

/// A logout between the check and the write of the same request: the answer was allowed, but the
/// session stays deleted and the renewed cookie is a dead id.
#[tokio::test]
async fn a_renewal_that_meets_a_logout_does_not_bring_the_session_back() {
    let h = with_limits(SessionLimits::DEFAULT);
    let l = log_in(&h, "alice").await;
    set_clock(&h, DAY);
    h.fake.with(|d| d.ended_before_flush = true);
    let resp = bootstrap(&h, &l).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(h.fake.sessions(), 0);
    assert_eq!(bootstrap(&h, &l).await.status(), StatusCode::UNAUTHORIZED);
}

/// Two tabs that load at once keep one id, and both go on working.
#[tokio::test]
async fn two_tabs_renew_the_same_session() {
    let h = with_limits(SessionLimits::DEFAULT);
    let l = log_in(&h, "alice").await;
    set_clock(&h, DAY);
    let (a, b) = tokio::join!(bootstrap(&h, &l), bootstrap(&h, &l));
    for resp in [a, b] {
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(set_cookies(&resp), vec![cookie(&l, 34_560_000)]);
        assert_eq!(json_of(resp).await["csrf_token"], l.csrf);
    }
    assert_eq!(h.fake.sessions(), 1);
    set_clock(&h, 2 * DAY);
    assert_eq!(bootstrap(&h, &l).await.status(), StatusCode::OK);
}

/// A use that could not be stored is not reported as one: the body names the stored end.
#[tokio::test]
async fn a_failed_write_leaves_the_stored_end_in_the_answer() {
    let h = with_limits(SessionLimits::DEFAULT);
    let l = log_in(&h, "alice").await;
    h.fake.with(|d| d.fail_flush = true);
    set_clock(&h, DAY);
    let resp = bootstrap(&h, &l).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(json_of(resp).await["idle_expires_at_ms"], T0 + D400);
}
