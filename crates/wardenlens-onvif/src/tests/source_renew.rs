//! The `PullPoint` source: the lifetime the camera granted, early empty replies and the failure
//! classification (task #314).

use std::sync::atomic::Ordering;
use std::time::Duration;

use super::client::cred;
use super::server::{Reply, ok};
use super::source_rig::*;
use crate::{EARLY_EMPTY_LIMIT, EARLY_EMPTY_MS};
use wardenlens_core::events::SourceItem;

// ---- the lifetime the camera granted ----

/// (name, `CurrentTime`, `TerminationTime`, the renewal interval in ms).
const GRANTS: [(&str, &str, &str, u64); 13] = [
    (
        "10 s",
        "2001-02-03T04:05:06Z",
        "2001-02-03T04:05:16Z",
        5_000,
    ),
    ("4 s", "2001-02-03T04:05:06Z", "2001-02-03T04:05:10Z", 2_000),
    (
        "2 s hits the floor",
        "2001-02-03T04:05:06Z",
        "2001-02-03T04:05:08Z",
        1_000,
    ),
    (
        "1 s below the floor",
        "2001-02-03T04:05:06Z",
        "2001-02-03T04:05:07Z",
        1_000,
    ),
    (
        "60 s as asked",
        "2001-02-03T04:05:06Z",
        "2001-02-03T04:06:06Z",
        30_000,
    ),
    (
        "1 h is capped",
        "2001-02-03T04:05:06Z",
        "2001-02-03T05:05:06Z",
        30_000,
    ),
    (
        "another day, camera clock far off",
        "2031-12-31T23:59:50Z",
        "2032-01-01T00:00:10Z",
        10_000,
    ),
    (
        "termination before current",
        "2001-02-03T04:05:16Z",
        "2001-02-03T04:05:06Z",
        30_000,
    ),
    (
        "termination equal",
        "2001-02-03T04:05:06Z",
        "2001-02-03T04:05:06Z",
        30_000,
    ),
    (
        "over 24 h",
        "2001-02-03T04:05:06Z",
        "2001-02-04T04:05:07Z",
        30_000,
    ),
    ("not a time", "2001-02-03T04:05:06Z", "soon", 30_000),
    (
        "no such month",
        "2001-13-03T04:05:06Z",
        "2001-13-03T04:05:16Z",
        30_000,
    ),
    (
        "an offset instead of Z",
        "2001-02-03T04:05:06+00:00",
        "2001-02-03T04:05:16+00:00",
        30_000,
    ),
];

fn renew_at(r: &Rig, ms: u64) {
    r.set(WALL0, MONO0 + ms);
}

#[test]
fn the_renewal_interval_follows_the_granted_lifetime() {
    paused(async {
        for (name, current, termination, interval) in GRANTS {
            let mut r = rig().await;
            r.queue(
                vec![create_with_times(current, termination)],
                vec![pull(&[motion("true")]), pull(&[motion("true")])],
                vec![renewed()],
            );
            r.item().await;
            renew_at(&r, interval - 1);
            r.item().await;
            assert_eq!(r.actions(), ["create", "pull"], "{name}: renewed early");
            renew_at(&r, interval);
            r.item().await;
            assert_eq!(
                r.actions(),
                ["create", "pull", "renew", "pull"],
                "{name}: not renewed at {interval} ms"
            );
        }
    });
}

#[test]
fn a_missing_lifetime_falls_back_to_half_of_the_requested_sixty_seconds() {
    paused(async {
        let mut r = rig().await;
        r.queue(
            vec![create_good()],
            vec![pull(&[motion("true")]), pull(&[motion("true")])],
            vec![renewed()],
        );
        r.item().await;
        renew_at(&r, 29_999);
        r.item().await;
        renew_at(&r, 30_000);
        r.item().await;
        assert_eq!(r.actions(), ["create", "pull", "renew", "pull"]);
    });
}

