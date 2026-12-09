//! Adversary round 1 for #604 (PR #629 at 53ddd92): the event socket's close-code table, its jittered backoff and the rule that
//! a snapshot alone does not reset it (ADR 0007 section 9). Public API only; synthetic values; no network, no real clock: every
//! "time" here is a number the test passes in.
//!
//! `EventLink::on_closed` (wasm) is modelled exactly: `close_action(code, synced)` then `Backoff::on_close(forgive, now,
//! jitter)`, and the next attempt is opened `delay` ms after the close (`on_connect`).
#![cfg(not(target_arch = "wasm32"))]
#![allow(
    clippy::arithmetic_side_effects,
    clippy::panic,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "test code over bounded synthetic values; a failing helper must fail the test loudly"
)]

use proptest::prelude::*;
use wardenlens_ui::event_stream::{
    Backoff, CloseAction, RECONNECT_MAX_MS, STABLE_MS, close_action, reconnect_delay_ms,
};

/// The server's `Retry-After` on a refused upgrade (`429` per principal, `503` global cap or slow lookup), seconds as ms.
const RETRY_AFTER_MS: i64 = 5_000;

/// What `EventLink::on_closed` does with a close: the delay, or `None` for a stop. (Round 2: whether the connection synced is
/// the `Backoff`'s own state now, so the `synced` argument is only kept for the call sites.)
fn on_closed(b: &mut Backoff, code: u16, _synced: bool, now: i64, jitter: u32) -> Option<u32> {
    match close_action(code) {
        CloseAction::SignedOut => None,
        CloseAction::Retry { server_asked } => Some(b.on_close(server_asked, now, jitter)),
    }
}

// ---- close codes: every code the event server can send (frame.rs, session.rs, revalidation/watch.rs) ----

#[test]
fn every_code_the_server_sends_maps_as_section_9_says() {
    use CloseAction::{Retry, SignedOut};
    // 4401: a definite revoke. Stop, whatever the connection had done.
    assert_eq!(close_action(4401), SignedOut);
    // 1011 ("server busy, retrying", never a login), 1008 (a data frame from the client, POLICY) and 1013 (try again later):
    // the server asked for time.
    for code in [1011, 1008, 1013] {
        assert_eq!(close_action(code), Retry { server_asked: true }, "{code}");
    }
    // 1001: shutdown and "no pong"; 1009: frame too big; 1006: no close frame or refused upgrade; 1000: normal.
    for code in [1001, 1009, 1006, 1000] {
        assert_eq!(
            close_action(code),
            Retry {
                server_asked: false
            },
            "{code}"
        );
    }
    // Neighbours of 4401 do not stop.
    for code in [4400, 4402, 4001, 1401, 4410] {
        assert_ne!(close_action(code), SignedOut, "{code}");
    }
}

// ---- 429 / 503 / 1013 honour the server's backoff (ticket #604 AC "Close codes") ----

/// A page that keeps being refused (every attempt is an upgrade answered `429` or `503`, which the browser sees as a close
/// 1006 before any snapshot) from the state `b` is in: the times of the attempts after the first refusal at t = 0.
fn refused_attempts(mut b: Backoff, jitter: u32, horizon: i64) -> Vec<i64> {
    let mut t = 0_i64;
    let mut attempts = Vec::new();
    loop {
        // The refusal at `t`: the attempt never synced.
        b.on_connect();
        let d = on_closed(&mut b, 1006, false, t, jitter).expect("1006 retries");
        t += i64::from(d);
        if t >= horizon {
            return attempts;
        }
        attempts.push(t);
    }
}

#[test]
fn a_refused_upgrade_is_not_retried_inside_the_servers_retry_after_from_a_fresh_page() {
    // ADR 0007 section 9: the next upgrade over a cap gets `429`/`503` with `Retry-After: 5`. Ticket #604: "429 and 1013
    // honour the server's backoff". The browser cannot read the header, so the only way to honour it is a delay of at least
    // 5 s after a close that never synced. A fresh page (a 5th tab over the per-principal cap of 4, before #626) at the
    // longest jitter:
    let attempts = refused_attempts(Backoff::new(), 999, RETRY_AFTER_MS);
    assert!(
        attempts.is_empty(),
        "attempts inside the 5 s Retry-After of the first refusal (ms): {attempts:?}"
    );
}

