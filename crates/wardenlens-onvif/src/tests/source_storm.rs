//! The renewal floor (task #314 round 4): a tiny grant must not make a request storm. With the
//! "renew when under 1 s is left" rule alone, a grant of 2 s or less and any round trip made
//! every renew answer arrive with under 1 s left, so the loop renewed back to back and never
//! pulled. `MIN_RENEW_AFTER` promises at most one renew per second and a pull between renews.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use wardenlens_core::events::{SignalState, SourceItem};

use super::client::cred;
use super::server::{Reply, ok};
use super::source_rig::*;
use crate::MIN_RENEW_AFTER;

fn renew_reply(termination: &str) -> Reply {
    ok(&env(&format!(
        "<wsnt:RenewResponse><wsnt:CurrentTime>2001-02-03T04:05:06Z</wsnt:CurrentTime>\
         <wsnt:TerminationTime>{termination}</wsnt:TerminationTime></wsnt:RenewResponse>"
    )))
}

/// (name, the `TerminationTime` for a grant measured from 04:05:06).
const GRANTS: [(&str, &str); 3] = [
    ("1 s", "2001-02-03T04:05:07Z"),
    ("2 s", "2001-02-03T04:05:08Z"),
    ("2.2 s", "2001-02-03T04:05:08.200Z"),
];

#[test]
fn renews_and_pulls_alternate_and_renews_are_a_second_apart() {
    assert_eq!(MIN_RENEW_AFTER.as_millis(), 1_000);
    for (name, termination) in GRANTS {
        for round_trip in [5_u64, 150] {
            paused(async move {
                let log: Arc<Mutex<Vec<(&'static str, u64)>>> = Arc::default();
                let log2 = log.clone();
                let mut r = rig_with(
                    Some(cred()),
                    |_, mono| {
                        let mono = mono.clone();
                        Some(Box::new(move |kind, _| {
                            let kind: &'static str = if kind == "renew" { "renew" } else { "pull" };
                            log2.lock()
                                .expect("log")
                                .push((kind, mono.load(Ordering::SeqCst)));
                            // A renew costs its round trip; a pull is held for its timeout.
                            let spent = if kind == "renew" { round_trip } else { 1_000 };
                            mono.fetch_add(spent, Ordering::SeqCst);
                        }))
                    },
                    |c| c,
                )
                .await;
                r.queue(
                    vec![create_with_times("2001-02-03T04:05:06Z", termination)],
                    (0..10)
                        .map(|i| pull(&[motion(if i % 2 == 0 { "true" } else { "false" })]))
                        .collect(),
                    (0..40).map(|_| renew_reply(termination)).collect(),
                );
                let mut states = Vec::new();
                for _ in 0..8 {
                    if let SourceItem::Signal(s) = r.item().await {
                        states.push(s.state);
                    }
                }
                let case = format!("grant {name}, round trip {round_trip} ms");
                assert!(states.contains(&SignalState::Active), "{case}");
                assert!(states.contains(&SignalState::Inactive), "{case}");
                let log = log.lock().expect("log").clone();
                let kinds: Vec<&str> = log.iter().map(|(k, _)| *k).collect();
                assert!(
                    kinds.windows(2).all(|w| w != ["renew", "renew"]),
                    "{case}: two renews in a row: {kinds:?}"
                );
                let renews: Vec<u64> = log
                    .iter()
                    .filter(|(k, _)| *k == "renew")
                    .map(|(_, t)| *t)
                    .collect();
                assert!(!renews.is_empty(), "{case}: no renew at all: {kinds:?}");
                assert!(
                    renews[0] >= MONO0 + MIN_RENEW_AFTER.as_millis(),
                    "{case}: first renew {} ms after the creation",
                    renews[0] - MONO0
                );
                for w in renews.windows(2) {
                    assert!(
                        w[1] - w[0] >= MIN_RENEW_AFTER.as_millis(),
                        "{case}: {renews:?}"
                    );
                }
            });
        }
    }
}

/// Pulls that come back at once leave the monotonic clock where it is: no renew may follow the
/// creation or a renewal within `MIN_RENEW_AFTER`, whatever the grant says is due.
#[test]
fn no_renew_goes_out_within_a_second_of_the_creation_or_of_the_last_renew() {
    paused(async {
        let mut r = rig().await;
        r.queue(
            vec![create_with_times(
                "2001-02-03T04:05:06Z",
                "2001-02-03T04:05:08Z",
            )],
            (0..8).map(|_| pull(&[motion("true")])).collect(),
            (0..4)
                .map(|_| renew_reply("2001-02-03T04:05:08Z"))
                .collect(),
        );
        r.item().await;
        // 1 ms after the creation the renewal is due within MIN_PULL, but only 1 ms has passed.
        for ms in [1, 500, 999] {
            r.set(WALL0, MONO0 + ms);
            r.item().await;
        }
        assert_eq!(r.actions(), ["create", "pull", "pull", "pull"]);
        r.set(WALL0, MONO0 + 1_000);
        r.item().await; // the renewal, then a pull
        assert_eq!(r.actions()[4..], ["renew", "pull"]);
        // 1 ms after that renewal the next one is again due, but 1 ms has passed.
        r.set(WALL0, MONO0 + 1_001);
        r.item().await;
        r.set(WALL0, MONO0 + 1_999);
        r.item().await;
        assert_eq!(r.actions()[6..], ["pull", "pull"]);
        r.set(WALL0, MONO0 + 2_000);
        r.item().await;
        assert_eq!(r.actions()[8..], ["renew", "pull"]);
    });
}

/// A renew whose round trip is over a second returns after the next one would be due: a pull
/// still goes in between.
#[test]
fn a_slow_renew_is_followed_by_a_pull_before_the_next_renew() {
    paused(async {
        let mut r = rig_with(
            Some(cred()),
            |_, mono| {
                let mono = mono.clone();
                Some(Box::new(move |kind, _| {
                    if kind == "renew" {
                        mono.fetch_add(1_200, Ordering::SeqCst);
                    }
                }))
            },
            |c| c,
        )
        .await;
        r.queue(
            vec![create_with_times(
                "2001-02-03T04:05:06Z",
                "2001-02-03T04:05:07Z",
            )],
            (0..8).map(|_| pull(&[motion("true")])).collect(),
            (0..8)
                .map(|_| renew_reply("2001-02-03T04:05:07Z"))
                .collect(),
        );
        r.item().await;
        for _ in 0..4 {
            r.set(WALL0, r.mono.load(Ordering::SeqCst) - MONO0 + MONO0 + 1_000);
            r.item().await;
        }
        let kinds = r.actions();
        assert!(kinds.contains(&"renew"), "{kinds:?}");
        assert!(
            kinds.windows(2).all(|w| w != ["renew", "renew"]),
            "{kinds:?}"
        );
    });
}
