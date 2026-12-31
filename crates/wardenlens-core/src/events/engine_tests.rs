//! The ADR 0007 scenario table as tests (section 4 and appendix B): every scenario with its exact
//! expected records, the tick-phase table, the boundaries, the caps and one test per error and
//! end-reason variant.

use super::harness::*;
use super::*;
use crate::events::{
    Change, EndReason, EventId, EventKind, EventSource, EventSources, RawSignal, SignalState,
};

const MAX_WALL_OFF: i64 = 4_102_444_799_999 - T0;

/// One row of the scenario table.
struct Sc {
    name: &'static str,
    hold: u64,
    max: u64,
    burst: u64,
    evs: Vec<Ev>,
    end: u64,
    expect: Vec<Rec>,
    /// True when the output cannot depend on the tick schedule (S8 and S8b are order-dependent).
    phase: bool,
}

fn sc(name: &'static str, hold: u64, evs: Vec<Ev>, end: u64, expect: Vec<Rec>) -> Sc {
    Sc {
        name,
        hold,
        max: 600_000,
        burst: 10,
        evs,
        end,
        expect,
        phase: true,
    }
}

/// Ten quick open and close pairs (hold 0) that empty a burst-10 bucket.
fn ten_pairs() -> Vec<Ev> {
    let mut v = Vec::new();
    for i in 0..10u64 {
        v.push(at(i * 100, act(A)));
        v.push(at(i * 100 + 50, ina(A)));
    }
    v
}

fn ten_pair_records() -> Vec<Rec> {
    let mut v = Vec::new();
    for i in 0..10i64 {
        v.push(opened(i * 100, bit(A)));
        v.push(closed(i * 100, i * 100 + 50, EndReason::Stopped, bit(A)));
    }
    v
}

fn after_ten(extra: Vec<Ev>) -> Vec<Ev> {
    let mut v = ten_pairs();
    v.extend(extra);
    v
}

fn with_ten(extra: Vec<Rec>) -> Vec<Rec> {
    let mut v = ten_pair_records();
    v.extend(extra);
    v
}

fn basic_scenarios() -> Vec<Sc> {
    let stopped = EndReason::Stopped;
    let (a, b) = (bit(A), bit(B));
    vec![
        sc(
            "S1 flap",
            5000,
            vec![
                at(0, act(A)),
                at(1000, ina(A)),
                at(3000, act(A)),
                at(4000, ina(A)),
            ],
            100_000,
            vec![opened(0, a), closed(0, 4000, stopped, a)],
        ),
        sc(
            "S1b hold boundary: 8,999 merges, 14,000 (exactly the deadline) does not",
            5000,
            vec![
                at(0, act(A)),
                at(4000, ina(A)),
                at(8999, act(A)),
                at(9000, ina(A)),
                at(14_000, act(A)),
                at(14_500, ina(A)),
            ],
            100_000,
            vec![
                opened(0, a),
                closed(0, 9000, stopped, a),
                opened(14_000, a),
                closed(14_000, 14_500, stopped, a),
            ],
        ),
        sc(
            "S2 two sources",
            5000,
            vec![
                at(0, act(A)),
                at(1000, act(B)),
                at(2000, ina(A)),
                at(61_000, ina(B)),
            ],
            100_000,
            vec![
                opened(0, a),
                updated(0, a | b),
                closed(0, 61_000, stopped, a | b),
            ],
        ),
    ]
}

fn latch_scenarios() -> Vec<Sc> {
    let stopped = EndReason::Stopped;
    let (a, b) = (bit(A), bit(B));
    vec![
        sc(
            "S3 per-source latch",
            5000,
            vec![
                at(0, act(A)),
                at(600_000, In::Tick),
                at(700_000, act(B)),
                at(710_000, act(A)),
                at(720_000, ina(A)),
                at(730_000, act(A)),
                at(740_000, ina(B)),
                at(741_000, ina(A)),
            ],
            900_000,
            vec![
                opened(0, a),
                closed(0, 600_000, EndReason::MaxDuration, a),
                opened(700_000, b),
                updated(700_000, a | b),
                closed(700_000, 741_000, stopped, a | b),
            ],
        ),
        sc(
            "S3b max during hold: no latch, the later Active opens",
            5000,
            vec![
                at(0, act(A)),
                at(598_000, ina(A)),
                at(602_000, act(A)),
                at(603_500, ina(A)),
            ],
            700_000,
            vec![
                opened(0, a),
                closed(0, 598_000, stopped, a),
                opened(602_000, a),
                closed(602_000, 603_500, stopped, a),
            ],
        ),
        sc(
            "S3c latch holds: a second Active after the max close opens nothing",
            5000,
            vec![at(0, act(A)), at(610_000, act(A))],
            700_000,
            vec![opened(0, a), closed(0, 600_000, EndReason::MaxDuration, a)],
        ),
        sc(
            "S3d coinciding hold and max deadlines: stopped, no latch",
            5000,
            vec![
                at(0, act(A)),
                at(595_000, ina(A)),
                at(601_000, act(A)),
                at(602_000, ina(A)),
            ],
            700_000,
            vec![
                opened(0, a),
                closed(0, 595_000, stopped, a),
                opened(601_000, a),
                closed(601_000, 602_000, stopped, a),
            ],
        ),
    ]
}

fn lost_scenarios() -> Vec<Sc> {
    let stopped = EndReason::Stopped;
    let (a, b) = (bit(A), bit(B));
    vec![
        sc(
            "S4 lost closes as source_lost",
            5000,
            vec![at(0, act(A)), at(2000, lost(A))],
            100_000,
            vec![opened(0, a), closed(0, 2000, EndReason::SourceLost, a)],
        ),
        sc(
            "S4b lost with another source active keeps the event",
            5000,
            vec![at(0, act(A)), at(0, act(B)), at(2000, lost(A))],
            100_000,
            vec![opened(0, a), updated(0, a | b)],
        ),
        sc(
            "S4c lost inside a hold is a no-op: stopped at the stop",
            5000,
            vec![at(0, act(A)), at(1000, ina(A)), at(2000, lost(A))],
            100_000,
            vec![opened(0, a), closed(0, 1000, stopped, a)],
        ),
        sc(
            "S5 forward wall step: clamped to one hour, closed on the monotonic deadline",
            5000,
            vec![at(0, act(A)), (10_000, Some(7_200_000), ina(A))],
            100_000,
            vec![opened(0, a), closed(0, 3_600_000, stopped, a)],
        ),
        sc(
            "S5b backward wall step: ended = started, never before",
            5000,
            vec![(5000, Some(5000), act(A)), (6000, Some(1000), ina(A))],
            100_000,
            vec![opened(5000, a), closed(5000, 5000, stopped, a)],
        ),
        sc("S6 stray stop", 5000, vec![at(0, ina(A))], 100_000, vec![]),
    ]
}