#[test]
fn a_refused_upgrade_after_a_forgiven_connection_is_not_retried_inside_the_retry_after() {
    // A page that was live for an hour; the service restarts (1001), and its reconnect is refused with `503` (every tab of
    // every user reconnects at once, over the global cap). The 1001 is forgiven, so the failures start over.
    let mut b = Backoff::new();
    b.on_connect();
    b.on_snapshot(0);
    let d = on_closed(&mut b, 1001, true, 3_600_000, 0).expect("retries");
    assert!(d <= 1_000);
    let attempts = refused_attempts(b, 0, RETRY_AFTER_MS);
    assert!(
        attempts.is_empty(),
        "attempts inside the 5 s Retry-After of the first refusal (ms): {attempts:?}"
    );
}

#[test]
fn a_1013_try_again_later_after_a_stable_connection_waits_more_than_the_first_step() {
    // 1013 is "try again later" (ADR 0008 section 4: overload or lag). After a forgiven connection the failures are 0, so a
    // 1013 that comes next is answered with the shortest delay of all: half a second.
    let mut b = Backoff::new();
    b.on_connect();
    b.on_snapshot(0);
    on_closed(&mut b, 1001, true, STABLE_MS, 0);
    b.on_connect();
    b.on_snapshot(STABLE_MS + 600);
    let d = on_closed(&mut b, 1013, true, STABLE_MS + 700, 0).expect("retries");
    assert!(
        i64::from(d) >= RETRY_AFTER_MS,
        "a 1013 is retried after {d} ms"
    );
}

// ---- the backoff over time ----

#[test]
fn a_hello_snapshot_close_loop_reaches_the_cap_and_stays_there_for_ten_thousand_cycles() {
    // Multi-tick: the server closes 0 to STABLE_MS - 1 ms after each snapshot, with every close code but 4401.
    let codes = [1000_u16, 1001, 1006, 1008, 1009, 1011, 1013];
    let mut b = Backoff::new();
    let mut t = 0_i64;
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut delays = Vec::new();
    for i in 0..10_000 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        b.on_connect();
        t += 20;
        b.on_snapshot(t);
        t += i64::try_from(x % u64::try_from(STABLE_MS).unwrap()).unwrap();
        let code = codes[usize::try_from(x % 7).unwrap()];
        let jitter = u32::try_from(x % 1000).unwrap();
        let d = on_closed(&mut b, code, true, t, jitter).expect("not 4401");
        if i >= 5 {
            assert!(d >= RECONNECT_MAX_MS / 2, "cycle {i}: {d}");
        }
        assert!(d <= RECONNECT_MAX_MS);
        delays.push(d);
        t += i64::from(d);
    }
    // Never once a second: at least 15 s apart once at the cap.
    assert!(delays[5..].iter().all(|&d| d >= 15_000));
}

#[test]
fn a_server_that_holds_each_connection_just_past_stable_ms_reconnects_at_most_once_per_stable_ms() {
    // The forgiving rule's worst case: the reconnect (and its requery) rate is bounded by STABLE_MS + the delay.
    let mut b = Backoff::new();
    let mut t = 0_i64;
    let mut last_open: Option<i64> = None;
    for _ in 0..1_000 {
        b.on_connect();
        if let Some(prev) = last_open {
            assert!(t - prev >= STABLE_MS + 500, "{} ms apart", t - prev);
        }
        last_open = Some(t);
        b.on_snapshot(t);
        t += STABLE_MS;
        let d = on_closed(&mut b, 1001, true, t, 0).expect("retries");
        assert_eq!(d, 500);
        t += i64::from(d);
    }
}

#[test]
fn a_forward_clock_jump_only_drops_the_delay_to_the_first_step() {
    let mut b = Backoff::new();
    for i in 0..8 {
        b.on_connect();
        b.on_snapshot(i);
        on_closed(&mut b, 1006, true, i, 1000);
    }
    b.on_connect();
    b.on_snapshot(0);
    // The wall clock jumps by a year between the snapshot and the close.
    let d = on_closed(&mut b, 1006, true, 365 * 86_400_000, 1000).expect("retries");
    assert_eq!(d, 1_000);
    // And the very next quick close grows again.
    b.on_connect();
    b.on_snapshot(0);
    assert_eq!(on_closed(&mut b, 1006, true, 1, 1000), Some(2_000));
}

