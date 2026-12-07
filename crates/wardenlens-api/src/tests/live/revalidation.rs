//! The live stream's credential re-validation every 30 s (ADR 0008 section 6, ticket #504),
//! through the router: the production verifier over a token store that answers as scripted.
//! Time is tokio's paused clock; waits are on conditions, never on real time.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::{Extension, Request};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::get;
use tokio::time::Instant;
use tower::ServiceExt as _;
use wardenlens_core::live::LiveLimits;
use wardenlens_core::token_store::{TokenId, TokenRecord, TokenStore, TokenStoreError};
use wardenlens_core::user::Role;

use super::{FakeStatus, LIVE, MS, Rig, camera, chunk, limits, request, rig_on, until, wlnd};
use crate::auth::{AuthRevalidator, Caller};
use crate::cameras::CameraPorts;
use crate::connection::connection_control;
use crate::revalidation::{LookupStart, Revalidate};
use crate::token::Token;
use crate::{LiveSettings, ShutdownSignal, shutdown_channel, with_live};

const fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// How the store answers one re-validation lookup.
#[derive(Debug, Clone, Copy)]
pub(in crate::tests) enum Reply {
    Valid,
    Revoked,
    Fail,
    Unavailable,
    /// Answers `Valid` after this long (a lookup the 5 s wait gives up on, that still returns).
    Slow(Duration),
    /// Never answers.
    Hang,
}

/// A token store whose first lookup per request (the layer's `find`) always succeeds and whose
/// re-validations (`find_authenticated`, the authenticated share) answer from a script: each
/// reply once, the last one for ever.
pub(in crate::tests) struct Scripted {
    records: Mutex<HashMap<String, TokenRecord>>,
    script: Mutex<Vec<Reply>>,
    pub(in crate::tests) finds: AtomicUsize,
    rechecks: Mutex<Vec<Instant>>,
}

impl Scripted {
    pub(in crate::tests) fn new(tokens: &[Token], script: &[Reply]) -> Self {
        let records = tokens
            .iter()
            .map(|t| {
                let rec = TokenRecord {
                    digest: t.secret().digest(),
                    revoked: false,
                    role: Role::Viewer,
                };
                (t.id().to_string(), rec)
            })
            .collect();
        Self {
            records: Mutex::new(records),
            script: Mutex::new(script.to_vec()),
            finds: AtomicUsize::new(0),
            rechecks: Mutex::new(Vec::new()),
        }
    }

    fn record(&self, id: &TokenId, revoked: bool) -> Option<TokenRecord> {
        let mut rec = self.records.lock().unwrap().get(id.as_str()).cloned()?;
        rec.revoked = revoked;
        Some(rec)
    }

    fn next_reply(&self) -> Reply {
        let mut script = self.script.lock().unwrap();
        if script.len() > 1 {
            script.remove(0)
        } else {
            script.first().copied().unwrap_or(Reply::Valid)
        }
    }

    /// When each re-validation lookup was made, as offsets from `t0`.
    pub(in crate::tests) fn rechecks_since(&self, t0: Instant) -> Vec<Duration> {
        let at = self.rechecks.lock().unwrap();
        at.iter().map(|i| i.duration_since(t0)).collect()
    }
}

impl TokenStore for Scripted {
    fn find(
        &self,
        id: &TokenId,
    ) -> impl Future<Output = Result<Option<TokenRecord>, TokenStoreError>> + Send {
        self.finds.fetch_add(1, Ordering::SeqCst);
        std::future::ready(Ok(self.record(id, false)))
    }

    fn find_authenticated(
        &self,
        id: &TokenId,
    ) -> impl Future<Output = Result<Option<TokenRecord>, TokenStoreError>> + Send {
        self.rechecks.lock().unwrap().push(Instant::now());
        let reply = self.next_reply();
        let valid = self.record(id, false);
        let revoked = self.record(id, true);
        async move {
            match reply {
                Reply::Valid => Ok(valid),
                Reply::Revoked => Ok(revoked),
                Reply::Fail => Err(TokenStoreError::Failed),
                Reply::Unavailable => Err(TokenStoreError::Unavailable),
                Reply::Slow(d) => {
                    tokio::time::sleep(d).await;
                    Ok(valid)
                }
                Reply::Hang => std::future::pending().await,
            }
        }
    }
}