fn misc_scenarios() -> Vec<Sc> {
    let stopped = EndReason::Stopped;
    let a = bit(A);
    vec![
        sc(
            "S7 hold 0 never merges",
            0,
            vec![
                at(0, act(A)),
                at(1000, ina(A)),
                at(1000, act(A)),
                at(1001, ina(A)),
                at(1002, act(A)),
                at(1003, ina(A)),
            ],
            100_000,
            vec![
                opened(0, a),
                closed(0, 1000, stopped, a),
                opened(1000, a),
                closed(1000, 1001, stopped, a),
                opened(1002, a),
                closed(1002, 1003, stopped, a),
            ],
        ),
        sc(
            "S12 reconnect inside the hold re-joins the same event, no token",
            5000,
            vec![
                at(0, act(A)),
                at(1000, ina(A)),
                at(1500, lost(A)),
                at(2000, act(A)),
                at(3000, ina(A)),
            ],
            100_000,
            vec![opened(0, a), closed(0, 3000, stopped, a)],
        ),
        sc(
            "S15 end time saturates at the largest UnixMs",
            5000,
            vec![(0, Some(MAX_WALL_OFF - 1000), act(A))],
            700_000,
            vec![
                opened(MAX_WALL_OFF - 1000, a),
                closed(MAX_WALL_OFF - 1000, MAX_WALL_OFF, EndReason::MaxDuration, a),
            ],
        ),
    ]
}

fn deferred_scenarios() -> Vec<Sc> {
    let stopped = EndReason::Stopped;
    let a = bit(A);
    vec![
        sc(
            "A1 deferred open keeps its original start and its max_open runs from it",
            0,
            after_ten(vec![at(1000, act(A))]),
            700_000,
            with_ten(vec![
                opened(1000, a),
                closed(1000, 601_000, EndReason::MaxDuration, a),
            ]),
        ),
        sc(
            "A2 hold 0: queued activities never merge",
            0,
            after_ten(vec![
                at(1000, act(A)),
                at(1050, ina(A)),
                at(1100, act(A)),
                at(1150, ina(A)),
            ]),
            100_000,
            with_ten(vec![
                opened(1000, a),
                closed(1000, 1050, stopped, a),
                opened(1100, a),
                closed(1100, 1150, stopped, a),
            ]),
        ),
    ]
}

fn pending_lost_scenarios() -> Vec<Sc> {
    let stopped = EndReason::Stopped;
    let a = bit(A);
    let mut s = vec![
        sc(
            "A3 lost on a pending open: source_lost when it opens",
            0,
            after_ten(vec![at(1000, act(A)), at(2000, lost(A))]),
            100_000,
            with_ten(vec![
                opened(1000, a),
                closed(1000, 2000, EndReason::SourceLost, a),
            ]),
        ),
        sc(
            "A3b lost inside a pending hold is a no-op",
            0,
            after_ten(vec![at(1000, act(A)), at(1050, ina(A)), at(2000, lost(A))]),
            100_000,
            with_ten(vec![opened(1000, a), closed(1000, 1050, stopped, a)]),
        ),
        sc(
            "A3c lost applies to the newest pending entry only",
            0,
            after_ten(vec![
                at(1000, act(A)),
                at(1050, ina(A)),
                at(1100, act(A)),
                at(2000, lost(A)),
            ]),
            100_000,
            with_ten(vec![
                opened(1000, a),
                closed(1000, 1050, stopped, a),
                opened(1100, a),
                closed(1100, 2000, EndReason::SourceLost, a),
            ]),
        ),
    ];
    // A2b: burst 1, hold 5 s.
    s.push(Sc {
        burst: 1,
        ..sc(
            "A2b pending flap merges inside the hold, not after",
            5000,
            vec![
                at(0, act(A)),
                at(1000, ina(A)),
                at(7000, act(A)),
                at(7500, ina(A)),
                at(9000, act(A)),
                at(9500, ina(A)),
                at(15_000, act(A)),
                at(15_500, ina(A)),
            ],
            100_000,
            vec![
                opened(0, a),
                closed(0, 1000, stopped, a),
                opened(7000, a),
                closed(7000, 9500, stopped, a),
                opened(15_000, a),
                closed(15_000, 15_500, stopped, a),
            ],
        )
    });
    s
}

fn pending_hold_scenarios() -> Vec<Sc> {
    let stopped = EndReason::Stopped;
    let a = bit(A);
    // A2c: as A2b, but the third activity comes at 14,900: the pending open that opened at its token (10,000)
    // holds from its stop's mono (9,500 + 5 s = 14,500), not from the token instant, so it is already closed.
    vec![Sc {
        burst: 1,
        ..sc(
            "A2c a pending open's hold counts from its stop, not from its token",
            5000,
            vec![
                at(0, act(A)),
                at(1000, ina(A)),
                at(7000, act(A)),
                at(7500, ina(A)),
                at(9000, act(A)),
                at(9500, ina(A)),
                at(14_900, act(A)),
                at(15_500, ina(A)),
            ],
            100_000,
            vec![
                opened(0, a),
                closed(0, 1000, stopped, a),
                opened(7000, a),
                closed(7000, 9500, stopped, a),
                opened(14_900, a),
                closed(14_900, 15_500, stopped, a),
            ],
        )
    }]
}

fn r1_scenarios() -> Vec<Sc> {
    let stopped = EndReason::Stopped;
    let (a, b) = (bit(A), bit(B));
    // R1: burst 1, hold 1 s, max_open 30 s (below the configured minimum on purpose).
    vec![Sc {
        burst: 1,
        max: 30_000,
        ..sc(
            "R1 bucket phase",
            1000,
            vec![
                at(21_567, act(A)),
                at(25_734, ina(A)),
                at(29_494, act(B)),
                at(29_816, ina(B)),
                at(37_230, act(A)),
                at(44_529, act(B)),
            ],
            200_000,
            vec![
                opened(21_567, a),
                closed(21_567, 25_734, stopped, a),
                opened(29_494, b),
                closed(29_494, 29_816, stopped, b),
                opened(37_230, a),
                updated(37_230, a | b),
                closed(37_230, 67_230, EndReason::MaxDuration, a | b),
            ],
        )
    }]
}

fn bucket_scenarios() -> Vec<Sc> {
    let stopped = EndReason::Stopped;
    let a = bit(A);
    let mut s = Vec::new();
    // G1: burst 3, hold 0: three quick events, a fourth deferred to its token (10,000), a 100 s gap, three more.
    let mut g1 = Vec::new();
    for t in [0u64, 100, 200, 300, 100_300, 100_400, 100_500] {
        g1.push(at(t, act(A)));
        g1.push(at(t + 50, ina(A)));
    }
    let mut g1e = Vec::new();
    for t in [0i64, 100, 200, 300, 100_300, 100_400, 100_500] {
        g1e.push(opened(t, a));
        g1e.push(closed(t, t + 50, stopped, a));
    }
    s.push(Sc {
        burst: 3,
        ..sc("G1 long gap loses no token", 0, g1, 200_000, g1e)
    });
    // B2: burst 2: a refill that fills the bucket to exactly the burst restarts the clock at the take (15,000),
    // so the 20,000 take leaves no token for 20,100 (a mutant that advances the anchor by whole periods
    // would have one).
    s.push(Sc {
        burst: 2,
        ..sc(
            "B2 a refill to exactly the burst restarts the clock",
            0,
            vec![
                at(0, act(A)),
                at(50, ina(A)),
                at(15_000, act(A)),
                at(15_050, ina(A)),
                at(20_000, act(A)),
                at(20_050, ina(A)),
                at(20_100, act(A)),
                at(20_150, ina(A)),
            ],
            100_000,
            vec![
                opened(0, a),
                closed(0, 50, stopped, a),
                opened(15_000, a),
                closed(15_000, 15_050, stopped, a),
                opened(20_000, a),
                closed(20_000, 20_050, stopped, a),
                opened(20_100, a),
                closed(20_100, 20_150, stopped, a),
            ],
        )
    });
    s
}

