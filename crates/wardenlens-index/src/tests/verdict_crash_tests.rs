//! Start-up after a crash (ticket #819, ADR 0017 section 6, ADR 0019 section 4): which verdicts are
//! reset. The table is that of the ADR's adversary (round 4), first with rows as the store has them,
//! then with the real engine up to the crash.

use wardenlens_core::events::{
    Arrival, EndReason, Engine, EngineInput, EnginePolicy, EventKind, EventSource, MAX_HOLD_MS,
    RawSignal, SignalState, Transition, Verdict,
};
use wardenlens_core::storage::{SegmentIndex, Tier};
use wardenlens_core::time::{DurationMs, MonoMs};

use super::event_tests::*;
use super::verdict_tests::*;
use super::*;
use crate::EVENT_BATCH_ROWS;

/// The crash, far enough after [`T`].
const CRASH: i64 = T + 10_000_000;
/// The start of the next run.
const STARTED: i64 = CRASH + 5_000;

/// A recording of `camera` that ends at `end`.
fn video(idx: &mut Index, camera: &str, end: i64, tier: Tier) {
    idx.insert(&rec(camera, end - 1000, 1000, 5, 1), tier)
        .unwrap();
}

/// A closed filtered event that ended at `end`.
fn filtered(idx: &mut Index, id: u64, end: i64) {
    idx.apply_event(&tr(judged(closed(id, "cam1", end - 2000, end), FILTERED)))
        .unwrap();
}

/// The stored verdict code, also of a row whose source this build cannot read yet.
fn code(idx: &Index, id: u64) -> i64 {
    idx.conn
        .query_row("SELECT verdict FROM events WHERE id = ?1", [n(id)], |r| {
            r.get(0)
        })
        .unwrap()
}

#[test]
fn a_filtered_event_the_engine_still_kept_at_the_crash_is_shown_again() {
    // For a camera's own source, and with the analysis (bit 8) alone or joined.
    for (sources, late) in [(1, 0i64), (7, 0), (8, 127), (9, 127), (15, 127)] {
        for hold in [0i64, 5, 20, 60] {
            for ago in [1, 20, 29] {
                let (_f, mut idx) = open_new();
                video(&mut idx, "cam1", CRASH - 500, Tier::Hot);
                filtered(&mut idx, 1, CRASH - (ago + hold + late) * 1000);
                idx.conn
                    .execute("UPDATE events SET sources = ?1", [sources])
                    .unwrap();
                assert_eq!(idx.recover_open_events(ms(STARTED)).unwrap(), 0);
                assert_eq!(code(&idx, 1), 0, "sources {sources}, {hold} s, {ago} s");
            }
        }
    }
}

#[test]
fn the_window_is_exact_and_an_older_filtered_event_stays_hidden() {
    for (sources, window) in [(1i64, 90_000i64), (7, 90_000), (8, 217_000), (9, 217_000)] {
        for (before, reset) in [(window - 1, true), (window, false), (window + 1, false)] {
            let (_f, mut idx) = open_new();
            video(&mut idx, "cam1", CRASH, Tier::Hot);
            filtered(&mut idx, 1, CRASH - before);
            // One that is reset in any case, so that the statement runs and not only its guard.
            filtered(&mut idx, 2, CRASH - 1);
            idx.conn
                .execute("UPDATE events SET sources = ?1", [sources])
                .unwrap();
            idx.recover_open_events(ms(STARTED)).unwrap();
            assert_eq!(code(&idx, 1) == 0, reset, "sources {sources}, {before} ms");
            assert_eq!(code(&idx, 2), 0);
        }
    }
}

/// The newest stored time is the latest end of a recording on either tier, of any camera, or of a
/// filtered event; not of another event.
#[test]
fn the_newest_stored_time_is_of_any_recording_or_filtered_event() {
    let probe = CRASH - 95_000; // outside the window of CRASH, inside that of CRASH - 10 s
    for what in ["hot", "archive", "other camera", "filtered", "real"] {
        let (_f, mut idx) = open_new();
        filtered(&mut idx, 1, probe);
        video(&mut idx, "cam1", CRASH - 10_000, Tier::Hot);
        match what {
            "hot" => video(&mut idx, "cam1", CRASH, Tier::Hot),
            "archive" => video(&mut idx, "cam1", CRASH, Tier::Archive),
            "other camera" => video(&mut idx, "cam2", CRASH, Tier::Hot),
            "filtered" => filtered(&mut idx, 2, CRASH),
            _ => idx
                .apply_event(&tr(judged(
                    closed(2, "cam1", CRASH - 5, CRASH),
                    Verdict::Real,
                )))
                .unwrap(),
        }
        idx.recover_open_events(ms(STARTED)).unwrap();
        let hidden = verdict_of(&idx, 1) == FILTERED;
        assert_eq!(hidden, what != "real", "{what}");
    }
}

