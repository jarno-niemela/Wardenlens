//! The `PullPoint` source: every failure, the backoff, renewal and the refused address (task #314).

use std::sync::atomic::AtomicU16;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use wardenlens_core::connection::{ConnectionPolicy, ConnectionState};
use wardenlens_core::events::SourceItem;
use wardenlens_core::time::{DurationMs, MonoMs};

use super::client::{client, cred, fast};
use super::fixtures::fault;
use super::server::{Reply, Script, ok, spawn_scripted};
use super::source_rig::*;
use crate::{PullPointSource, RENEW_AFTER};

// ---- failure, backoff and recreation ----

fn fault_reply() -> Reply {
    ok(&fault("env:Receiver", "boom"))
}

fn failing_pulls() -> Vec<(&'static str, Reply)> {
    vec![
        ("empty body", ok("")),
        ("closed connection", Reply::Close),
        ("silent camera", Reply::Silent),
        (
            "http 500",
            Reply::Http {
                status: 500,
                body: vec![],
            },
        ),
        ("soap fault", fault_reply()),
        (
            "http 500 with a valid body",
            Reply::Http {
                status: 500,
                body: pull(&[motion("true")]).body(),
            },
        ),
        ("not xml", ok("<<<")),
        ("wrong response", renewed()),
        (
            "truncated body",
            Reply::Truncated {
                promised: 500,
                sent: 10,
            },
        ),
    ]
}

#[test]
fn every_failed_pull_yields_lost_then_a_new_subscription_after_the_backoff() {
    paused(async {
        for (name, failing) in failing_pulls() {
            let mut r = rig().await;
            r.queue(
                vec![create_good(), create_good()],
                vec![failing, pull(&[motion("true")])],
                vec![],
            );
            assert_eq!(r.item().await, connected(at(WALL0, MONO0)), "{name}");
            assert!(is_streaming(r.src.state()), "{name}");
            r.set(WALL0 + 100, MONO0 + 100);
            // Lost at the first failure, and the state is Backoff by then.
            assert_eq!(r.item().await, lost(at(WALL0 + 100, MONO0 + 100)), "{name}");
            match r.src.state() {
                ConnectionState::Backoff { outage, until } => {
                    assert_eq!(outage.attempt, 1, "{name}");
                    assert_eq!(until, MonoMs::from_millis(MONO0 + 100 + 2_000), "{name}");
                }
                other => panic!("{name}: {other:?}"),
            }
            let before = tokio::time::Instant::now();
            assert!(
                matches!(r.item().await, SourceItem::Connected { .. }),
                "{name}"
            );
            assert!(before.elapsed() >= Duration::from_secs(2), "{name}");
            assert!(
                before.elapsed() < Duration::from_secs(2) + Duration::from_millis(100),
                "{name}"
            );
            assert!(is_streaming(r.src.state()), "{name}");
            assert!(matches!(r.item().await, SourceItem::Signal(_)), "{name}");
            assert_eq!(r.actions(), ["create", "pull", "create", "pull"], "{name}");
        }
    });
}

#[test]
fn a_failed_creation_is_retried_with_a_growing_backoff_and_yields_no_lost() {
    paused(async {
        let mut r = rig().await;
        r.queue(
            vec![Reply::Close, Reply::Close, create_good()],
            vec![],
            vec![],
        );
        let before = tokio::time::Instant::now();
        assert!(matches!(r.item().await, SourceItem::Connected { .. }));
        // Waits of 2 s (attempt 0) and 3 s (attempt 1, no jitter): nothing was connected, so no Lost.
        assert!(before.elapsed() >= Duration::from_secs(5));
        assert!(before.elapsed() < Duration::from_secs(5) + Duration::from_millis(100));
        assert_eq!(r.actions(), ["create", "create", "create"]);
    });
}

#[test]
fn the_state_degrades_with_the_policy_and_recovers() {
    paused(async {
        let mut r = rig().await;
        r.src = {
            let c = client(&r.fake, Some(cred()), fast());
            PullPointSource::new(c, cam(), Wall(r.wall.clone()), Mono(r.mono.clone()), Zero)
                .with_policy(ConnectionPolicy {
                    budget: DurationMs::from_millis(0),
                    ..ConnectionPolicy::DEFAULT
                })
        };
        r.queue(
            vec![create_good(), create_good()],
            vec![Reply::Close, pull(&[motion("true")])],
            vec![],
        );
        r.item().await;
        assert!(matches!(r.item().await, SourceItem::Lost { .. }));
        let ConnectionState::Degraded { next_retry, .. } = r.src.state() else {
            panic!("{:?}", r.src.state());
        };
        assert_eq!(next_retry, MonoMs::from_millis(MONO0 + 3_750));
        let before = tokio::time::Instant::now();
        assert!(matches!(r.item().await, SourceItem::Connected { .. }));
        assert!(before.elapsed() >= Duration::from_millis(3_750));
        assert!(is_streaming(r.src.state()));
    });
}

#[test]
fn lost_is_not_repeated_while_the_camera_stays_down() {
    paused(async {
        let mut r = rig().await;
        r.queue(
            vec![create_good(), Reply::Close, Reply::Close, create_good()],
            vec![Reply::Close],
            vec![],
        );
        let mut items = Vec::new();
        for _ in 0..3 {
            items.push(r.item().await);
        }
        let kinds: Vec<&str> = items
            .iter()
            .map(|i| match i {
                SourceItem::Connected { .. } => "connected",
                SourceItem::Lost { .. } => "lost",
                _ => "other",
            })
            .collect();
        assert_eq!(kinds, ["connected", "lost", "connected"]);
    });
}