pub(in crate::tests) fn scripted(
    script: &[Reply],
    limits: LiveLimits,
    shutdown: ShutdownSignal,
) -> (Rig, Arc<Scripted>) {
    let tokens = [Token::generate().unwrap(), Token::generate().unwrap()];
    let store = Arc::new(Scripted::new(&tokens, script));
    let rig = rig_on(Arc::clone(&store), tokens, limits, shutdown);
    (rig, store)
}

/// A long idle bound, so a silent camera does not end the streams these tests watch.
pub(in crate::tests) fn long_idle() -> LiveLimits {
    limits(|l| l.idle_media_secs = 300)
}

/// Streams and slots are all released.
pub(in crate::tests) fn released(rig: &Rig) -> bool {
    rig.fake.open() == 0 && rig.settings.open_streams() == 0
}

#[derive(Debug, Clone, Copy)]
enum Ends {
    /// Still open and unread at 200 s.
    Open,
    /// `wlnd` 4 and a clean end at this many seconds.
    Wlnd4(u64),
    /// The connection is aborted at this many seconds, with no `wlnd`.
    Abort(u64),
}

/// TEST-9: every outcome of a period and the way they follow each other, with the end and its
/// instant (ADR 0008 section 6: a definite revoke ends the stream, three consecutive failed
/// periods abort it, a success resets the count; a lookup that outlives its 5 s wait is a failed
/// period and one that never returns keeps the next periods skipped, which count as failed).
#[tokio::test(start_paused = true)]
async fn every_outcome_sequence_ends_the_stream_the_adr_way() {
    use Reply::{Fail, Hang, Revoked, Slow, Unavailable, Valid};
    let slow = Slow(secs(10));
    let cases: [(&str, &[Reply], Ends); 13] = [
        ("valid for ever", &[Valid], Ends::Open),
        ("revoked at the first period", &[Revoked], Ends::Wlnd4(30)),
        ("valid then revoked", &[Valid, Revoked], Ends::Wlnd4(60)),
        (
            "two failures then success",
            &[Fail, Fail, Valid],
            Ends::Open,
        ),
        (
            "failures and successes alternate",
            &[Fail, Valid, Fail, Fail, Valid],
            Ends::Open,
        ),
        ("three store failures", &[Fail], Ends::Abort(90)),
        ("three unavailable answers", &[Unavailable], Ends::Abort(90)),
        (
            "three lookups that return after the wait gave up",
            &[slow],
            Ends::Abort(95),
        ),
        (
            "a lookup that never returns",
            &[Hang, Valid],
            Ends::Abort(90),
        ),
        (
            "two failures then a revoke",
            &[Fail, Fail, Revoked],
            Ends::Wlnd4(90),
        ),
        (
            "the count starts again after a success",
            &[Fail, Fail, Valid, Fail, Fail, Fail],
            Ends::Abort(180),
        ),
        (
            "a slow answer then a revoke",
            &[slow, Revoked],
            Ends::Wlnd4(60),
        ),
        ("failure then revoke", &[Fail, Revoked], Ends::Wlnd4(60)),
    ];
    for (name, script, ends) in cases {
        let (rig, _store) = scripted(script, long_idle(), ShutdownSignal::never());
        let t0 = Instant::now();
        let (resp, mut end) = rig.get_on_connection(LIVE).await;
        let mut body = resp.into_body();
        assert!(chunk(&mut body).await.is_some(), "{name}: no init");
        match ends {
            Ends::Open => {
                tokio::time::sleep(secs(200)).await;
                assert!(!released(&rig), "{name}: ended");
                let early = tokio::time::timeout(Duration::ZERO, chunk(&mut body)).await;
                assert!(early.is_err(), "{name}: something was sent");
            }
            Ends::Wlnd4(at) => {
                let got = tokio::time::timeout(secs(3600), chunk(&mut body)).await;
                assert_eq!(got.unwrap().unwrap(), wlnd(4), "{name}");
                assert_eq!(Instant::now().duration_since(t0), secs(at), "{name}: when");
                assert!(chunk(&mut body).await.is_none(), "{name}: not a clean end");
                until(name, || released(&rig)).await;
            }
            Ends::Abort(at) => {
                tokio::time::timeout(secs(3600), end.aborted())
                    .await
                    .unwrap_or_else(|_| panic!("{name}: never aborted"));
                assert_eq!(Instant::now().duration_since(t0), secs(at), "{name}: when");
                // The hub cursor goes at once; the slot waits for the connection's end (R9).
                assert_eq!(rig.fake.open(), 0, "{name}: cursor held");
                drop(end);
                assert!(chunk(&mut body).await.is_none(), "{name}: wlnd after abort");
                until(name, || released(&rig)).await;
            }
        }
    }
}