fn idle_scenarios() -> Vec<Sc> {
    let stopped = EndReason::Stopped;
    let a = bit(A);
    let mut s = Vec::new();
    // B1: burst 2, hold 0, after 60 s idle: two at once, the third at its token (70,000).
    s.push(Sc {
        burst: 2,
        ..sc(
            "B1 idle time earns no credit beyond the burst",
            0,
            vec![
                at(60_000, act(A)),
                at(60_050, ina(A)),
                at(60_100, act(A)),
                at(60_150, ina(A)),
                at(60_200, act(A)),
                at(60_250, ina(A)),
            ],
            200_000,
            vec![
                opened(60_000, a),
                closed(60_000, 60_050, stopped, a),
                opened(60_100, a),
                closed(60_100, 60_150, stopped, a),
                opened(60_200, a),
                closed(60_200, 60_250, stopped, a),
            ],
        )
    });
    // S10 / S13: eleven quick motion pairs (hold 0), person active at 1,500.
    let mut s10 = Vec::new();
    let mut s10e = Vec::new();
    for i in 0..11u64 {
        s10.push(at(i * 100, act(A)));
        s10.push(at(i * 100 + 50, ina(A)));
        let i = i64::try_from(i).unwrap();
        s10e.push(opened(i * 100, a));
        s10e.push(closed(i * 100, i * 100 + 50, stopped, a));
    }
    s10.push(at(1500, sig('a', PERSON, A, Op::Active)));
    s10.sort_by_key(|e| e.0);
    s10e.push(opened(1500, a).on('a', PERSON));
    s.push(sc(
        "S10/S13 per-kind bucket and deferred open",
        0,
        s10,
        20_000,
        s10e,
    ));
    s
}

fn scenarios() -> Vec<Sc> {
    let mut s = basic_scenarios();
    s.extend(latch_scenarios());
    s.extend(lost_scenarios());
    s.extend(misc_scenarios());
    s.extend(deferred_scenarios());
    s.extend(pending_lost_scenarios());
    s.extend(pending_hold_scenarios());
    s.extend(r1_scenarios());
    s.extend(idle_scenarios());
    s.extend(bucket_scenarios());
    s
}

#[test]
fn every_scenario_yields_its_exact_records() {
    for s in scenarios() {
        let got = run(policy(s.hold, s.max, s.burst), &s.evs, None, s.end);
        if !s.name.starts_with("S4b") && !s.name.starts_with("S10") {
            check(&got, 3_600_000, s.name); // S4b and S10 leave an event open on purpose
        }
        let want = s.expect.clone();
        assert_eq!(norm(got), norm(want), "{}", s.name);
    }
}

#[test]
fn every_phase_independent_scenario_is_identical_at_every_tick_schedule() {
    // P phase table: no ticks and a tick every 1, 7, 250 and 997 ms give the same normalised output.
    for s in scenarios().iter().filter(|s| s.phase) {
        let base = norm(run(policy(s.hold, s.max, s.burst), &s.evs, None, s.end));
        for p in [1u64, 7, 250, 997] {
            let got = norm(run(policy(s.hold, s.max, s.burst), &s.evs, Some(p), s.end));
            assert_eq!(base, got, "{} differs at tick period {p}", s.name);
        }
    }
}

#[test]
fn s1b_boundary_is_exact_to_the_millisecond() {
    // The stop at 4,000 has deadline 9,000. An Active at deadline - 1 merges; at the deadline it does not;
    // at deadline + 1 it does not (P5 boundaries, -1 / exact / +1), with no tick at all.
    for (delta, events) in [(-1i64, 1usize), (0, 2), (1, 2)] {
        let at_ms = u64::try_from(9000 + delta).unwrap();
        let evs = vec![
            at(0, act(A)),
            at(4000, ina(A)),
            at(at_ms, act(A)),
            at(at_ms + 1, ina(A)),
        ];
        let out = run(policy(5000, 600_000, 10), &evs, None, 100_000);
        let n = out.iter().filter(|r| r.change == OPENED).count();
        assert_eq!(n, events, "Active at deadline {delta:+} ms");
    }
}

#[test]
fn max_duration_boundary_is_exact_to_the_millisecond() {
    // max_open 600,000 from the open at mono 0: a Tick at 599,999 leaves it open, at 600,000 closes it
    // (deadlines are inclusive), at 600,001 it is closed with the same end (P5, -1 / exact / +1).
    for (tick, closed_expected) in [(599_999u64, false), (600_000, true), (600_001, true)] {
        let evs = vec![at(0, act(A))];
        let out = run(policy(5000, 600_000, 10), &evs, None, tick);
        let closed = out.iter().find(|r| r.change == CLOSED);
        assert_eq!(closed.is_some(), closed_expected, "tick at {tick}");
        if let Some(c) = closed {
            assert_eq!(c.end, Some(600_000));
            assert_eq!(c.reason, Some(EndReason::MaxDuration.code()));
        }
    }
}

#[test]
fn hold_zero_closes_at_once_and_hold_one_waits_a_millisecond() {
    let evs = vec![at(0, act(A)), at(10, ina(A))];
    let out = run(policy(0, 600_000, 10), &evs, None, 10);
    assert_eq!(out.iter().filter(|r| r.change == CLOSED).count(), 1);
    let out = run(policy(1, 600_000, 10), &evs, None, 10);
    assert_eq!(
        out.iter().filter(|r| r.change == CLOSED).count(),
        0,
        "hold 1 ms is not over at +0"
    );
    let out = run(policy(1, 600_000, 10), &evs, None, 11);
    assert_eq!(out.iter().filter(|r| r.change == CLOSED).count(), 1);
}

#[test]
fn s8_late_active_counts_as_arriving_at_the_last_mono() {
    let evs = vec![
        at(0, act(A)),
        at(1000, ina(A)),
        at(7000, In::Tick),
        (3000, Some(7100), act(A)), // queued behind the tick
    ];
    let mut e = engine(policy(5000, 600_000, 10));
    let mut out = Vec::new();
    for (m, w, i) in &evs {
        e.step(
            engine_input(*i, w.unwrap_or(i64::try_from(*m).unwrap()), *m),
            &mut out,
        );
    }
    let r: Vec<Rec> = out.iter().map(rec).collect();
    assert_eq!(
        r,
        vec![
            opened(0, bit(A)),
            closed(0, 1000, EndReason::Stopped, bit(A)),
            opened(7100, bit(A)),
        ]
    );
}

#[test]
fn s8b_late_stop_holds_from_the_last_mono() {
    // Hold starts at 7,000 (deadline 12,000, not 8,000): open at 9,000, closed at 12,000 at the stop's wall time.
    let mut e = engine(policy(5000, 600_000, 10));
    let mut out = Vec::new();
    e.step(engine_input(act(A), 0, 0), &mut out);
    e.step(engine_input(In::Tick, 7000, 7000), &mut out);
    e.step(engine_input(ina(A), 7100, 3000), &mut out);
    e.step(engine_input(In::Tick, 9000, 9000), &mut out);
    assert_eq!(out.iter().filter(|t| t.change == Change::Closed).count(), 0);
    e.step(engine_input(In::Tick, 11_999, 11_999), &mut out);
    assert_eq!(out.iter().filter(|t| t.change == Change::Closed).count(), 0);
    e.step(engine_input(In::Tick, 12_000, 12_000), &mut out);
    let last = out.last().map(rec);
    assert_eq!(last, Some(closed(0, 7100, EndReason::Stopped, bit(A))));
}

