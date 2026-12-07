//! The 30 s credential re-validation of a live video socket (ADR 0008 section 6, ticket #522) over
//! the fake wire, a scripted [`Revalidate`] and tokio's paused clock: no socket, no real time, no
//! sleep that is not virtual. The tick and failure logic itself is `revalidation::watch`'s own
//! (tested there and through the HTTP route); what is tested here is that the session loop joins
//! it: the `end` message and the `4401`, the `1011`, the release, the bound of every close and
//! that media is not held up by a checker that hangs.

use std::sync::Mutex;

use tokio::time::Instant;

use super::*;

/// What one scripted lookup does.
#[derive(Debug, Clone, Copy)]
enum Reply {
    Valid,
    Revoked,
    Fail,
    /// Never returns (a stalled store).
    Hang,
}

/// A [`Revalidate`] that answers from a script, each reply once and the last for ever, and notes
/// when it was asked.
struct Scripted {
    script: Mutex<Vec<Reply>>,
    calls: Mutex<Vec<Instant>>,
}

impl Scripted {
    fn new(script: &[Reply]) -> Arc<Self> {
        Arc::new(Self {
            script: Mutex::new(script.to_vec()),
            calls: Mutex::default(),
        })
    }

    fn calls(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

impl Revalidate for Scripted {
    fn check(
        self: Arc<Self>,
        _credential: Credential,
    ) -> BoxFuture<'static, Result<Verdict, CheckError>> {
        self.calls.lock().unwrap().push(Instant::now());
        let reply = {
            let mut script = self.script.lock().unwrap();
            if script.len() > 1 {
                script.remove(0)
            } else {
                script.first().copied().unwrap_or(Reply::Valid)
            }
        };
        Box::pin(async move {
            match reply {
                Reply::Valid => Ok(Verdict::Valid),
                Reply::Revoked => Ok(Verdict::Revoked),
                Reply::Fail => Err(CheckError::StoreFailed),
                Reply::Hang => std::future::pending().await,
            }
        })
    }
}

const fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// A session whose checker follows `script`; the media idle bound and the write timeout are far
/// off, so only the re-validation, the ping and the test's own wire decide what happens.
fn session(script: &[Reply]) -> (Running, Arc<Scripted>) {
    let checker = Scripted::new(script);
    let run = start(Setup {
        checker: checker.clone(),
        idle: secs(3600),
        ..Setup::default()
    });
    (run, checker)
}

impl Peer {
    /// The close that comes next, pings aside.
    async fn close_is(&mut self, code: u16) {
        match self.next_data().await {
            Some(Message::Close(Some(f))) => assert_eq!(f.code, code, "{f:?}"),
            other => panic!("expected a close {code}, got {other:?}"),
        }
    }