// ---- renewal ----

#[test]
fn renews_exactly_when_the_interval_has_passed_and_not_before() {
    paused(async {
        assert_eq!(RENEW_AFTER.as_millis(), 30_000);
        let mut r = rig().await;
        let pulls: Vec<Reply> = (0..4).map(|_| pull(&[motion("true")])).collect();
        r.queue(vec![create_good()], pulls, vec![renewed(), renewed()]);
        // Connected at MONO0: the renewal is due at MONO0 + 30 s, and goes out as soon as less
        // than the 1 s a pull needs is left (MIN_PULL): not at 29_000, at 29_001.
        r.item().await;
        r.set(WALL0, MONO0 + 29_000);
        r.item().await;
        r.set(WALL0, MONO0 + 29_001);
        r.item().await;
        // The renewal sent at MONO0 + 29_001 moved the due time to MONO0 + 59_001.
        r.set(WALL0, MONO0 + 58_001);
        r.item().await;
        r.set(WALL0, MONO0 + 58_002);
        r.item().await;
        assert_eq!(
            r.actions(),
            ["create", "pull", "renew", "pull", "pull", "renew", "pull"]
        );
        let reqs = r.fake.requests.lock().expect("requests").clone();
        assert!(
            reqs[2].starts_with("POST /sub-1?Idx=3 HTTP/1.1\r\n"),
            "{}",
            reqs[2]
        );
        assert!(reqs[2].contains("<wsnt:TerminationTime>PT60S<"));
    });
}

#[test]
fn a_renew_fault_recreates_the_subscription() {
    paused(async {
        let faults: Vec<(&str, Reply)> = vec![
            ("soap fault", fault_reply()),
            ("closed", Reply::Close),
            ("empty", ok("")),
            ("wrong response", pull(&[])),
        ];
        for (name, bad) in faults {
            let mut r = rig().await;
            r.queue(
                vec![create_good(), create_good()],
                vec![pull(&[motion("true")]), pull(&[motion("false")])],
                vec![bad],
            );
            r.item().await;
            r.item().await; // one pull before the renewal is due
            r.set(WALL0 + 31_000, MONO0 + 30_000);
            assert!(matches!(r.item().await, SourceItem::Lost { .. }), "{name}");
            assert!(
                matches!(r.src.state(), ConnectionState::Backoff { .. }),
                "{name}"
            );
            assert!(
                matches!(r.item().await, SourceItem::Connected { .. }),
                "{name}"
            );
            assert!(matches!(r.item().await, SourceItem::Signal(_)), "{name}");
            assert_eq!(
                r.actions(),
                ["create", "pull", "renew", "create", "pull"],
                "{name}"
            );
        }
    });
}

// ---- the address is the camera's word, not an order ----

#[test]
fn an_address_on_another_host_is_refused_and_nothing_reaches_it() {
    paused(async {
        let rows = [
            "http://127.0.0.2:@OTHER@/sub-evil",
            "http://127.0.0.1@127.0.0.2:@OTHER@/sub-evil",
            "http://127.0.0.2:@OTHER@@127.0.0.1/sub-evil",
            "http://127.0.0.1.:@OTHER@/sub-evil",
            "http://localhost:@OTHER@/sub-evil",
            "https://127.0.0.2:@OTHER@/sub-evil",
            "http://127.0.0.1:@OTHER@/sub-evil#frag",
        ];
        for row in rows {
            // The second listener is another loopback address: a request to it would show here.
            let other_script: Script = Arc::new(|_| Reply::Close);
            let other = spawn_scripted("127.0.0.2", other_script).await;
            let mut r = rig().await;
            let evil = row.replace("@OTHER@", &other.port().to_string());
            r.queue(
                vec![create_reply(&evil), create_good()],
                vec![pull(&[motion("true")])],
                vec![],
            );
            assert!(
                matches!(r.item().await, SourceItem::Connected { .. }),
                "{row}"
            );
            assert_eq!(other.accepted(), 0, "{row}");
            assert!(other.requests.lock().expect("requests").is_empty(), "{row}");
            // Refused: no pull and no renew went to the camera for the bad address either.
            assert_eq!(r.actions(), ["create", "create"], "{row}");
            assert_eq!(r.src.counters().refused_addresses, 1, "{row}");
        }
    });
}

#[test]
fn a_different_port_of_the_same_host_is_followed() {
    paused(async {
        let second_q = Arc::new(Mutex::new(Queues::default()));
        let second_port = Arc::new(AtomicU16::new(0));
        let second = spawn_scripted("127.0.0.1", script(second_q.clone(), second_port, None)).await;
        second_q
            .lock()
            .expect("queues")
            .pull
            .push_back(pull(&[motion("true")]));
        let mut r = rig().await;
        r.queue(
            vec![create_reply(&format!(
                "http://127.0.0.1:{}/other-path",
                second.port()
            ))],
            vec![],
            vec![],
        );
        r.item().await;
        assert!(matches!(r.item().await, SourceItem::Signal(_)));
        assert_eq!(r.actions(), ["create"]);
        assert_eq!(actions_of(&second), ["pull"]);
        assert!(
            second
                .last_request()
                .starts_with("POST /other-path HTTP/1.1\r\n")
        );
    });
}