#[test]
fn a_close_without_a_new_snapshot_never_reuses_the_previous_connections_sync_time() {
    // Misuse order: a connection that synced long ago, closed, and then a second close with no connect or snapshot in between
    // (e.g. a refused reopen) must not count as stable.
    let mut b = Backoff::new();
    b.on_connect();
    b.on_snapshot(0);
    for _ in 0..3 {
        on_closed(&mut b, 1006, true, 1, 1000);
    }
    // No on_connect, no on_snapshot: the old sync time must be gone.
    assert_eq!(
        on_closed(&mut b, 1006, true, 10 * STABLE_MS, 1000),
        Some(8_000)
    );
    // A connect resets the sync time too.
    b.on_snapshot(0);
    b.on_connect();
    assert_eq!(
        on_closed(&mut b, 1006, true, 10 * STABLE_MS, 1000),
        Some(16_000)
    );
}

#[test]
fn extreme_clock_values_never_panic_and_never_forgive_backwards() {
    let vals = [
        i64::MIN,
        i64::MIN + 1,
        -1,
        0,
        1,
        STABLE_MS,
        i64::MAX - 1,
        i64::MAX,
    ];
    for &at in &vals {
        for &now in &vals {
            let mut b = Backoff::new();
            for _ in 0..3 {
                b.on_connect();
                on_closed(&mut b, 1006, false, 0, 1000);
            }
            b.on_connect();
            b.on_snapshot(at);
            let d = on_closed(&mut b, 1006, true, now, 1000).expect("retries");
            let forgiven = d == 1_000;
            let expect = (i128::from(now) - i128::from(at)) >= i128::from(STABLE_MS);
            assert_eq!(forgiven, expect, "at {at} now {now} d {d}");
        }
    }
}

/// A naive oracle of the rule in `Backoff`'s docs.
#[derive(Default)]
struct Oracle {
    failures: u32,
    synced_at: Option<i64>,
}

impl Oracle {
    fn close(&mut self, server_asked: bool, now: i64, jitter: u32) -> u32 {
        let unsynced = self.synced_at.is_none();
        if !server_asked
            && self
                .synced_at
                .is_some_and(|at| i128::from(now) - i128::from(at) >= i128::from(STABLE_MS))
        {
            self.failures = 0;
        }
        self.synced_at = None;
        let step = if self.failures >= 5 {
            30_000
        } else {
            1_000_u32 << self.failures
        };
        self.failures = self.failures.saturating_add(1);
        let half = step / 2;
        let delay = half + half * jitter.min(1000) / 1000;
        if server_asked || unsynced {
            delay.max(5_000 + 2_500 * jitter.min(1000) / 1000)
        } else {
            delay
        }
    }
}

#[derive(Debug, Clone)]
enum Op {
    Connect,
    Snapshot(i64),
    Close(u16, bool, i64, u32),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        Just(Op::Connect),
        (-100_000_i64..100_000).prop_map(Op::Snapshot),
        (
            prop::sample::select(vec![1000_u16, 1001, 1006, 1008, 1011, 1013, 4000, 4402]),
            any::<bool>(),
            -100_000_i64..100_000,
            0_u32..2_000,
        )
            .prop_map(|(c, s, t, j)| Op::Close(c, s, t, j)),
    ]
}

proptest! {
    #[test]
    fn backoff_agrees_with_a_naive_oracle(ops in prop::collection::vec(op(), 0..200)) {
        let mut b = Backoff::new();
        let mut o = Oracle::default();
        for op in ops {
            match op {
                Op::Connect => { b.on_connect(); o.synced_at = None; }
                Op::Snapshot(t) => { b.on_snapshot(t); o.synced_at.get_or_insert(t); }
                Op::Close(code, synced, t, j) => {
                    let _ = synced;
                    let CloseAction::Retry { server_asked } = close_action(code) else {
                        prop_assert!(false, "only 4401 stops");
                        unreachable!();
                    };
                    let got = b.on_close(server_asked, t, j);
                    let want = o.close(server_asked, t, j);
                    prop_assert_eq!(got, want);
                    prop_assert!((500..=RECONNECT_MAX_MS).contains(&got));
                }
            }
        }
    }

    #[test]
    fn the_delay_is_monotone_in_failures_and_jitter(f in 0_u32..64, j in 0_u32..1000) {
        prop_assert!(reconnect_delay_ms(f, j) <= reconnect_delay_ms(f, j + 1));
        prop_assert!(reconnect_delay_ms(f, j) <= reconnect_delay_ms(f + 1, j));
    }
}