/// The renew reply's own grant replaces the creation's, and a reply without one the fallback.
#[test]
fn the_renew_reply_sets_the_next_interval() {
    paused(async {
        let replies = [
            (
                "10 s grant",
                "<wsnt:TerminationTime>2001-02-03T04:05:16Z</wsnt:TerminationTime><wsnt:CurrentTime>2001-02-03T04:05:06Z</wsnt:CurrentTime>",
                5_000_u64,
            ),
            ("no times", "", 30_000),
        ];
        for (name, inner, interval) in replies {
            let mut r = rig().await;
            let renewed_with = ok(&env(&format!(
                "<wsnt:RenewResponse>{inner}</wsnt:RenewResponse>"
            )));
            r.queue(
                vec![create_good()],
                (0..4).map(|_| pull(&[motion("true")])).collect(),
                vec![renewed_with, renewed()],
            );
            r.item().await;
            renew_at(&r, 30_000);
            r.item().await; // renew, then pull
            renew_at(&r, 30_000 + interval - 1);
            r.item().await;
            renew_at(&r, 30_000 + interval);
            r.item().await;
            assert_eq!(
                r.actions(),
                ["create", "renew", "pull", "pull", "renew", "pull"],
                "{name}"
            );
        }
    });
}

// ---- early empty replies ----

fn empties(n: usize) -> Vec<Reply> {
    (0..n).map(|_| pull(&[])).collect()
}

/// Runs a rig whose fake advances the monotonic clock by `took_ms` for every pull it serves, so
/// the source sees each reply as having taken that long; returns the virtual time the items took.
async fn elapsed_for(pulls: Vec<Reply>, took_ms: u64, items: usize) -> Duration {
    let mut r = rig_with(
        Some(cred()),
        |_, mono| {
            let mono = mono.clone();
            Some(Box::new(move |kind, _| {
                if kind == "pull" {
                    mono.fetch_add(took_ms, Ordering::SeqCst);
                }
            }))
        },
        |c| c,
    )
    .await;
    r.queue(vec![create_good()], pulls, vec![]);
    let start = tokio::time::Instant::now();
    for _ in 0..items {
        r.item().await;
    }
    start.elapsed()
}

fn with_signal(mut v: Vec<Reply>) -> Vec<Reply> {
    v.push(pull(&[motion("true")]));
    v
}

#[test]
fn five_early_empty_replies_are_followed_by_one_pause() {
    paused(async {
        assert_eq!(EARLY_EMPTY_LIMIT, 5);
        let t = elapsed_for(with_signal(empties(5)), 0, 2).await;
        assert!(t >= Duration::from_secs(1), "{t:?}");
        assert!(t < Duration::from_millis(1_100), "{t:?}");
    });
}

#[test]
fn four_early_empty_replies_are_not() {
    paused(async {
        let t = elapsed_for(with_signal(empties(4)), 0, 2).await;
        assert_eq!(t, Duration::ZERO);
    });
}

#[test]
fn the_count_starts_again_after_the_pause() {
    paused(async {
        let t = elapsed_for(with_signal(empties(10)), 0, 2).await;
        assert!(t >= Duration::from_secs(2), "{t:?}");
        assert!(t < Duration::from_millis(2_100), "{t:?}");
        let t = elapsed_for(with_signal(empties(9)), 0, 2).await;
        assert!(
            t >= Duration::from_secs(1) && t < Duration::from_millis(1_100),
            "{t:?}"
        );
    });
}

#[test]
fn a_notification_between_early_empty_replies_resets_the_count() {
    paused(async {
        let mut pulls = empties(4);
        pulls.push(pull(&[motion("true")]));
        pulls.extend(empties(4));
        pulls.push(pull(&[motion("true")]));
        let t = elapsed_for(pulls, 0, 3).await;
        assert_eq!(t, Duration::ZERO);
    });
}

#[test]
fn replies_that_took_a_second_are_a_normal_long_poll() {
    paused(async {
        // 1000 ms is not early; 999 ms is.
        let t = elapsed_for(with_signal(empties(12)), EARLY_EMPTY_MS, 2).await;
        assert_eq!(t, Duration::ZERO);
        let t = elapsed_for(with_signal(empties(5)), EARLY_EMPTY_MS - 1, 2).await;
        assert!(t >= Duration::from_secs(1), "{t:?}");
    });
}

