//! The session side of the event socket's re-validation (ADR 0007 section 9, #490): whether a
//! session is still good, read without touching it.

use super::*;
use crate::auth::SessionAuth as _;
use crate::revalidation::{CheckError, Verdict};

async fn standing(h: &Harness, l: &Login) -> Result<Verdict, CheckError> {
    let id = SessionId::parse(&l.cookie_value).unwrap();
    h.svc.revalidate(&id).await
}

fn session_row(h: &Harness) -> SessionRecord {
    h.fake.with(|d| d.sessions[0].clone())
}

/// What to do to the harness after the login.
type Setup = fn(&Harness);

/// TEST-9: every standing a session can be in, and what the re-validation says.
#[tokio::test]
#[expect(clippy::too_many_lines, reason = "one table")]
async fn every_standing_of_a_session_has_its_verdict() {
    let idle = i64::try_from(short_limits().idle().as_millis()).unwrap();
    let cases: Vec<(&str, Setup, Result<Verdict, CheckError>)> = vec![
        ("a live session", |_| {}, Ok(Verdict::Valid)),
        (
            "the row is gone (logged out, evicted, revoked)",
            |h| {
                h.fake.with(|d| {
                    d.sessions.clear();
                });
            },
            Ok(Verdict::Revoked),
        ),
        (
            "its user is disabled",
            |h| {
                h.fake.with(|d| {
                    d.users[0].disabled = true;
                });
            },
            Ok(Verdict::Revoked),
        ),
        (
            "its user is deleted",
            |h| {
                h.fake.with(|d| {
                    d.users.clear();
                });
            },
            Ok(Verdict::Revoked),
        ),
        (
            "the session store is busy",
            |h| {
                h.fake
                    .with(|d| d.find_session_error = Some(AuthStoreError::Busy));
            },
            Err(CheckError::StoreBusy),
        ),
        (
            "the session store failed",
            |h| {
                h.fake
                    .with(|d| d.find_session_error = Some(AuthStoreError::Unavailable));
            },
            Err(CheckError::StoreFailed),
        ),
        (
            "the user store is busy",
            |h| {
                h.fake
                    .with(|d| d.find_user_error = Some(AuthStoreError::Busy));
            },
            Err(CheckError::StoreBusy),
        ),
        (
            "the user store failed",
            |h| {
                h.fake
                    .with(|d| d.find_user_error = Some(AuthStoreError::Unavailable));
            },
            Err(CheckError::StoreFailed),
        ),
    ];
    for (name, setup, expected) in cases {
        let h = harness();
        let l = log_in(&h, "alice").await;
        setup(&h);
        assert_eq!(standing(&h, &l).await, expected, "{name}");
    }
    // The idle limit, at the exact millisecond (the same rule as the layer).
    let h = harness();
    let l = log_in(&h, "alice").await;
    h.clock.0.fetch_add(idle - 1, Ordering::SeqCst);
    assert_eq!(
        standing(&h, &l).await,
        Ok(Verdict::Valid),
        "one ms before idle"
    );
    h.clock.0.fetch_add(1, Ordering::SeqCst);
    assert_eq!(standing(&h, &l).await, Ok(Verdict::Revoked), "idle");
    // The absolute limit: keep the session recently used so only it can end the session.
    let h = harness();
    let l = log_in(&h, "alice").await;
    let expires = T0 + 604_800_000;
    h.fake.with(|d| {
        d.sessions[0].last_seen = UnixMs::new(expires - 1).unwrap();
        d.sessions[0].expires_at = UnixMs::new(expires).unwrap();
    });
    h.clock.0.store(expires - 1, Ordering::SeqCst);
    assert_eq!(
        standing(&h, &l).await,
        Ok(Verdict::Valid),
        "one ms before absolute"
    );
    h.clock.0.store(expires, Ordering::SeqCst);
    assert_eq!(standing(&h, &l).await, Ok(Verdict::Revoked), "absolute");
}

/// Re-validating never advances `last_seen` and never writes: an open socket must not keep an
/// idle session alive.
#[tokio::test]
async fn revalidating_does_not_touch_the_session() {
    let h = harness();
    let l = log_in(&h, "alice").await;
    h.clock.0.fetch_add(120_000, Ordering::SeqCst);
    let before = session_row(&h).last_seen;
    let flushes = h.fake.with(|d| d.flushes);
    assert_eq!(standing(&h, &l).await, Ok(Verdict::Valid));
    assert_eq!(session_row(&h).last_seen, before);
    assert_eq!(h.fake.with(|d| d.flushes), flushes);
}

/// A user who is not the session's user does not count: the session of another user stays valid
/// when this user is disabled.
#[tokio::test]
async fn only_the_sessions_own_user_matters() {
    let h = harness();
    let l = log_in(&h, "alice").await;
    h.fake.with(|d| {
        let root = d
            .users
            .iter_mut()
            .find(|u| u.name.as_str() == "root")
            .unwrap();
        root.disabled = true;
    });
    assert_eq!(standing(&h, &l).await, Ok(Verdict::Valid));
}

/// What a session caller is looked up again by: its session id (the arm the token test does not
/// reach).
#[tokio::test]
async fn a_session_caller_is_looked_up_again_by_its_session_id() {
    use crate::auth::Caller;
    use crate::revalidation::Credential;
    let h = harness();
    let l = log_in(&h, "alice").await;
    let id = SessionId::parse(&l.cookie_value).unwrap();
    let authed = super::super::Authed {
        id: id.clone(),
        session: session_row(&h),
        user: h.fake.with(|d| d.users[0].clone()),
        now: UnixMs::new(T0).unwrap(),
    };
    let Credential::Session(got) = Caller::Session(authed).credential() else {
        panic!("a session caller is re-validated by its session id");
    };
    assert!(got.ct_eq(&id));
}

/// ADR 0007 section 9: a re-validation asks the store through the authenticated share
/// (`find_authenticated`), never through the pre-auth `find` that a cookie's first lookup uses.
#[tokio::test]
async fn a_revalidation_asks_the_session_store_through_the_authenticated_share() {
    let h = harness();
    let l = log_in(&h, "alice").await;
    let (plain, authed) = h.fake.with(|d| (d.plain_finds, d.authenticated_finds));
    assert_eq!(standing(&h, &l).await, Ok(Verdict::Valid));
    let (plain_after, authed_after) = h.fake.with(|d| (d.plain_finds, d.authenticated_finds));
    assert_eq!(
        plain_after, plain,
        "a re-validation used the pre-auth lookup"
    );
    assert_eq!(authed_after, authed + 1);
}