#[test]
fn s9_mono_near_u64_max_saturates_without_panic() {
    let mut e = engine(policy(5000, 600_000, 10));
    let mut out = Vec::new();
    e.step(engine_input(act(A), 0, u64::MAX - 5), &mut out);
    e.step(engine_input(ina(A), 1, u64::MAX - 4), &mut out);
    e.step(engine_input(In::Tick, 2, u64::MAX), &mut out);
    let r: Vec<Rec> = out.iter().map(rec).collect();
    assert_eq!(
        r,
        vec![opened(0, bit(A)), closed(0, 1, EndReason::Stopped, bit(A))]
    );
}

#[test]
fn s14_shutdown_closes_every_open_event_as_restart_and_discards_pending() {
    let mut e = engine(policy(5000, 600_000, 1));
    let mut out = Vec::new();
    e.step(engine_input(act(A), 0, 0), &mut out);
    e.step(
        engine_input(sig('b', MOTION, A, Op::Active), 0, 0),
        &mut out,
    );
    e.step(
        engine_input(sig('a', PERSON, A, Op::Active), 100, 100),
        &mut out,
    );
    e.step(
        engine_input(sig('a', PERSON, B, Op::Inactive), 150, 150),
        &mut out,
    );
    out.clear();
    e.step(engine_input(In::Shutdown, 500, 500), &mut out);
    assert_ne!(out.len(), 0);
    for t in &out {
        assert_eq!(t.change, Change::Closed);
        assert_eq!(t.event.end_reason(), Some(EndReason::Restart));
        assert_eq!(t.event.ended_at().map(UnixMs::as_i64), Some(T0 + 500));
    }
    assert_eq!(e.scheduled(), 0, "no deadline survives a shutdown");
    // pending opens are counted when discarded
    let mut e = engine(policy(0, 600_000, 1));
    let mut out = Vec::new();
    e.step(engine_input(act(A), 0, 0), &mut out);
    e.step(engine_input(ina(A), 10, 10), &mut out);
    e.step(engine_input(act(A), 20, 20), &mut out); // no token: pending
    assert_eq!(e.counters().pending_opens, 1);
    e.step(engine_input(In::Shutdown, 30, 30), &mut out);
    assert_eq!(e.counters().discarded_pending, 1);
    assert_eq!(
        out.len(),
        2,
        "one Opened, one Closed; the pending entry never opened"
    );
}

#[test]
fn s10_motion_bucket_does_not_starve_person_and_the_eleventh_is_deferred() {
    let s = scenarios()
        .into_iter()
        .find(|s| s.name.starts_with("S10"))
        .unwrap();
    let early = run(policy(0, 600_000, 10), &s.evs, None, 9_999);
    let motion = |v: &[Rec]| {
        v.iter()
            .filter(|r| r.kind == 1 && r.change == OPENED)
            .count()
    };
    assert_eq!(
        motion(&early),
        10,
        "the 11th Active is deferred, not dropped"
    );
    assert_eq!(
        early
            .iter()
            .filter(|r| r.kind == 2 && r.change == OPENED)
            .count(),
        1
    );
    let at_token = run(policy(0, 600_000, 10), &s.evs, None, 10_000);
    assert_eq!(
        motion(&at_token),
        11,
        "and it opens exactly when its token is due"
    );
    let late = at_token
        .iter()
        .rfind(|r| r.kind == 1 && r.change == OPENED)
        .unwrap();
    assert_eq!(late.start, 1000, "with its original started_at");
}

#[test]
fn a4_the_largest_step_emits_eight_per_key_in_deadline_order() {
    let kinds: Vec<EventKind> = EventKind::ALL
        .into_iter()
        .filter(|k| k.is_event_kind())
        .collect();
    assert_eq!(kinds.len(), 8);
    let cams: Vec<char> = ('a'..='z').collect();
    let mut e = engine(policy(0, 600_000, 4));
    let mut out = Vec::new();
    // Per key: 4 pairs open at once (bucket 4 -> 0), then 4 more pairs queue (starts 5000 + 100 j).
    for j in 0..8u64 {
        for cam in &cams {
            for kind in &kinds {
                let t = if j < 4 { j * 10 } else { 5000 + (j - 4) * 100 };
                e.step(
                    engine_input(
                        sig(*cam, *kind, A, Op::Active),
                        i64::try_from(t).unwrap(),
                        t,
                    ),
                    &mut out,
                );
                e.step(
                    engine_input(
                        sig(*cam, *kind, A, Op::Inactive),
                        i64::try_from(t + 5).unwrap(),
                        t + 5,
                    ),
                    &mut out,
                );
            }
        }
    }
    let keys = cams.len() * kinds.len();
    assert_eq!(e.key_count(), keys);
    assert_eq!(e.counters().pending_opens, u64::try_from(keys * 4).unwrap());
    assert_eq!(e.counters().coalesced_opens, 0);
    out.clear();
    e.step(engine_input(In::Tick, 50_000, 50_000), &mut out);
    assert_eq!(out.len(), 8 * keys, "one step, exactly 8 per key");
    assert!(out.len() <= 8 * keys + 8);
    // deadline order: token round r (10,000 x r) for every key in (camera, kind) order, then the next round
    let mut want = Vec::new();
    for j in 0..4i64 {
        for cam in &cams {
            for kind in &kinds {
                let start = 5000 + j * 100;
                want.push((*cam, kind.event_code().unwrap(), OPENED, start));
                want.push((*cam, kind.event_code().unwrap(), CLOSED, start));
            }
        }
    }
    let got: Vec<_> = out
        .iter()
        .map(|t| {
            let r = rec(t);
            (r.cam, r.kind, r.change, r.start)
        })
        .collect();
    assert_eq!(got, want);
    let seqs: Vec<u64> = out.iter().map(|t| t.seq).collect();
    assert!(seqs.windows(2).all(|w| w[1] == w[0] + 1));
}

#[test]
fn adr0002_reolink_baichuan_md_none_cadence_yields_the_counted_events() {
    // MD to none took 2, 2, 3, 4, 4, 5, 11 and 12 s (ADR 0002 section 2). One push per transition.
    let durations = [2u64, 2, 3, 4, 4, 5, 11, 12];
    for (gap_s, expected_events) in [(3u64, 1usize), (5, 8), (7, 8)] {
        // gaps below the 5 s hold merge everything; a gap of exactly the hold (5 s) splits (S1b boundary)
        let mut evs = Vec::new();
        let mut t = 0u64;
        for d in durations {
            evs.push(at(t, act(B)));
            t += d * 1000;
            evs.push(at(t, ina(B)));
            t += gap_s * 1000;
        }
        let out = run(policy(5000, 600_000, 10), &evs, None, t + 100_000);
        check(&out, 600_000, "reolink");
        assert_eq!(
            out.iter().filter(|r| r.change == OPENED).count(),
            expected_events,
            "MD/none pairs {gap_s} s apart"
        );
        assert_eq!(out.iter().filter(|r| r.change == UPDATED).count(), 0);
    }
}