#[test]
fn a_failure_restarts_the_early_empty_count() {
    paused(async {
        let mut pulls = empties(4);
        pulls.push(Reply::Close);
        pulls.extend(empties(4));
        pulls.push(pull(&[motion("true")]));
        let mut r = rig().await;
        r.queue(vec![create_good(), create_good()], pulls, vec![]);
        r.item().await; // Connected
        assert!(matches!(r.item().await, SourceItem::Lost { .. }));
        let start = tokio::time::Instant::now();
        r.item().await; // Connected, after the 2 s backoff
        r.item().await; // the signal after 4 more early empties
        // The backoff only: 4 + 4 empties never made 5 in a row.
        assert!(
            start.elapsed() < Duration::from_millis(2_100),
            "{:?}",
            start.elapsed()
        );
    });
}

// ---- every OnvifError variant is classified on purpose ----

#[test]
fn every_error_variant_has_its_failure_kind() {
    use crate::{AddressRefusal, OnvifError as E};
    use wardenlens_core::camera::CameraError;
    use wardenlens_core::connection::FailureKind as K;
    let rows: [(E, K); 28] = [
        (E::Unauthorized, K::Auth),
        (E::NotAuthorized, K::Auth),
        (E::Timeout, K::Timeout),
        (E::Unreachable { attempts: 1 }, K::Refused),
        (E::Transport, K::Refused),
        (E::UserNotXmlSafe, K::Other),
        (E::Random, K::Other),
        (E::Clock, K::Other),
        (E::InvalidServicePath, K::Other),
        (E::InvalidToken, K::Other),
        (E::EmptyReply, K::Protocol),
        (E::BodyTooLarge, K::Protocol),
        (E::NotUtf8, K::Protocol),
        (E::UnsupportedEncoding, K::Protocol),
        (E::DocType, K::Protocol),
        (E::Malformed { position: 0 }, K::Protocol),
        (E::TooDeep, K::Protocol),
        (E::TooManyElements, K::Protocol),
        (E::SoapFault, K::Protocol),
        (E::MissingElement { element: "x" }, K::Protocol),
        (E::InvalidField { field: "x" }, K::Protocol),
        (E::TooManyProfiles, K::Protocol),
        (E::StreamUriScheme, K::Protocol),
        (E::StreamUriAuthority, K::Protocol),
        (E::StreamUriPort, K::Protocol),
        (E::StreamUriPath(CameraError::IdEmpty), K::Protocol),
        (
            E::SubscriptionAddress(AddressRefusal::HostMismatch),
            K::Protocol,
        ),
        (E::HttpStatus { status: 500 }, K::Protocol),
    ];
    for (e, kind) in rows {
        assert_eq!(crate::pullpoint_exchange::classify(&e), kind, "{e:?}");
    }
}

/// The next renewal counts from the moment the renew request was sent, not from its answer.
#[test]
fn the_renewal_interval_counts_from_the_request_not_the_answer() {
    paused(async {
        let ten_s = ok(&env(
            "<wsnt:RenewResponse><wsnt:TerminationTime>2001-02-03T04:05:16Z</wsnt:TerminationTime><wsnt:CurrentTime>2001-02-03T04:05:06Z</wsnt:CurrentTime></wsnt:RenewResponse>",
        ));
        let mut r = rig_with(
            Some(cred()),
            |_, mono| {
                let mono = mono.clone();
                // The renew takes 3 s on the monotonic clock.
                Some(Box::new(move |kind, _| {
                    if kind == "renew" {
                        mono.fetch_add(3_000, Ordering::SeqCst);
                    }
                }))
            },
            |c| c,
        )
        .await;
        r.queue(
            vec![create_with_times(
                "2001-02-03T04:05:06Z",
                "2001-02-03T04:05:16Z",
            )],
            (0..4).map(|_| pull(&[motion("true")])).collect(),
            vec![ten_s, renewed()],
        );
        r.item().await;
        renew_at(&r, 5_000);
        r.item().await; // the renew is sent at 5 s and answered at 8 s, then a pull
        // 10 s of the camera's grant is half 5 s, counted from 5 s: due at 10 s.
        renew_at(&r, 9_999);
        r.item().await;
        renew_at(&r, 10_000);
        r.item().await;
        assert_eq!(
            r.actions(),
            ["create", "renew", "pull", "pull", "renew", "pull"]
        );
    });
}