/// The recorders do not wait for the event store: what this run has recorded, before a retry of the
/// start-up say, must not move the window.
#[test]
fn recordings_of_this_run_do_not_move_the_window_past_the_crash() {
    for tier in [Tier::Hot, Tier::Archive] {
        for (end, hidden) in [(STARTED, true), (STARTED + 1, false)] {
            let (_f, mut idx) = open_new();
            video(&mut idx, "cam1", CRASH, Tier::Hot);
            filtered(&mut idx, 1, STARTED - 90_000);
            video(&mut idx, "cam2", end, tier);
            idx.recover_open_events(ms(STARTED)).unwrap();
            assert_eq!(verdict_of(&idx, 1) == FILTERED, hidden, "{tier:?} {end}");
        }
    }
}

/// With a clock far behind, nothing stored tells when the crash was: everything is shown.
#[test]
fn a_start_before_everything_stored_shows_every_filtered_event() {
    let (_f, mut idx) = open_new();
    video(&mut idx, "cam1", CRASH, Tier::Hot);
    filtered(&mut idx, 1, CRASH - 5_000_000);
    filtered(&mut idx, 2, CRASH);
    idx.recover_open_events(ms(T - 1_000_000)).unwrap();
    assert_eq!(verdict_of(&idx, 1), Verdict::None);
    assert_eq!(verdict_of(&idx, 2), Verdict::None);
}

#[test]
fn start_up_resets_open_and_pending_verdicts_and_keeps_the_rest() {
    let (_f, mut idx) = open_new();
    video(&mut idx, "cam1", CRASH, Tier::Hot);
    let end = CRASH - 1_000_000;
    for (id, v) in (1u64..).zip(verdicts()) {
        idx.apply_event(&tr(judged(open(id, "cam1", end), v)))
            .unwrap();
        idx.apply_event(&tr(judged(closed(id + 10, "cam1", end - 5, end), v)))
            .unwrap();
    }
    assert_eq!(idx.recover_open_events(ms(STARTED)).unwrap(), 6);
    for (id, v) in (1u64..).zip(verdicts()) {
        let was_open = idx.get_event(eid(id)).unwrap().unwrap();
        assert_eq!(was_open.end_reason(), Some(EndReason::Restart));
        let watched = |v: Verdict| if v == Verdict::Real { v } else { Verdict::None };
        assert_eq!(was_open.verdict(), watched(v), "open {v:?}");
        let old = if v == Verdict::Pending {
            Verdict::None
        } else {
            v
        };
        let want = judged(closed(id + 10, "cam1", end - 5, end), old);
        assert_eq!(idx.get_event(eid(id + 10)).unwrap(), Some(want), "closed");
    }
    // Everything is settled: another start writes nothing.
    let g = generation(&idx);
    assert_eq!(idx.recover_open_events(ms(STARTED)).unwrap(), 0);
    assert_eq!(generation(&idx), g);
}

/// Closing an open row settles its verdict in the same statement, so a crash in between leaves no
/// closed row that is still judged.
#[test]
fn the_step_that_closes_an_open_row_settles_its_verdict() {
    let (_f, mut idx) = open_new();
    for (id, v) in (1u64..).zip(verdicts()) {
        idx.apply_event(&tr(judged(open(id, "cam1", T), v)))
            .unwrap();
    }
    assert_eq!(idx.recover_open_step().unwrap(), 6);
    for (id, v) in (1u64..).zip(verdicts()) {
        let want = if v == Verdict::Real { v } else { Verdict::None };
        assert_eq!(verdict_of(&idx, id), want, "{v:?}");
    }
}