/// Ticket criterion 1: a viewer's token revoked mid-stream: the stream ends with `wlnd` 4 at the
/// next 30 s period, not before, and the slot and the hub subscription are released.
#[tokio::test(start_paused = true)]
async fn a_revoked_token_ends_the_stream_with_wlnd_4_at_the_next_period() {
    let (rig, store) = scripted(&[Reply::Revoked], long_idle(), ShutdownSignal::never());
    let t0 = Instant::now();
    let mut body = rig.get(LIVE).await.into_body();
    assert!(chunk(&mut body).await.is_some());
    tokio::time::sleep(secs(30).saturating_sub(MS)).await;
    assert_eq!((rig.fake.open(), rig.settings.open_streams()), (1, 1));
    assert!(store.rechecks_since(t0).is_empty(), "a check before 30 s");
    tokio::time::sleep(2 * MS).await;
    until("the hub cursor released at the period", || {
        rig.fake.open() == 0
    })
    .await;
    assert_eq!(chunk(&mut body).await.unwrap(), wlnd(4));
    assert!(chunk(&mut body).await.is_none());
    until("released", || released(&rig)).await;
}

/// Criterion 3: a stalled peer that never takes the `wlnd` is aborted through the R9 path, one
/// write timeout after it was queued; the cursor goes at the revoke, the slot waits for the end.
#[tokio::test(start_paused = true)]
async fn a_peer_that_never_takes_the_wlnd_is_aborted() {
    let (rig, _store) = scripted(&[Reply::Revoked], long_idle(), ShutdownSignal::never());
    let t0 = Instant::now();
    let (resp, mut end) = rig.get_on_connection(LIVE).await;
    let mut body = resp.into_body();
    assert!(chunk(&mut body).await.is_some());
    // The peer reads nothing more: the `wlnd` sits in the channel untaken.
    tokio::time::sleep(secs(30) + 2 * MS).await;
    assert_eq!(rig.fake.open(), 0, "the cursor outlived the revoke");
    let early = tokio::time::timeout(Duration::ZERO, end.aborted()).await;
    assert!(early.is_err(), "aborted before the write timeout");
    tokio::time::timeout(secs(3600), end.aborted())
        .await
        .unwrap();
    assert_eq!(Instant::now().duration_since(t0), secs(35));
    assert_eq!(
        rig.settings.open_streams(),
        1,
        "slot released before the end"
    );
    drop(end);
    until("released", || released(&rig)).await;
    drop(body);
}

