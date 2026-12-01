//! The `PullPoint` source against a loopback fake camera: stamps, the healthy loop, credentials
//! and the wall clock (task #314). The rig is in `source_rig`.

use std::sync::atomic::Ordering;
use std::time::Duration;

use base64::Engine as _;
use secrecy::SecretString;
use sha1::{Digest, Sha1};
use wardenlens_core::camera::Credential;
use wardenlens_core::connection::ConnectionState;
use wardenlens_core::events::{
    Arrival, EventKind, SignalSource, SignalState, SourceError, SourceItem,
};
use wardenlens_core::time::{MonoMs, UnixMs};

use super::client::{PASSWORD, USER, cred};
use super::fixtures::fault;
use super::server::Reply;
use super::source_rig::*;
use crate::AUTH_REFUSALS_LIMIT;

// ---- stamps and the state of a healthy subscription ----

#[tokio::test(start_paused = true)]
async fn motion_true_and_false_are_start_and_stop_stamped_by_the_injected_clocks() {
    let mut r = rig().await;
    r.queue(
        vec![create_good()],
        vec![pull(&[motion("true")]), pull(&[motion("false")])],
        vec![],
    );
    assert_eq!(r.item().await, connected(at(WALL0, MONO0)));
    assert!(is_streaming(r.src.state()));
    r.set(WALL0 + 500, MONO0 + 500);
    assert_eq!(
        r.item().await,
        signal(
            EventKind::Motion,
            SignalState::Active,
            at(WALL0 + 500, MONO0 + 500)
        )
    );
    r.set(WALL0 + 4_000, MONO0 + 4_000);
    assert_eq!(
        r.item().await,
        signal(
            EventKind::Motion,
            SignalState::Inactive,
            at(WALL0 + 4_000, MONO0 + 4_000)
        )
    );
    assert_eq!(r.actions(), ["create", "pull", "pull"]);
}

#[tokio::test(start_paused = true)]
async fn a_response_without_notifications_is_not_a_failure() {
    let mut r = rig().await;
    r.queue(
        vec![create_good()],
        vec![pull(&[]), pull(&[]), pull(&[motion("true")])],
        vec![],
    );
    assert!(matches!(r.item().await, SourceItem::Connected { .. }));
    assert!(matches!(r.item().await, SourceItem::Signal(_)));
    assert_eq!(r.actions(), ["create", "pull", "pull", "pull"]);
    assert!(is_streaming(r.src.state()));
}