/// 250 rows per transaction, pending and filtered ones together, and dying after any step leaves
/// the rest to the next start.
#[test]
fn a_reset_step_is_one_transaction_of_250_rows_and_a_crash_between_steps_is_made_up_for() {
    for (rows, steps) in [
        (0u64, vec![0u64]),
        (249, vec![249]),
        (600, vec![250, 250, 100]),
    ] {
        for die_after in 0..=steps.len() {
            let (f, mut idx) = open_new();
            video(&mut idx, "cam1", CRASH - 500, Tier::Hot);
            let batch: Vec<Transition> = (1..=rows)
                .map(|id| {
                    let end = CRASH - 60_000 + n(id);
                    let v = if id % 2 == 0 {
                        FILTERED
                    } else {
                        Verdict::Pending
                    };
                    tr(judged(closed(id, "cam1", end - 5, end), v))
                })
                .collect();
            idx.apply_events(&batch).unwrap();
            // One that must stay hidden through every start.
            filtered(&mut idx, 9_999, CRASH - 200_000);
            let window = idx.crash_window(ms(STARTED)).unwrap();
            for want in &steps[..die_after] {
                let g = generation(&idx);
                assert_eq!(idx.reset_unwatched_step(&window).unwrap(), *want);
                assert_eq!(generation(&idx) - g, i64::from(*want > 0));
            }
            drop(idx);
            let mut idx = Index::open(&f.path).unwrap();
            idx.recover_open_events(ms(STARTED)).unwrap();
            let left: i64 = idx
                .conn
                .query_row("SELECT count(*) FROM events WHERE verdict <> 0", [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(left, 1, "{rows} rows, died after {die_after}");
            assert_eq!(verdict_of(&idx, 9_999), FILTERED);
        }
    }
    assert_eq!(EVENT_BATCH_ROWS, 250);
}

// ---- with the real engine -------------------------------------------------------------------------

struct Run {
    engine: Engine,
    idx: Index,
    _f: Fixture,
    out: Vec<Transition>,
}

/// `s` milliseconds after the start of the run, on both clocks.
fn at(s: u64) -> Arrival {
    Arrival {
        wall: ms(T + n(s)),
        mono: MonoMs::from_millis(s),
    }
}

impl Run {
    fn new(hold: u64) -> Self {
        let policy =
            EnginePolicy::new(DurationMs::from_millis(hold), DurationMs::from_secs(600)).unwrap();
        let (f, idx) = open_new();
        Self {
            engine: Engine::new(policy, eid(1)),
            idx,
            _f: f,
            out: Vec::new(),
        }
    }

    /// One input, its transitions stored; how many there were.
    fn step(&mut self, input: EngineInput) -> usize {
        self.out.clear();
        self.engine.step(input, &mut self.out);
        self.idx.apply_events(&self.out).unwrap();
        self.out.len()
    }

    /// A frame of the analysis, then the time itself.
    fn frame(&mut self, s: u64) {
        self.step(EngineInput::Analysis {
            camera: cam("cam1"),
            at: at(s),
        });
    }

    fn signal(&mut self, state: SignalState, s: u64) {
        self.step(EngineInput::Signal(RawSignal::new(
            cam("cam1"),
            EventKind::Motion,
            EventSource::Onvif,
            state,
            at(s),
        )));
    }

    fn judge(&mut self, id: u64, verdict: Verdict, s: u64) -> usize {
        self.step(EngineInput::Judged {
            id: eid(id),
            camera: cam("cam1"),
            verdict,
            at: at(s),
        })
    }
}

/// Whenever the engine could still have taken a `filtered` back at the crash, start-up does. The
/// events: one motion with this `hold`; and short ones in quick succession, of which the last waits
/// 40 s for the open limit, so that it closes long after it ended whatever the `hold` is.
#[test]
fn no_filtered_event_that_the_engine_kept_at_the_crash_stays_hidden() {
    const STEP: u64 = 500;
    for (hold, motions) in [(0, 1), (5_000, 1), (20_000, 1), (MAX_HOLD_MS, 1), (0, 14)] {
        let (mut kept, mut let_go) = (0, 0);
        for ago in [0, 1_000, 20_000, 29_500, 30_000] {
            let mut run = Run::new(hold);
            run.frame(0);
            for m in 0..motions {
                run.signal(SignalState::Active, m * 10);
                run.signal(SignalState::Inactive, m * 10 + 5);
            }
            // Frames until the last event has closed; it is filtered as soon as it is open.
            let mut now = 0;
            loop {
                now += STEP;
                run.frame(now);
                match run.idx.get_event(eid(motions)).unwrap() {
                    Some(e) if e.is_open() => {
                        run.judge(motions, FILTERED, now);
                    }
                    Some(_) => break,
                    None => {}
                }
                assert!(now < 200_000);
            }
            // With no `hold` the last event has closed as pending: a late verdict hides it.
            run.judge(motions, FILTERED, now);
            assert_eq!(verdict_of(&run.idx, motions), FILTERED, "{hold}");
            let crash = now + ago;
            while now < crash {
                now += STEP;
                run.frame(now);
            }
            video(&mut run.idx, "cam1", T + n(crash), Tier::Hot);
            run.idx.recover_open_events(ms(T + n(crash) + 1)).unwrap();
            let shown = verdict_of(&run.idx, motions) == Verdict::None;
            // Asked after the start-up: would the engine have taken it back?
            if run.judge(motions, Verdict::None, crash) == 1 {
                kept += 1;
                assert!(shown, "hold {hold}, {ago} ms after the close of {motions}");
            } else {
                let_go += 1;
            }
        }
        assert!(kept >= 3 && let_go >= 1, "{hold}: {kept} {let_go}");
    }
}