/// A revoke while a chunk waits for room (the peer is slow, the write timeout long): the waiting
/// chunk is abandoned, the cursor goes at once, and the `wlnd` 4 follows what was already queued.
#[tokio::test(start_paused = true)]
async fn a_revoke_while_a_chunk_waits_for_room_ends_with_wlnd_4() {
    let (rig, _store) = scripted(
        &[Reply::Revoked],
        limits(|l| {
            l.idle_media_secs = 300;
            l.write_timeout_secs = 30;
        }),
        ShutdownSignal::never(),
    );
    let mut body = rig.get(LIVE).await.into_body();
    assert!(chunk(&mut body).await.is_some());
    tokio::time::sleep(secs(1)).await;
    rig.fake.fragment(0, 1);
    tokio::time::sleep(secs(1)).await;
    rig.fake.fragment(0, 2);
    tokio::time::sleep(secs(28) + 2 * MS).await;
    assert_eq!(rig.fake.open(), 0, "the cursor outlived the revoke");
    assert_eq!(rig.settings.open_streams(), 1);
    // What was queued before the revoke arrives, then the end the revoke asked for.
    assert!(chunk(&mut body).await.is_some());
    assert_eq!(chunk(&mut body).await.unwrap(), wlnd(4));
    assert!(chunk(&mut body).await.is_none());
    until("released", || released(&rig)).await;
}

/// The third failed period aborts at once even while a chunk waits for room, not at the write
/// timeout.
#[tokio::test(start_paused = true)]
async fn the_third_failed_period_aborts_while_a_chunk_waits_for_room() {
    let (rig, _store) = scripted(
        &[Reply::Fail],
        limits(|l| {
            l.idle_media_secs = 300;
            l.write_timeout_secs = 30;
        }),
        ShutdownSignal::never(),
    );
    let t0 = Instant::now();
    let (resp, mut end) = rig.get_on_connection(LIVE).await;
    let mut body = resp.into_body();
    assert!(chunk(&mut body).await.is_some());
    // A peer that keeps reading is never cut: one fragment every 4 s, taken.
    for seq in 1..=22u32 {
        tokio::time::sleep(secs(4)).await;
        rig.fake.fragment(0, seq);
        assert!(chunk(&mut body).await.is_some(), "cut at {seq}");
    }
    // At 88 s the peer stops reading: one chunk is queued, the next waits for room until 118 s.
    rig.fake.fragment(0, 100);
    tokio::time::sleep(MS).await;
    rig.fake.fragment(0, 101);
    tokio::time::timeout(secs(3600), end.aborted())
        .await
        .unwrap();
    assert_eq!(Instant::now().duration_since(t0), secs(90));
    drop(end);
    drop(body);
    until("released", || released(&rig)).await;
}

/// The end that answers the service stop is not raced against the re-validation: a revoke that
/// arrives while the `wlnd` 5 waits does not turn it into a `wlnd` 4.
#[tokio::test(start_paused = true)]
async fn the_end_that_answers_the_service_stop_stays_wlnd_5() {
    let (trigger, signal) = shutdown_channel();
    let (rig, _store) = scripted(
        &[Reply::Revoked],
        limits(|l| {
            l.idle_media_secs = 300;
            l.write_timeout_secs = 30;
        }),
        signal,
    );
    let mut body = rig.get(LIVE).await.into_body();
    assert!(chunk(&mut body).await.is_some());
    tokio::time::sleep(secs(1)).await;
    rig.fake.fragment(0, 1);
    tokio::time::sleep(secs(1)).await;
    rig.fake.fragment(0, 2);
    tokio::time::sleep(secs(8)).await;
    trigger.fire();
    // The revoke (30 s) comes while the `wlnd` 5 waits for room (until 31 s).
    tokio::time::sleep(secs(20) + 500 * MS).await;
    assert!(chunk(&mut body).await.is_some());
    assert_eq!(chunk(&mut body).await.unwrap(), wlnd(5));
    assert!(chunk(&mut body).await.is_none());
    until("released", || released(&rig)).await;
}