#[tokio::test(start_paused = true)]
async fn pulls_follow_each_other_without_a_sleep() {
    let mut r = rig().await;
    let notes: Vec<Reply> = (0..5).map(|_| pull(&[motion("true")])).collect();
    r.queue(vec![create_good()], notes, vec![]);
    let start = tokio::time::Instant::now();
    for _ in 0..6 {
        r.item().await;
    }
    assert_eq!(start.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn requests_go_to_the_events_path_then_to_the_subscription_target() {
    let mut r = rig_with(
        Some(cred()),
        |_| None,
        |c| c.with_events_path("/onvif/event_service").expect("path"),
    )
    .await;
    r.queue(vec![create_good()], vec![pull(&[motion("true")])], vec![]);
    r.item().await;
    r.item().await;
    let reqs = r.fake.requests.lock().expect("requests").clone();
    assert!(
        reqs[0].starts_with("POST /onvif/event_service HTTP/1.1\r\n"),
        "{}",
        reqs[0]
    );
    assert!(
        reqs[1].starts_with("POST /sub-1?Idx=3 HTTP/1.1\r\n"),
        "{}",
        reqs[1]
    );
}

// ---- credentials ----

fn between(text: &str, open: &str, close: &str) -> String {
    let from = text.find(open).map(|i| i + open.len()).expect(open);
    let rest = &text[from..];
    rest[..rest.find(close).expect(close)].to_owned()
}

#[tokio::test(start_paused = true)]
async fn every_request_carries_a_verifiable_digest_and_never_the_password() {
    let mut r = rig().await;
    r.queue(
        vec![create_good()],
        vec![pull(&[motion("true")]), pull(&[motion("true")])],
        vec![renewed()],
    );
    r.item().await;
    r.item().await;
    r.set(WALL0, MONO0 + 30_000);
    r.item().await;
    assert_eq!(r.actions(), ["create", "pull", "renew", "pull"]);
    let reqs = r.fake.requests.lock().expect("requests").clone();
    let mut nonces = Vec::new();
    for req in &reqs {
        assert!(!req.contains(PASSWORD), "{req}");
        assert_eq!(between(req, "<wsse:Username>", "</wsse:Username>"), USER);
        let digest = between(req, "#PasswordDigest\">", "</wsse:Password>");
        let nonce_b64 = between(req, "#Base64Binary\">", "</wsse:Nonce>");
        let created = between(req, "<wsu:Created>", "</wsu:Created>");
        let nonce = base64::engine::general_purpose::STANDARD
            .decode(&nonce_b64)
            .expect("b64");
        let mut h = Sha1::new();
        h.update(&nonce);
        h.update(created.as_bytes());
        h.update(PASSWORD.as_bytes());
        assert_eq!(
            digest,
            base64::engine::general_purpose::STANDARD.encode(h.finalize())
        );
        nonces.push(nonce_b64);
    }
    nonces.sort();
    nonces.dedup();
    assert_eq!(nonces.len(), reqs.len(), "a nonce was sent twice");
}

#[tokio::test(start_paused = true)]
async fn without_a_credential_no_security_header_is_sent() {
    let mut r = rig_with(None, |_| None, |c| c).await;
    r.queue(vec![create_good()], vec![pull(&[motion("true")])], vec![]);
    r.item().await;
    r.item().await;
    for req in r.fake.requests.lock().expect("requests").iter() {
        assert!(!req.contains("UsernameToken"), "{req}");
    }
}

#[tokio::test(start_paused = true)]
async fn debug_output_shows_neither_credentials_nor_host() {
    let r = rig().await;
    let text = format!("{:?}", r.src);
    for secret in [PASSWORD, USER, "127.0.0.1"] {
        assert!(!text.contains(secret), "{text}");
    }
    assert!(text.contains("cam-a"));
}

#[tokio::test(start_paused = true)]
async fn a_request_that_cannot_be_built_opens_no_connection_and_shows_as_down() {
    let bad = Credential::new("user\u{1}", SecretString::from(PASSWORD));
    let mut r = rig_with(Some(bad), |_| None, |c| c).await;
    let outcome = tokio::time::timeout(Duration::from_secs(60), r.src.next()).await;
    assert!(outcome.is_err(), "it must keep retrying, not return");
    assert_eq!(r.fake.accepted(), 0);
    assert!(matches!(
        r.src.state(),
        ConnectionState::Backoff { .. } | ConnectionState::Degraded { .. }
    ));
}

// ---- credentials refused ----

fn unauthorized() -> Reply {
    Reply::Http {
        status: 401,
        body: vec![],
    }
}

fn not_authorized_fault() -> Reply {
    Reply::Http {
        status: 400,
        body: fault("ter:NotAuthorized", "bad").into_bytes(),
    }
}

#[tokio::test(start_paused = true)]
async fn credential_refusals_end_the_source_only_when_they_come_in_a_row() {
    assert_eq!(AUTH_REFUSALS_LIMIT, 3);
    let refusals: [fn() -> Reply; 2] = [unauthorized, not_authorized_fault];
    for refusal in refusals {
        // Two in a row are survived.
        let mut r = rig().await;
        r.queue(vec![refusal(), refusal(), create_good()], vec![], vec![]);
        assert!(matches!(r.item().await, SourceItem::Connected { .. }));
        // A refusal, another failure, a refusal, a refusal: the other failure resets the count.
        let mut r = rig().await;
        r.queue(
            vec![
                refusal(),
                refusal(),
                Reply::Close,
                refusal(),
                refusal(),
                create_good(),
            ],
            vec![],
            vec![],
        );
        assert!(matches!(r.item().await, SourceItem::Connected { .. }));
        // Three in a row end it.
        let mut r = rig().await;
        r.queue(
            vec![refusal(), refusal(), refusal(), create_good()],
            vec![],
            vec![],
        );
        assert_eq!(r.next().await, Err(SourceError::CredentialsRefused));
        assert_eq!(r.next().await, Err(SourceError::CredentialsRefused));
        assert_eq!(r.actions(), ["create", "create", "create"]);
    }
}

#[tokio::test(start_paused = true)]
async fn a_successful_creation_resets_the_refusal_count() {
    let mut r = rig().await;
    // Two refusals, a creation, a third refusal on a pull: not in a row, so the source lives on.
    r.queue(
        vec![unauthorized(), unauthorized(), create_good(), create_good()],
        vec![unauthorized()],
        vec![],
    );
    assert!(matches!(r.item().await, SourceItem::Connected { .. }));
    assert!(matches!(r.item().await, SourceItem::Lost { .. }));
    assert!(matches!(r.item().await, SourceItem::Connected { .. }));
}

#[tokio::test(start_paused = true)]
async fn a_source_that_was_live_yields_lost_before_the_permanent_error() {
    let mut r = rig().await;
    r.queue(
        vec![create_good(), unauthorized(), unauthorized()],
        vec![unauthorized()],
        vec![],
    );
    assert!(matches!(r.item().await, SourceItem::Connected { .. }));
    assert!(matches!(r.item().await, SourceItem::Lost { .. }));
    assert_eq!(r.next().await, Err(SourceError::CredentialsRefused));
}

// ---- the wall clock is outside 2000 to 2099 ----

#[tokio::test(start_paused = true)]
async fn an_out_of_range_wall_clock_drops_signals_and_clamps_the_state_changes() {
    let min = 946_684_800_000_i64;
    let rows = [
        ("before 2000", min - 1, UnixMs::new(min).expect("min")),
        ("after 2099", 4_102_444_800_000_i64, UnixMs::MAX),
    ];
    for (name, bad, clamped) in rows {
        let mut r = rig_with(
            Some(cred()),
            // The clock is repaired when the second pull arrives, so the first response is
            // stamped on the bad clock and the second on a good one.
            |wall| {
                let wall = wall.clone();
                Some(Box::new(move |n| {
                    if n == 2 {
                        wall.store(WALL0, Ordering::SeqCst);
                    }
                }))
            },
            |c| c,
        )
        .await;
        r.set(bad, MONO0);
        r.queue(
            vec![create_good()],
            vec![pull(&[motion("true")]), pull(&[motion("false")])],
            vec![],
        );
        let first = r.item().await;
        assert_eq!(
            first,
            connected(Arrival {
                wall: clamped,
                mono: MonoMs::from_millis(MONO0)
            }),
            "{name}"
        );
        assert_eq!(
            r.item().await,
            signal(EventKind::Motion, SignalState::Inactive, at(WALL0, MONO0)),
            "{name}"
        );
        assert_eq!(r.src.counters().unstamped_signals, 1, "{name}");
    }
}