#[test]
fn adr0002_dahua_start_stop_pairs_and_the_tapo_initialized_stream() {
    // Dahua: VideoMotion Start/Stop pairs 10 s apart: one event per pair.
    let mut evs = Vec::new();
    for i in 0..6u64 {
        evs.push(at(i * 20_000, act(C)));
        evs.push(at(i * 20_000 + 10_000, ina(C)));
    }
    let out = run(policy(5000, 600_000, 10), &evs, None, 300_000);
    assert_eq!(out.iter().filter(|r| r.change == OPENED).count(), 6);
    assert_eq!(out.iter().filter(|r| r.change == CLOSED).count(), 6);
    assert!(out.iter().all(|r| r.srcs == bit(C)));
    // Tapo: `Initialized` with IsMotion=true repeated every second is repeated Active: one event, no Updated.
    let mut evs: Vec<Ev> = (0..30u64).map(|i| at(i * 1000, act(A))).collect();
    evs.push(at(30_000, ina(A)));
    let out = run(policy(5000, 600_000, 10), &evs, None, 100_000);
    assert_eq!(
        out,
        vec![
            opened(0, bit(A)),
            closed(0, 30_000, EndReason::Stopped, bit(A))
        ]
    );
    // Tapo `Initialized` with IsMotion=false and nothing open: no event (S6).
    assert_eq!(
        run(policy(5000, 600_000, 10), &[at(0, ina(A))], None, 10_000).len(),
        0
    );
}

#[test]
fn pulse_opens_holds_for_the_hold_time_and_closes_as_stopped() {
    let evs = vec![at(0, sig('a', MOTION, C, Op::Pulse))];
    let eight = policy(5000, 600_000, 10);
    assert_eq!(
        run(eight, &evs, None, 4999),
        vec![opened(0, bit(C))],
        "open for the whole hold"
    );
    assert_eq!(
        run(eight, &evs, None, 5000),
        vec![opened(0, bit(C)), closed(0, 0, EndReason::Stopped, bit(C))]
    );
    // two pulses within the hold are one event
    let evs = vec![
        at(0, sig('a', MOTION, C, Op::Pulse)),
        at(4000, sig('a', MOTION, C, Op::Pulse)),
    ];
    let out = run(eight, &evs, None, 100_000);
    assert_eq!(out.iter().filter(|r| r.change == OPENED).count(), 1);
    assert_eq!(
        out.last(),
        Some(&closed(0, 4000, EndReason::Stopped, bit(C)))
    );
}

#[test]
fn two_sources_stopping_at_the_same_mono_hold_once() {
    let evs = vec![
        at(0, act(A)),
        at(0, act(B)),
        at(2000, ina(A)),
        at(2000, ina(B)),
    ];
    let out = run(policy(5000, 600_000, 10), &evs, None, 100_000);
    assert_eq!(
        out,
        vec![
            opened(0, bit(A)),
            updated(0, bit(A) | bit(B)),
            closed(0, 2000, EndReason::Stopped, bit(A) | bit(B)),
        ]
    );
}

#[test]
fn a_repeated_active_from_a_known_source_emits_nothing() {
    // The flapping-device flood guard: only a new source emits `Updated`.
    let mut evs = vec![at(0, act(A))];
    evs.extend((1..50u64).map(|i| at(i, act(A))));
    let out = run(policy(5000, 600_000, 10), &evs, None, 1000);
    assert_eq!(out, vec![opened(0, bit(A))]);
}

#[test]
fn source_merging_covers_every_source_pair() {
    // TEST-9: every ordered pair of distinct sources, the second joining: one Opened, one Updated with both bits.
    for first in [A, B, C] {
        for second in [A, B, C] {
            if first == second {
                continue;
            }
            let evs = vec![
                at(0, act(first)),
                at(10, act(second)),
                at(20, ina(first)),
                at(30, ina(second)),
            ];
            let out = run(policy(0, 600_000, 10), &evs, None, 100);
            let both = bit(first) | bit(second);
            assert_eq!(
                out,
                vec![
                    opened(0, bit(first)),
                    updated(0, both),
                    closed(0, 30, EndReason::Stopped, both)
                ],
                "{first} then {second}"
            );
        }
    }
}

#[test]
fn client_disconnect_is_counted_and_dropped_without_state() {
    let mut e = engine(policy(5000, 600_000, 10));
    let mut out = Vec::new();
    for n in 0..3 {
        e.step(
            engine_input(sig('a', EventKind::ClientDisconnect, A, Op::Active), n, 0),
            &mut out,
        );
    }
    assert_eq!(out.len(), 0);
    assert_eq!(e.counters().dropped_client_disconnect, 3);
    assert_eq!(e.key_count(), 0, "a rejected signal creates no state");
    assert_eq!(e.scheduled(), 0);
}

#[test]
fn unknown_camera_lost_and_stray_inputs_are_no_ops() {
    let mut e = engine(policy(5000, 600_000, 10));
    let mut out = Vec::new();
    e.step(engine_input(lost(A), 0, 0), &mut out);
    e.step(engine_input(In::Tick, 1, 1), &mut out);
    e.step(engine_input(In::Shutdown, 2, 2), &mut out);
    assert_eq!(out.len(), 0);
    assert_eq!(e.key_count(), 0, "Lost creates no key");
}

#[test]
fn every_event_kind_is_accepted_but_client_disconnect() {
    // TEST-9 over EventKind::ALL: exactly the kinds with an event code open an event.
    for kind in EventKind::ALL {
        let mut e = engine(policy(5000, 600_000, 10));
        let mut out = Vec::new();
        e.step(engine_input(sig('a', kind, A, Op::Active), 0, 0), &mut out);
        assert_eq!(out.len(), usize::from(kind.is_event_kind()), "{kind:?}");
        assert_eq!(out.first().map_or(kind, |t| t.event.kind()), kind);
    }
}

