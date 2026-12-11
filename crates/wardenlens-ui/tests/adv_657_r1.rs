//! #657 round 1 adversary (host): `Identity::on_retry_close` against a history oracle (TEST-8).
//!
//! The oracle keeps the whole event log and, at each retried close, reads the rule of ADR 0007 section 9 (#657 clause) off
//! it: count back over the closes since the last thing that starts the count over (any other close code, a close of a
//! connection that received a frame, a re-check answer), skipping closes that came while a re-check ran; the close that
//! makes the count reach `REFUSED_RECHECK_AFTER` starts a re-check. Mixed with the #653 revoke path, which shares
//! `rechecking` and `rechecked_under`. Round 2 adds the cause of the re-check: an Active answer is `Reconnect` after a `4401`
//! re-check and `ReconnectAfterBackoff` after a refused-close one (the oracle models it as `refused_cause`).

#![cfg(not(target_arch = "wasm32"))]

use proptest::prelude::*;
use wardenlens_ui::event_stream::{
    CLOSE_NO_FRAME, Identity, REFUSED_RECHECK_AFTER, Recheck, Recovery, Revoke,
};

const TOKENS: [&str; 3] = ["tok-a", "tok-b", "tok-a "];
const CODES: [u16; 7] = [1006, 1006, 1006, 1000, 1001, 1011, 4000];

#[derive(Debug, Clone)]
enum Op {
    Connect(Option<usize>),
    Frame,
    Close(usize, Option<usize>),
    Revoke(Option<usize>),
    Answer(u8),
    Moved(Option<usize>),
}

fn token() -> impl Strategy<Value = Option<usize>> {
    prop::option::of(0..TOKENS.len())
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => token().prop_map(Op::Connect),
        1 => Just(Op::Frame),
        4 => (0..CODES.len(), token()).prop_map(|(c, t)| Op::Close(c, t)),
        1 => token().prop_map(Op::Revoke),
        1 => (0_u8..3).prop_map(Op::Answer),
        1 => token().prop_map(Op::Moved),
    ]
}

fn tok(i: Option<usize>) -> Option<&'static str> {
    i.and_then(|i| TOKENS.get(i).copied())
}

/// What happened, in order, as the oracle sees it.
#[derive(Clone, Copy)]
enum Ev {
    Connect,
    Frame,
    /// A retried close: its code, and whether a re-check ran when it came.
    Close(u16, bool),
    Answer,
}

/// The count of refused closes at the end of `log`, read from the log alone.
fn streak(log: &[Ev]) -> u32 {
    let mut n = 0_u32;
    // Walk back; a close's connection "had a frame" if a Frame appears between it and the Connect before it.
    for (i, ev) in log.iter().enumerate().rev() {
        match *ev {
            Ev::Answer => return n,
            Ev::Close(code, false) => {
                let framed = log
                    .iter()
                    .take(i)
                    .rev()
                    .take_while(|e| !matches!(e, Ev::Connect))
                    .any(|e| matches!(e, Ev::Frame));
                if code != CLOSE_NO_FRAME || framed {
                    return n;
                }
                n = n.saturating_add(1);
                if n >= REFUSED_RECHECK_AFTER {
                    // that close started a re-check, which only an answer ends; a later close during it is skipped
                    return n;
                }
            }
            Ev::Close(_, true) | Ev::Connect | Ev::Frame => {}
        }
    }
    n
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, ..ProptestConfig::default() })]

    #[test]
    fn adv657r1_on_retry_close_matches_a_history_oracle(ops in prop::collection::vec(op(), 1..300)) {
        let mut id = Identity::new();
        let mut log: Vec<Ev> = Vec::new();
        let mut rechecking = false;
        // Why the last re-check started (round 2): the oracle's own copy of `RecheckCause`, `Revoked` until a streak starts one.
        let mut refused_cause = false;
        let mut rechecked: Option<&'static str> = None;
        let mut opened: Option<&'static str> = None;
        for op in ops {
            match op {
                Op::Connect(t) => {
                    id.on_connect(tok(t));
                    opened = tok(t);
                    log.push(Ev::Connect);
                }
                Op::Frame => {
                    id.on_frame();
                    log.push(Ev::Frame);
                }
                Op::Close(c, t) => {
                    let code = CODES.get(c).copied().unwrap_or(CLOSE_NO_FRAME);
                    let now = tok(t);
                    log.push(Ev::Close(code, rechecking));
                    let want = !rechecking && streak(&log) >= REFUSED_RECHECK_AFTER;
                    if want {
                        rechecking = true;
                        rechecked = now;
                        refused_cause = true;
                    }
                    prop_assert_eq!(id.on_retry_close(code, now), want, "close {}", code);
                }
                Op::Revoke(t) => {
                    let now = tok(t);
                    let want = if rechecking {
                        Revoke::Wait
                    } else if now.is_none() || now == opened {
                        Revoke::EndSession
                    } else {
                        rechecking = true;
                        rechecked = now;
                        refused_cause = false;
                        Revoke::Recheck
                    };
                    prop_assert_eq!(id.on_revoke(now), want);
                }
                Op::Answer(a) => {
                    let (result, want) = match a {
                        0 if refused_cause => (Recheck::Active, Recovery::ReconnectAfterBackoff),
                        0 => (Recheck::Active, Recovery::Reconnect),
                        1 => (Recheck::Unauthenticated, Recovery::Ended),
                        _ => (Recheck::Failed, Recovery::Backoff),
                    };
                    prop_assert_eq!(id.on_recheck(result), want);
                    rechecking = false;
                    log.push(Ev::Answer);
                }
                Op::Moved(t) => {
                    let now = tok(t);
                    prop_assert_eq!(id.moved_since_recheck(now), now.is_some() && now != rechecked);
                }
            }
            let shown = format!("{id:?}");
            for t in TOKENS {
                prop_assert!(!shown.contains(t), "Debug shows a token: {}", shown);
            }
        }
    }
}