    /// The next message that is not a ping.
    async fn next_data(&mut self) -> Option<Message> {
        loop {
            match self.next().await {
                Some(Message::Ping(_)) => {}
                other => return other,
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Outcome {
    /// Still open, and nothing but pings sent, at 200 s.
    Open,
    /// `end` `auth` and then `4401` at this many seconds.
    Revoked(u64),
    /// `1011`, and no `end` message, at this many seconds.
    Failed(u64),
}

/// TEST-9: every outcome of a period and the ways they follow each other, with the close and its
/// instant (ADR 0008 section 6: a definite revoke ends the stream `auth`, the third consecutive
/// failed period closes `1011`, a success resets the count, a lookup that never returns makes
/// every later period a failed one).
#[tokio::test(start_paused = true)]
async fn every_outcome_sequence_ends_the_session_the_adr_way() {
    use Outcome::{Failed, Open, Revoked};
    use Reply::{Fail, Hang, Valid};
    let revoke = Reply::Revoked;
    let cases: [(&str, &[Reply], Outcome); 10] = [
        ("valid for ever", &[Valid], Open),
        ("revoked at the first period", &[revoke], Revoked(30)),
        ("valid then revoked", &[Valid, revoke], Revoked(60)),
        ("two failures then success", &[Fail, Fail, Valid], Open),
        (
            "failures and successes alternate",
            &[Fail, Valid, Fail, Fail, Valid],
            Open,
        ),
        ("three store failures", &[Fail], Failed(90)),
        ("a lookup that never returns", &[Hang, Valid], Failed(90)),
        (
            "two failures then a revoke",
            &[Fail, Fail, revoke],
            Revoked(90),
        ),
        (
            "the count starts again after a success",
            &[Fail, Fail, Valid, Fail, Fail, Fail],
            Failed(180),
        ),
        ("failure then revoke", &[Fail, revoke], Revoked(60)),
    ];
    for (name, script, outcome) in cases {
        let (mut run, _checker) = session(script);
        let t0 = Instant::now();
        run.started().await;
        match outcome {
            Open => {
                tokio::time::sleep(secs(200)).await;
                assert!(!run.task.is_finished(), "{name}: ended");
                while let Some(m) = run.peer.pending() {
                    assert!(matches!(m, Message::Ping(_)), "{name}: sent {m:?}");
                }
            }
            Revoked(at) => {
                let end = match run.peer.next_data().await {
                    Some(Message::Text(t)) => serde_json::from_str::<Value>(t.as_str()).unwrap(),
                    other => panic!("{name}: expected the end message, got {other:?}"),
                };
                assert_eq!(end, json!({"v":1,"type":"end","reason":"auth"}), "{name}");
                run.peer.close_is(4401).await;
                assert_eq!(Instant::now().duration_since(t0), secs(at), "{name}: when");
                run.peer.send(Message::Close(None));
                run.ended().await;
                assert!(run.released(), "{name}");
                assert!(run.peer.pending().is_none(), "{name}: more after the close");
            }
            Failed(at) => {
                // The close alone: no `end` message precedes a `1011`.
                match run.peer.next_data().await {
                    Some(Message::Close(Some(f))) => {
                        assert_eq!(f.code, 1011, "{name}: {f:?}");
                    }
                    other => panic!("{name}: expected a close 1011, got {other:?}"),
                }
                assert_eq!(Instant::now().duration_since(t0), secs(at), "{name}: when");
                run.peer.send(Message::Close(None));
                run.ended().await;
                assert!(run.released(), "{name}");
                assert!(run.peer.pending().is_none(), "{name}: more after the close");
            }
        }
    }
}

/// A checker that hangs does not hold the media up: every fragment is sent the moment it is
/// pushed, until the third period fails the session `1011` (the lookup runs on a task of its
/// own, never in this loop).
#[tokio::test(start_paused = true)]
async fn fragments_keep_arriving_while_the_checker_hangs() {
    let (mut run, checker) = session(&[Reply::Hang]);
    run.started().await;
    for second in (10..=80).step_by(10) {
        tokio::time::sleep(secs(10)).await;
        let pushed = Instant::now();
        run.push(fragment(b"F"));
        let got = run.peer.next_data().await;
        assert!(
            matches!(&got, Some(Message::Binary(b)) if b.as_ref() == b"F"),
            "{second} s: {got:?}"
        );
        assert_eq!(Instant::now(), pushed, "{second} s: the fragment waited");
    }
    assert_eq!(
        checker.calls(),
        1,
        "one lookup outstanding, the later periods skipped"
    );
    assert!(!run.task.is_finished());
    run.peer.close_is(1011).await;
    run.peer.send(Message::Close(None));
    run.ended().await;
    assert!(run.released());
}

/// The first period is due 30 s after `L`, the start of the upgrade's own lookup, not 30 s after
/// the session task started.
#[tokio::test(start_paused = true)]
async fn the_first_check_counts_from_the_start_of_the_upgrades_lookup() {
    let checker = Scripted::new(&[Reply::Revoked]);
    let mut run = start(Setup {
        checker: checker.clone(),
        idle: secs(3600),
        lookup_ago: secs(2),
        ..Setup::default()
    });
    let t0 = Instant::now();
    run.started().await;
    assert_eq!(
        run.peer
            .next_data()
            .await
            .map(|m| matches!(m, Message::Text(_))),
        Some(true)
    );
    assert_eq!(Instant::now().duration_since(t0), secs(28));
}

/// A revoke, like any end, drops the hub cursor at once and the end is delivered afterwards, and
/// so does a failure before its `1011`; the slot goes with the task.
#[tokio::test(start_paused = true)]
async fn a_revoke_or_a_failure_releases_the_subscription_before_the_close_is_delivered() {
    for (name, reply, at, pings) in [
        ("revoke", Reply::Revoked, 30, 1),
        ("failure", Reply::Fail, 90, 4),
    ] {
        let checker = Scripted::new(&[reply]);
        let mut run = start(Setup {
            checker,
            idle: secs(3600),
            write_timeout: secs(3600),
            metered: true,
            ..Setup::default()
        });
        // The init text, the init segment and the pings sent before the verdict.
        run.peer.allow(2 + pings);
        run.started().await;
        tokio::time::sleep(secs(at) + MS).await;
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            run.open.load(Ordering::SeqCst),
            0,
            "{name}: the cursor outlived the verdict"
        );
        assert_eq!(
            run.slots.open(),
            1,
            "{name}: the slot went before the task ended"
        );
        run.peer.allow(10);
        if name == "revoke" {
            assert_eq!(
                run.peer
                    .next_data()
                    .await
                    .map(|m| matches!(m, Message::Text(_))),
                Some(true)
            );
        }
        run.peer
            .close_is(if name == "revoke" { 4401 } else { 1011 })
            .await;
        run.peer.send(Message::Close(None));
        run.ended().await;
        assert!(run.released(), "{name}");
    }
}

/// TEST-9: every close of the re-validation is a send under `live.write_timeout_secs`, at 1 s and
/// at 3 s (not a fixed bound): a peer that stopped reading is dropped, with no close frame, that
/// long after the verdict.
#[tokio::test(start_paused = true)]
async fn the_revoke_and_failure_closes_are_bounded_by_the_write_timeout() {
    for limit in [secs(1), secs(3)] {
        for (name, reply, at) in [("revoke", Reply::Revoked, 30), ("failure", Reply::Fail, 90)] {
            let mut run = start(Setup {
                checker: Scripted::new(&[reply]),
                idle: secs(3600),
                write_timeout: limit,
                ..Setup::default()
            });
            run.started().await;
            // Stop reading shortly before the verdict (after the last ping, before the next).
            tokio::time::sleep(secs(at - 1)).await;
            run.peer.reading.send_replace(false);
            // The verdict at `at` starts a send that cannot finish; its bound is `limit`.
            tokio::time::sleep((secs(1) + limit).saturating_sub(2 * MS)).await;
            assert!(!run.task.is_finished(), "{name} {limit:?}: dropped early");
            run.dropped_within(4 * MS).await;
            assert!(run.released(), "{name} {limit:?}");
        }
    }
}

/// The re-validation is a stop between sends: a verdict that arrives while a fragment is being
/// written waits for the write (bounded by the write timeout), and then ends the stream before
/// the next fragment is taken, however much media is ready.
#[tokio::test(start_paused = true)]
async fn a_revoke_outranks_ready_media_and_waits_for_the_send_in_progress() {
    let mut run = start(Setup {
        checker: Scripted::new(&[Reply::Revoked]),
        idle: secs(3600),
        write_timeout: secs(3600),
        metered: true,
        ..Setup::default()
    });
    run.peer.allow(2);
    run.started().await;
    for _ in 0..5 {
        run.push(fragment(b"M"));
    }
    // The first fragment's send has no permit: the loop is inside it when the verdict comes.
    tokio::time::sleep(secs(31)).await;
    run.peer.allow(1);
    assert!(matches!(run.peer.next().await, Some(Message::Binary(_))));
    run.peer.allow(10);
    assert_eq!(
        run.peer
            .next_data()
            .await
            .map(|m| matches!(m, Message::Text(_))),
        Some(true),
        "a fragment was sent after the verdict"
    );
    run.peer.close_is(4401).await;
    run.peer.send(Message::Close(None));
    run.ended().await;
    assert!(run.released());
}

/// The service stop wins a tie with a revoke: the `end` says `shutdown`, and the close `1001`.
#[tokio::test(start_paused = true)]
async fn the_service_stop_outranks_a_revoke_found_at_the_same_time() {
    let (trigger, shutdown) = shutdown_channel();
    let mut run = start(Setup {
        checker: Scripted::new(&[Reply::Revoked]),
        idle: secs(3600),
        write_timeout: secs(3600),
        metered: true,
        shutdown,
        ..Setup::default()
    });
    run.peer.allow(2);
    run.started().await;
    run.push(fragment(b"M"));
    tokio::time::sleep(secs(31)).await;
    trigger.fire();
    run.peer.allow(1);
    assert!(matches!(run.peer.next().await, Some(Message::Binary(_))));
    run.peer.allow(10);
    assert_eq!(run.peer.text().await["reason"], "shutdown");
    run.peer.close_is(1001).await;
    run.peer.send(Message::Close(None));
    run.ended().await;
    assert!(run.released());
}

/// A session that ended stops re-validating: no lookup after the end.
#[tokio::test(start_paused = true)]
async fn an_ended_session_stops_re_validating() {
    let (mut run, checker) = session(&[Reply::Valid]);
    run.started().await;
    tokio::time::sleep(secs(31)).await;
    assert_eq!(checker.calls(), 1);
    run.push(LiveItem::End(LiveEndReason::Restarted));
    assert_eq!(
        run.peer
            .next_data()
            .await
            .map(|m| matches!(m, Message::Text(_))),
        Some(true)
    );
    run.peer.close_is(1000).await;
    run.peer.send(Message::Close(None));
    run.ended().await;
    tokio::time::sleep(secs(300)).await;
    assert_eq!(checker.calls(), 1, "a lookup after the session ended");
}