/// ADR 0007 section 9 as amended by #490: the ticks fall at `L + 30 s k`, `L` being the start of
/// the request's own credential lookup, not the start of the stream (a subscribe that takes 10 s
/// does not push them), never at once; and every one asks through the authenticated share, so the
/// pre-auth share (`find`) is used by the layer alone.
#[tokio::test(start_paused = true)]
async fn the_ticks_count_from_l_and_use_the_authenticated_share() {
    let (rig, store) = scripted(
        &[Reply::Valid],
        limits(|l| {
            l.idle_media_secs = 300;
            l.sub_start_secs = 15;
        }),
        ShutdownSignal::never(),
    );
    *rig.fake.0.delay.lock().unwrap() = secs(10);
    let t0 = Instant::now();
    let mut body = rig.get(LIVE).await.into_body();
    assert_eq!(
        Instant::now().duration_since(t0),
        secs(10),
        "the stream starts late"
    );
    assert!(chunk(&mut body).await.is_some());
    tokio::time::sleep(secs(20).saturating_sub(MS)).await;
    assert!(
        store.rechecks_since(t0).is_empty(),
        "a check before L + 30 s"
    );
    tokio::time::sleep(secs(100)).await;
    assert_eq!(
        store.rechecks_since(t0),
        vec![secs(30), secs(60), secs(90), secs(120)]
    );
    assert_eq!(
        store.finds.load(Ordering::SeqCst),
        1,
        "a re-validation took the pre-auth share"
    );
    assert_eq!(rig.settings.open_streams(), 1);
}

/// A stream that ended stops re-validating: nothing outlives it.
#[tokio::test(start_paused = true)]
async fn an_ended_stream_stops_re_validating() {
    let (rig, store) = scripted(&[Reply::Valid], long_idle(), ShutdownSignal::never());
    let t0 = Instant::now();
    let resp = rig.get(LIVE).await;
    tokio::time::sleep(secs(10)).await;
    drop(resp);
    until("released", || released(&rig)).await;
    tokio::time::sleep(secs(300)).await;
    assert!(store.rechecks_since(t0).is_empty(), "a check after the end");
}

/// A router that gives the handler no way to re-validate, or no `L`, refuses (fail closed) and
/// holds nothing; with both it streams.
#[tokio::test(start_paused = true)]
async fn without_a_checker_or_the_lookup_start_the_route_refuses_and_holds_nothing() {
    async fn stand_in(mut req: Request, next: Next) -> Response {
        let omit = req
            .headers()
            .get("x-test-omit")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let tokens = Token::generate().unwrap();
        if omit != "start" {
            req.extensions_mut().insert(LookupStart(Instant::now()));
        }
        if omit != "checker" {
            let checker: Arc<dyn Revalidate> = Arc::new(AuthRevalidator::new(
                Arc::new(Scripted::new(&[tokens], &[])),
                None,
            ));
            req.extensions_mut().insert(checker);
        }
        req.extensions_mut().insert(Caller::Token {
            role: Role::Viewer,
            id: "stand-in".to_owned(),
        });
        next.run(req).await
    }
    let fake = super::Fake::default();
    let settings = LiveSettings::new(fake.clone(), long_idle(), ShutdownSignal::never());
    let dir = super::FakeDirectory {
        cameras: vec![camera("cam-a", Some("/sub"))],
        ..super::FakeDirectory::default()
    };
    let ports = Arc::new(CameraPorts {
        directory: dir,
        status: FakeStatus::default(),
    });
    let app: Router = with_live(
        Router::new()
            .route(
                "/api/v1/cameras/{id}/live",
                get(crate::live::live_stream::<super::FakeDirectory, FakeStatus>),
            )
            .with_state(ports)
            .layer(middleware::from_fn(stand_in))
            .layer(Extension(settings.clone())),
        settings.clone(),
    );
    for (omit, status) in [
        ("checker", StatusCode::SERVICE_UNAVAILABLE),
        ("start", StatusCode::SERVICE_UNAVAILABLE),
        ("", StatusCode::OK),
    ] {
        let (control, _end) = connection_control(secs(120));
        let mut req = request(LIVE, None);
        req.headers_mut()
            .insert("x-test-omit", omit.parse().unwrap());
        req.extensions_mut().insert(control);
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), status, "omit {omit:?}");
        if status != StatusCode::OK {
            assert_eq!(settings.open_streams(), 0, "omit {omit:?}: a slot is held");
            assert!(fake.calls().is_empty(), "omit {omit:?}: subscribed");
        }
    }
}