#[test]
fn key_cap_is_enforced_at_exactly_the_boundary() {
    // 1,024 cameras x 8 kinds = 8,192 keys is allowed; the 8,193rd is dropped and counted; an existing key still works.
    let kinds: Vec<EventKind> = EventKind::ALL
        .into_iter()
        .filter(|k| k.is_event_kind())
        .collect();
    let mut e = engine(policy(5000, 600_000, 10));
    let mut out = Vec::new();
    for c in 0..1024u32 {
        let cam = CameraId::new(&format!("c{c}")).unwrap();
        for kind in &kinds {
            let s = RawSignal::new(
                cam.clone(),
                *kind,
                EventSource::Onvif,
                SignalState::Active,
                arrival(T0, 0),
            );
            e.step(EngineInput::Signal(s), &mut out);
        }
    }
    assert_eq!(e.key_count(), MAX_ENGINE_KEYS);
    assert_eq!(e.counters().dropped_keys, 0);
    assert_eq!(out.len(), MAX_ENGINE_KEYS);
    let extra = RawSignal::new(
        CameraId::new("extra").unwrap(),
        EventKind::Motion,
        EventSource::Onvif,
        SignalState::Active,
        arrival(T0, 1),
    );
    out.clear();
    e.step(EngineInput::Signal(extra), &mut out);
    assert_eq!(out.len(), 0);
    assert_eq!(e.key_count(), MAX_ENGINE_KEYS);
    assert_eq!(e.counters().dropped_keys, 1);
    // an existing key keeps working at the cap
    let known = RawSignal::new(
        CameraId::new("c0").unwrap(),
        EventKind::Motion,
        EventSource::Baichuan,
        SignalState::Active,
        arrival(T0, 2),
    );
    e.step(EngineInput::Signal(known), &mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(out.first().map(|t| t.change), Some(Change::Updated));
    // and a Shutdown closes all 8,192 in one step (the step bound for a realistic large step)
    out.clear();
    e.step(engine_input(In::Shutdown, 5, 5), &mut out);
    assert_eq!(out.len(), MAX_ENGINE_KEYS);
}

#[test]
fn pending_queue_is_capped_at_four_and_further_activities_are_coalesced() {
    // burst 1, hold 0: the bucket is empty after one open; every later quick pair queues.
    let mut e = engine(policy(0, 600_000, 1));
    let mut out = Vec::new();
    e.step(engine_input(act(A), 0, 0), &mut out);
    e.step(engine_input(ina(A), 1, 1), &mut out);
    for j in 0..6u64 {
        let t = 100 + j * 100;
        e.step(engine_input(act(A), i64::try_from(t).unwrap(), t), &mut out);
        e.step(
            engine_input(ina(A), i64::try_from(t + 50).unwrap(), t + 50),
            &mut out,
        );
    }
    // 4 pending entries, the 5th and 6th activities coalesced into the newest (boundary: 4 fit, the 5th merges)
    assert_eq!(e.counters().pending_opens, 4);
    assert_eq!(e.counters().coalesced_opens, 2);
    // the four entries (the last spans the merged activities) open one per token and each closes
    out.clear();
    e.step(engine_input(In::Tick, 100_000, 100_000), &mut out);
    let starts: Vec<i64> = out
        .iter()
        .filter(|t| t.change == Change::Opened)
        .map(|t| t.event.started_at().as_i64() - T0)
        .collect();
    assert_eq!(starts, vec![100, 200, 300, 400]);
    // the coalesced entry's stop was cleared and re-recorded by the last Inactive (650), so it ends there
    let ends: Vec<i64> = out
        .iter()
        .filter(|t| t.change == Change::Closed)
        .map(|t| t.event.ended_at().unwrap().as_i64() - T0)
        .collect();
    assert_eq!(ends, vec![150, 250, 350, 650]);
}

#[test]
fn pending_queue_boundary_four_is_not_coalesced_and_five_is() {
    for (activities, pending, coalesced) in [(4u64, 4u64, 0u64), (5, 4, 1)] {
        let mut e = engine(policy(0, 600_000, 1));
        let mut out = Vec::new();
        e.step(engine_input(act(A), 0, 0), &mut out);
        e.step(engine_input(ina(A), 1, 1), &mut out);
        for j in 0..activities {
            let t = 100 + j * 100;
            e.step(engine_input(act(A), i64::try_from(t).unwrap(), t), &mut out);
            e.step(
                engine_input(ina(A), i64::try_from(t + 50).unwrap(), t + 50),
                &mut out,
            );
        }
        assert_eq!(
            e.counters().pending_opens,
            pending,
            "{activities} activities"
        );
        assert_eq!(
            e.counters().coalesced_opens,
            coalesced,
            "{activities} activities"
        );
    }
}

#[test]
fn exhausted_id_space_refuses_the_open_and_counts_it() {
    let last = EventId::new(i64::MAX.unsigned_abs()).unwrap();
    let mut e = Engine::new(policy(5000, 600_000, 10), last);
    let mut out = Vec::new();
    e.step(engine_input(act(A), 0, 0), &mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(out.first().map(|t| t.event.id()), Some(last));
    e.step(
        engine_input(sig('a', PERSON, A, Op::Active), 1, 1),
        &mut out,
    );
    assert_eq!(out.len(), 1, "no second id exists");
    assert_eq!(e.counters().dropped_ids_exhausted, 1);
}

#[test]
fn ids_count_up_from_the_first_id_in_output_order() {
    let mut e = Engine::new(policy(0, 600_000, 10), EventId::new(41).unwrap());
    let mut out = Vec::new();
    for i in 0..3u64 {
        e.step(engine_input(act(A), 0, i * 10), &mut out);
        e.step(engine_input(ina(A), 0, i * 10 + 5), &mut out);
    }
    let ids: Vec<u64> = out
        .iter()
        .filter(|t| t.change == Change::Opened)
        .map(|t| t.event.id().get())
        .collect();
    assert_eq!(ids, vec![41, 42, 43]);
    // a Closed carries the id of its Opened
    let closed_ids: Vec<u64> = out
        .iter()
        .filter(|t| t.change == Change::Closed)
        .map(|t| t.event.id().get())
        .collect();
    assert_eq!(closed_ids, ids);
}

#[test]
fn invalid_transition_is_counted_not_panicked_on() {
    // The engine never builds an event the model refuses; if it did (an empty source set here), it is counted.
    let mut sh = Shared {
        policy: policy(0, 1, 1),
        seq: 0,
        next_id: EventId::new(1).ok(),
        counters: EngineCounters::default(),
    };
    let e = OpenEv {
        id: EventId::new(1).unwrap(),
        seen: EventSources::EMPTY,
        started: UnixMs::new(T0).unwrap(),
        started_mono: 0,
        opened_mono: 0,
        hold: None,
        verdict: Verdict::None,
        second_look: false,
        complete: false,
        only_filter_off: false,
    };
    let cam = camera('a');
    let mut out = Vec::new();
    sh.emit(
        &mut out,
        Who {
            camera: &cam,
            kind: MOTION,
        },
        &e,
        Change::Opened,
        None,
        e.started,
    );
    assert_eq!(out.len(), 0);
    assert_eq!(sh.counters.invalid_transitions, 1);
    assert_eq!(sh.seq, 0, "a refused transition takes no seq");
}

#[test]
fn clamp_end_covers_every_bound() {
    let start = UnixMs::new(T0).unwrap();
    // below the start, at it, inside, at the cap -1/exact/+1, and past the largest UnixMs
    for (end, want) in [
        (T0 - 5, T0),
        (T0, T0),
        (T0 + 1, T0 + 1),
        (T0 + 3_599_999, T0 + 3_599_999),
        (T0 + 3_600_000, T0 + 3_600_000),
        (T0 + 3_600_001, T0 + 3_600_000),
        (i64::MAX, T0 + 3_600_000),
        (i64::MIN, T0),
    ] {
        assert_eq!(clamp_end(end, start).as_i64(), want, "end {end}");
    }
    let late = UnixMs::new(UnixMs::MAX.as_i64() - 1000).unwrap();
    assert_eq!(clamp_end(i64::MAX, late), UnixMs::MAX);
    assert_eq!(
        clamp_end(UnixMs::MAX.as_i64() - 999, late).as_i64(),
        UnixMs::MAX.as_i64() - 999
    );
    assert_eq!(clamp_end(UnixMs::MAX.as_i64(), late), UnixMs::MAX);
    assert_eq!(clamp_end(UnixMs::MAX.as_i64() + 1, late), UnixMs::MAX);
    assert_eq!(clamp_end(UnixMs::MAX.as_i64() - 1001, late), late);
}

#[test]
fn policy_bounds_are_exact_and_each_error_has_a_test() {
    let ok =
        |h: u64, m: u64| EnginePolicy::new(DurationMs::from_millis(h), DurationMs::from_millis(m));
    assert!(ok(0, 60_000).is_ok());
    assert!(ok(60_000, 3_600_000).is_ok());
    assert_eq!(ok(60_001, 600_000), Err(EnginePolicyError::HoldTooLong));
    assert_eq!(ok(5000, 59_999), Err(EnginePolicyError::MaxOpenTooShort));
    assert_eq!(ok(5000, 3_600_001), Err(EnginePolicyError::MaxOpenTooLong));
    let p = ok(1234, 70_000).unwrap();
    assert_eq!(
        (p.hold().as_millis(), p.max_open().as_millis()),
        (1234, 70_000)
    );
    let d = EnginePolicy::default();
    assert_eq!(
        (d.hold().as_millis(), d.max_open().as_millis()),
        (5000, 600_000)
    );
    for e in [
        EnginePolicyError::HoldTooLong,
        EnginePolicyError::MaxOpenTooShort,
        EnginePolicyError::MaxOpenTooLong,
    ] {
        let text = e.to_string();
        assert!(text.contains("ms"), "{text}");
    }
    assert_eq!(
        EnginePolicyError::HoldTooLong.to_string(),
        "hold is longer than 60000 ms"
    );
    assert_eq!(
        EnginePolicyError::MaxOpenTooShort.to_string(),
        "max_open is shorter than 60000 ms"
    );
    assert_eq!(
        EnginePolicyError::MaxOpenTooLong.to_string(),
        "max_open is longer than 3600000 ms"
    );
}

#[test]
fn every_end_reason_the_engine_can_produce_is_produced() {
    // Stopped, MaxDuration, SourceLost and Restart (P6); Abandoned belongs to the store's sweep.
    let mut seen = std::collections::BTreeSet::new();
    for s in scenarios() {
        for r in run(policy(s.hold, s.max, s.burst), &s.evs, None, s.end) {
            if let Some(code) = r.reason {
                seen.insert(code);
            }
        }
    }
    let mut e = engine(policy(5000, 600_000, 10));
    let mut out = Vec::new();
    e.step(engine_input(act(A), 0, 0), &mut out);
    e.step(engine_input(In::Shutdown, 1, 1), &mut out);
    seen.extend(
        out.iter()
            .filter_map(|t| t.event.end_reason())
            .map(EndReason::code),
    );
    let want: Vec<u8> = [
        EndReason::Stopped,
        EndReason::MaxDuration,
        EndReason::SourceLost,
        EndReason::Restart,
    ]
    .iter()
    .map(|r| r.code())
    .collect();
    assert_eq!(seen.into_iter().collect::<Vec<_>>(), want);
}

#[test]
fn latches_are_visible_and_clear_on_inactive_or_lost() {
    let mut e = engine(policy(5000, 600_000, 10));
    let mut out = Vec::new();
    e.step(engine_input(act(A), 0, 0), &mut out);
    e.step(engine_input(act(B), 0, 1), &mut out);
    e.step(engine_input(In::Tick, 600_000, 600_000), &mut out);
    let latched: Vec<_> = e
        .latched()
        .map(|(c, k, s)| (c.as_str().to_owned(), k, s))
        .collect();
    assert_eq!(
        latched,
        vec![
            ("a".to_owned(), MOTION, EventSource::Onvif),
            ("a".to_owned(), MOTION, EventSource::Baichuan),
        ]
    );
    assert_eq!(e.counters().latches_set, 2);
    e.step(engine_input(ina(A), 600_001, 600_001), &mut out);
    assert_eq!(
        e.latched().count(),
        1,
        "an Inactive clears that source's latch only"
    );
    e.step(engine_input(lost(B), 600_002, 600_002), &mut out);
    assert_eq!(e.latched().count(), 0, "a Lost clears the latch");
}

#[test]
fn a_latch_never_affects_another_camera_or_kind() {
    let mut e = engine(policy(5000, 600_000, 10));
    let mut out = Vec::new();
    e.step(engine_input(act(A), 0, 0), &mut out);
    e.step(engine_input(In::Tick, 600_000, 600_000), &mut out);
    out.clear();
    e.step(
        engine_input(sig('a', PERSON, A, Op::Active), 600_001, 600_001),
        &mut out,
    );
    e.step(
        engine_input(sig('b', MOTION, A, Op::Active), 600_002, 600_002),
        &mut out,
    );
    assert_eq!(out.len(), 2);
}

#[test]
fn w13_one_step_emits_a_close_then_a_deferred_open_with_consistent_mid_step_states() {
    // appendix B: hold 0, max_open 5,000, burst 1. A tick at 12,000 closes motion by max_open, opens the
    // deferred person and closes it again: three transitions in one step. A subscriber that locked between any
    // two of them (the round-5 design) saw a state the engine never had; the engine side of the fix is that
    // every PREFIX of the step folds to a state with at most one open event per key and ids that agree.
    let evs = vec![
        at(0, act(A)),
        at(0, sig('a', PERSON, A, Op::Active)),
        at(1, sig('a', PERSON, A, Op::Inactive)),
        at(2, sig('a', PERSON, A, Op::Active)),
        at(3, act(B)),
    ];
    let mut e = engine(policy(0, 5000, 1));
    let mut out = Vec::new();
    for (m, w, i) in &evs {
        e.step(
            engine_input(*i, w.unwrap_or(i64::try_from(*m).unwrap()), *m),
            &mut out,
        );
    }
    let before = out.len();
    e.step(engine_input(In::Tick, 12_000, 12_000), &mut out);
    let step: Vec<Rec> = out[before..].iter().map(rec).collect();
    assert_eq!(
        step.iter().map(|r| (r.kind, r.change)).collect::<Vec<_>>(),
        vec![(1, CLOSED), (2, OPENED), (2, CLOSED)]
    );
    assert_eq!(
        out[before..].iter().map(|t| t.seq).collect::<Vec<_>>(),
        (1..=3)
            .map(|n| u64::try_from(before).unwrap() + n)
            .collect::<Vec<_>>()
    );
    // the Updated at 3 ms (source B joins motion) is in the log, so a snapshot that missed it differs
    assert!(
        out.iter()
            .any(|t| t.change == Change::Updated && t.event.sources().bits() == bit(A) | bit(B))
    );
    // fold every prefix of the log; the engine's own open set equals the full fold
    let mut open: std::collections::BTreeMap<u64, (char, u8, u8)> =
        std::collections::BTreeMap::new();
    for t in &out {
        let r = rec(t);
        match t.change {
            Change::Closed => {
                open.remove(&t.event.id().get());
            }
            _ => {
                open.insert(t.event.id().get(), (r.cam, r.kind, r.srcs));
            }
        }
        let mut keys: Vec<(char, u8)> = open.values().map(|v| (v.0, v.1)).collect();
        keys.sort_unstable();
        let n = keys.len();
        keys.dedup();
        assert_eq!(keys.len(), n, "two open events on one key at seq {}", t.seq);
    }
    let engine_open: Vec<u64> = e.open_events().map(|o| o.id.get()).collect();
    assert_eq!(open.keys().copied().collect::<Vec<_>>(), engine_open);
}

#[test]
fn open_events_reports_the_open_set_and_nothing_else() {
    let mut e = engine(policy(5000, 600_000, 10));
    let mut out = Vec::new();
    e.step(engine_input(act(A), 0, 0), &mut out);
    e.step(engine_input(act(B), 10, 10), &mut out);
    e.step(
        engine_input(sig('b', PERSON, C, Op::Active), 20, 20),
        &mut out,
    );
    let mut open: Vec<_> = e
        .open_events()
        .map(|o| {
            (
                o.camera.as_str().to_owned(),
                o.kind,
                o.sources.bits(),
                o.started_at.as_i64() - T0,
            )
        })
        .collect();
    open.sort();
    assert_eq!(
        open,
        vec![
            ("a".to_owned(), MOTION, bit(A) | bit(B), 0),
            ("b".to_owned(), PERSON, bit(C), 20),
        ]
    );
    e.step(engine_input(In::Shutdown, 30, 30), &mut out);
    assert_eq!(e.open_events().count(), 0);
}

fn opens(out: &[Rec]) -> usize {
    out.iter().filter(|r| r.change == OPENED).count()
}

#[test]
fn the_bucket_opens_exactly_when_the_adr_says_not_earlier() {
    // B2: the 4th activity (20,100) is deferred to its token at 25,000.
    let b2 = scenarios()
        .into_iter()
        .find(|s| s.name.starts_with("B2"))
        .unwrap();
    let run_to = |end| run(policy(0, 600_000, 2), &b2.evs, None, end);
    assert_eq!(opens(&run_to(20_200)), 3, "the 4th is deferred");
    assert_eq!(opens(&run_to(24_999)), 3);
    assert_eq!(opens(&run_to(25_000)), 4, "and opens at its token");
    // B1: after a 60 s idle, burst 2 allows exactly two immediate opens.
    let b1 = scenarios()
        .into_iter()
        .find(|s| s.name.starts_with("B1"))
        .unwrap();
    let run_to = |end| run(policy(0, 600_000, 2), &b1.evs, None, end);
    assert_eq!(opens(&run_to(60_300)), 2, "idle time earned no credit");
    assert_eq!(opens(&run_to(69_999)), 2);
    assert_eq!(opens(&run_to(70_000)), 3);
    // The anchor restarts at the deferred take's own instant: burst 1, hold 0; A pending from 20 (stop 30)
    // opens at its token (10,000), so an Active at exactly 20,000 opens at once (a take at 10,001 would
    // defer it to 20,001).
    let deferred_take = vec![
        at(0, act(A)),
        at(10, ina(A)),
        at(20, act(A)),
        at(30, ina(A)),
        at(20_000, act(A)),
    ];
    assert_eq!(
        opens(&run(policy(0, 600_000, 1), &deferred_take, None, 20_000)),
        3
    );
    // G1: the long gap lost no token, so all three late events open at once (7 by 100,600).
    let g1 = scenarios()
        .into_iter()
        .find(|s| s.name.starts_with("G1"))
        .unwrap();
    assert_eq!(
        opens(&run(policy(0, 600_000, 3), &g1.evs, None, 100_600)),
        7
    );
    // and the fourth of the first burst was deferred to its token (10,000)
    let first_burst: Vec<Ev> = g1.evs.iter().copied().filter(|e| e.0 < 1000).collect();
    assert_eq!(
        opens(&run(policy(0, 600_000, 3), &first_burst, None, 9_999)),
        3
    );
    assert_eq!(
        opens(&run(policy(0, 600_000, 3), &first_burst, None, 10_000)),
        4
    );
}

#[test]
fn pending_flap_boundary_is_exact_to_the_millisecond() {
    // hold 2 s, burst 1. A pending open P1 (start 3,000) records its stop at mono 3,100; an Active at
    // 5,099 (stop + hold - 1) is a flap and merges into it, at 5,100 (the boundary) and 5,101 it is a
    // new activity with its own entry (P5: -1 / exact / +1). The token is not due until 10,000.
    for (again, pending_opens) in [(5_099u64, 1u64), (5_100, 2), (5_101, 2)] {
        let mut e = engine(policy(2000, 600_000, 1));
        let mut out = Vec::new();
        for (t, inp) in [
            (0u64, act(A)),
            (100, ina(A)),
            (3000, act(A)),
            (3100, ina(A)),
            (again, act(A)),
        ] {
            e.step(engine_input(inp, i64::try_from(t).unwrap(), t), &mut out);
        }
        assert_eq!(
            e.counters().pending_opens,
            pending_opens,
            "Active at {again}"
        );
    }
}

#[test]
fn shutdown_discards_pending_opens_for_good() {
    let mut e = engine(policy(0, 600_000, 1));
    let mut out = Vec::new();
    e.step(engine_input(act(A), 0, 0), &mut out);
    e.step(engine_input(ina(A), 10, 10), &mut out);
    e.step(engine_input(act(A), 20, 20), &mut out); // pending, token at 10,000
    e.step(engine_input(In::Shutdown, 30, 30), &mut out);
    let n = out.len();
    e.step(engine_input(In::Tick, 100_000, 100_000), &mut out);
    assert_eq!(out.len(), n, "a discarded pending open never opens");
    assert_eq!(e.scheduled(), 0);
    // a new Active after the shutdown opens a fresh event; it does not join the discarded entry
    e.step(engine_input(act(A), 100_000, 100_000), &mut out);
    assert_eq!(out.len(), n + 1);
    let last = out.last().unwrap();
    assert_eq!(last.change, Change::Opened);
    assert_eq!(last.event.started_at().as_i64(), T0 + 100_000);
}

#[test]
fn a_backward_wall_step_cannot_break_updated_or_closed() {
    // S5b for Updated: source B joins at an earlier wall time than the event's start. `updated_at` is
    // floored at `started_at`, so the model accepts it and the transition is not lost.
    let mut e = engine(policy(5000, 600_000, 10));
    let mut out = Vec::new();
    e.step(engine_input(act(A), 5000, 5000), &mut out);
    e.step(engine_input(act(B), 1000, 6000), &mut out);
    assert_eq!(out.len(), 2, "Opened then Updated");
    let up = out.get(1).unwrap();
    assert_eq!(up.change, Change::Updated);
    assert_eq!(up.event.updated_at(), up.event.started_at());
    assert_eq!(e.counters().invalid_transitions, 0);
}

#[test]
fn shutdown_first_fires_the_deadlines_that_are_already_due() {
    // The hold of the stop at 1,000 ended at 6,000: a Shutdown at 7,000 finds the event already closed
    // as `stopped` (at the stop), not `restart`.
    let mut e = engine(policy(5000, 600_000, 10));
    let mut out = Vec::new();
    e.step(engine_input(act(A), 0, 0), &mut out);
    e.step(engine_input(ina(A), 1000, 1000), &mut out);
    e.step(engine_input(In::Shutdown, 7000, 7000), &mut out);
    let r: Vec<Rec> = out.iter().map(rec).collect();
    assert_eq!(
        r,
        vec![
            opened(0, bit(A)),
            closed(0, 1000, EndReason::Stopped, bit(A))
        ]
    );
}
