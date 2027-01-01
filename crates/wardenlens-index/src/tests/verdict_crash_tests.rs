//! Start-up after a crash (ticket #819, ADR 0017 section 6, ADR 0019 section 4): which verdicts are
//! reset. The table is that of the ADR's adversary (round 4), first with rows as the store has them,
//! then with the real engine up to the crash.

use rusqlite::OptionalExtension as _;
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
use crate::crash::Recovery;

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

/// The stored verdict code.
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
    assert_eq!(idx.recover_open_events(ms(STARTED)).unwrap(), 7);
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
    assert_eq!(idx.recover_open_step().unwrap(), 7);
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

// ---- the stored window ---------------------------------------------------------------------------

/// The stored time and whether its recovery is unfinished.
fn recovery(idx: &Index) -> Option<(Option<i64>, bool)> {
    idx.conn
        .query_row(
            "SELECT newest_ms, unfinished FROM event_recovery",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .unwrap()
}

/// A run that records but dies before its recovery has finished, at any step: the next one goes on
/// with the window of the first crash, not with what the second run recorded.
#[test]
fn a_run_that_records_but_never_finishes_its_recovery_does_not_move_the_window() {
    for die_after in 0..=3u64 {
        let (f, mut idx) = open_new();
        video(&mut idx, "cam1", CRASH, Tier::Hot);
        for id in 1..=500 {
            filtered(&mut idx, id, CRASH - 60_000 + n(id));
        }
        filtered(&mut idx, 501, CRASH - 90_000);
        let window = idx.crash_window(ms(STARTED)).unwrap();
        assert_eq!(recovery(&idx), Some((Some(CRASH), true)));
        for step in 1..=die_after {
            idx.reset_unwatched_step(&window).unwrap();
            // Two full steps; the third finds nothing left and marks the end.
            assert_eq!(recovery(&idx), Some((Some(CRASH), step < 3)), "{step}");
        }
        video(&mut idx, "cam1", STARTED + 600_000, Tier::Hot);
        drop(idx);
        let mut idx = Index::open(&f.path).unwrap();
        idx.recover_open_events(ms(STARTED + 700_000)).unwrap();
        for id in 1..=500 {
            assert_eq!(verdict_of(&idx, id), Verdict::None, "{die_after}: {id}");
        }
        assert_eq!(verdict_of(&idx, 501), FILTERED, "{die_after}");
        assert_eq!(recovery(&idx).map(|r| r.1), Some(false));
    }
}

/// A finished recovery opens no window: the next crash has its own.
#[test]
fn after_a_finished_recovery_the_next_crash_has_its_own_window() {
    let (_f, mut idx) = open_new();
    video(&mut idx, "cam1", CRASH, Tier::Hot);
    filtered(&mut idx, 1, CRASH - 1);
    idx.recover_open_events(ms(STARTED)).unwrap();
    assert_eq!(recovery(&idx), Some((Some(CRASH), false)));
    let next = CRASH + 1_000_000;
    filtered(&mut idx, 2, CRASH + 20_000);
    filtered(&mut idx, 3, next - 1);
    video(&mut idx, "cam1", next, Tier::Hot);
    idx.recover_open_events(ms(next + 5_000)).unwrap();
    assert_eq!(verdict_of(&idx, 2), FILTERED);
    assert_eq!(verdict_of(&idx, 3), Verdict::None);
    assert_eq!(recovery(&idx), Some((Some(next), false)));
}

/// Without newer recordings each reset takes the newest filtered end away. The stored time stays, so
/// neither another start nor another attempt eats its way back through properly judged events.
#[test]
fn repeated_starts_and_attempts_do_not_show_older_and_older_events() {
    for finishes in [true, false] {
        let (f, mut idx) = open_new();
        for id in 1..=10u64 {
            filtered(&mut idx, id, T + n(id) * 3_600_000);
        }
        for start in 1..=10 {
            drop(idx);
            idx = Index::open(&f.path).unwrap();
            let now = ms(T + 1_000_000_000);
            if finishes {
                idx.recover_open_events(now).unwrap();
            } else {
                // The reset itself happens, its mark does not.
                let _ = idx.crash_window(now).unwrap();
                idx.conn
                    .execute(
                        "UPDATE events SET verdict = 0, filter_reason = NULL WHERE id = 10",
                        [],
                    )
                    .unwrap();
            }
            for id in 1..=9 {
                assert_eq!(verdict_of(&idx, id), FILTERED, "start {start}: {id}");
            }
        }
        idx.recover_open_events(ms(T + 1_000_000_000)).unwrap();
        assert_eq!(verdict_of(&idx, 9), FILTERED);
        assert_eq!(verdict_of(&idx, 10), Verdict::None);
    }
}

/// Any other value in any column, finished or not, shows every filtered event, and only once: the
/// recovery stores a good row again, also when there was nothing to show.
#[test]
fn a_damaged_stored_window_shows_every_filtered_event_once() {
    let damage = [
        format!("newest_ms = {}", CRASH + 1),
        format!("newest_ms = {}", CRASH - 1),
        "newest_ms = NULL".to_owned(),
        "newest_ms = 0".to_owned(),
        format!("newest_ms = {}", i64::MAX),
        format!("newest_ms = {}", i64::MIN),
        "unfinished = 1 - unfinished".to_owned(),
        "unfinished = 2".to_owned(),
        "seal = 0".to_owned(),
        "seal = seal + 1".to_owned(),
        format!("newest_ms = {}, unfinished = 1 - unfinished", CRASH + 1),
    ];
    for change in &damage {
        for (unfinished, any) in [(true, true), (false, true), (false, false)] {
            let (f, mut idx) = open_new();
            video(&mut idx, "cam1", CRASH, Tier::Hot);
            filtered(&mut idx, 1, CRASH - 1);
            let window = idx.crash_window(ms(STARTED)).unwrap();
            if !unfinished {
                idx.reset_unwatched_step(&window).unwrap();
            }
            let old = CRASH - 5_000_000;
            if any {
                filtered(&mut idx, 2, old);
            }
            idx.conn
                .execute_batch(&format!(
                    "PRAGMA ignore_check_constraints = ON; UPDATE event_recovery SET {change};"
                ))
                .unwrap();
            drop(idx);
            let mut idx = Index::open(&f.path).unwrap();
            idx.recover_open_events(ms(STARTED)).unwrap();
            if any {
                assert_eq!(verdict_of(&idx, 2), Verdict::None, "{change} {unfinished}");
            }
            assert_eq!(verdict_of(&idx, 1), Verdict::None);
            filtered(&mut idx, 3, old);
            idx.recover_open_events(ms(STARTED)).unwrap();
            assert_eq!(verdict_of(&idx, 3), FILTERED, "{change} {unfinished}");
        }
    }
}

/// A value of another type, which only damage outside SQL can leave in a STRICT table.
#[test]
fn a_stored_window_of_another_type_is_damaged() {
    use rusqlite::types::Value;
    let good = Recovery {
        newest: Some(ms(CRASH)),
        unfinished: true,
    };
    let int = Value::Integer;
    let row = |a, b, c| Recovery::decode(&(a, b, c));
    let seal = good.seal();
    assert_eq!(row(int(CRASH), int(1), int(seal)), Some(good));
    let text = || Value::Text(CRASH.to_string());
    assert_eq!(row(text(), int(1), int(seal)), None);
    assert_eq!(row(int(CRASH), text(), int(seal)), None);
    assert_eq!(row(int(CRASH), int(1), text()), None);
}

/// The clock may be behind the stored time. An unfinished one then says nothing about when the crash
/// was, so everything is shown; a finished one is left out like any later time.
#[test]
fn a_stored_time_after_this_start_shows_everything_only_if_unfinished() {
    for (started, unfinished, shown) in [
        (CRASH, true, false),
        (CRASH - 1, true, true),
        (CRASH - 1, false, false),
    ] {
        let (_f, mut idx) = open_new();
        filtered(&mut idx, 1, CRASH);
        let window = idx.crash_window(ms(STARTED)).unwrap();
        if !unfinished {
            idx.reset_unwatched_step(&window).unwrap();
        }
        filtered(&mut idx, 2, CRASH - 5_000_000);
        // In the window of the recording, not in that of the stored time.
        filtered(&mut idx, 3, CRASH - 90_500);
        video(&mut idx, "cam1", CRASH - 1_000, Tier::Hot);
        idx.recover_open_events(ms(started)).unwrap();
        let got = verdict_of(&idx, 2) == Verdict::None;
        assert_eq!(got, shown, "{started} {unfinished}");
        let got = verdict_of(&idx, 3) == Verdict::None;
        assert_eq!(got, started < CRASH, "{started} {unfinished}");
    }
}

/// The window is stored in one transaction before the first reset, once, and only with something to
/// reset.
#[test]
fn the_window_is_stored_once_and_only_when_there_is_something_to_reset() {
    let (_f, mut idx) = open_new();
    video(&mut idx, "cam1", CRASH, Tier::Hot);
    filtered(&mut idx, 1, CRASH - 90_000);
    let g = generation(&idx);
    let window = idx.crash_window(ms(STARTED)).unwrap();
    assert_eq!(idx.reset_unwatched_step(&window).unwrap(), 0);
    assert_eq!((generation(&idx), recovery(&idx)), (g, None));
    filtered(&mut idx, 2, CRASH - 89_999);
    let g = generation(&idx);
    for _ in 0..2 {
        assert_eq!(idx.crash_window(ms(STARTED)).unwrap(), window);
        assert_eq!(generation(&idx), g + 1);
    }
    assert_eq!(idx.reset_unwatched_step(&window).unwrap(), 1);
    assert_eq!(generation(&idx), g + 2, "the reset and the mark together");
    assert_eq!(recovery(&idx), Some((Some(CRASH), false)));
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
            complete: false,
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

/// The same for an event of the analysis that stays filtered with complete evidence. Its video was
/// lost, and its close may have waited 2 minutes for the hourly limit, with a much older end. A crash
/// while the engine keeps it shows it; one after that does not.
#[test]
fn an_event_with_complete_evidence_is_shown_again_after_a_crash_while_it_was_kept() {
    const LOST_AT: u64 = 5_000;
    for closes in [2_000, 7_000, 127_000] {
        for (ago, is_kept) in [(0, true), (29_999, true), (30_000, false)] {
            let mut run = Run::new(5_000);
            run.frame(0);
            let motion = RawSignal::new(
                cam("cam1"),
                EventKind::Motion,
                EventSource::Analysis,
                SignalState::Active,
                at(0),
            );
            run.step(EngineInput::Signal(motion));
            run.frame(2_500);
            run.judge(1, FILTERED, 3_000);
            run.frame(LOST_AT);
            run.step(EngineInput::Judged {
                id: eid(1),
                camera: cam("cam1"),
                verdict: FILTERED,
                complete: true,
                at: at(LOST_AT + 1_500),
            });
            // The rules put the time of the last movement on it.
            let closed = LOST_AT + closes;
            run.step(EngineInput::Tick(at(closed)));
            run.step(EngineInput::Lost {
                camera: cam("cam1"),
                source: EventSource::Analysis,
                at: Arrival {
                    wall: at(LOST_AT).wall,
                    mono: at(closed).mono,
                },
            });
            let event = run.idx.get_event(eid(1)).unwrap().unwrap();
            assert!(!event.is_open());
            assert_eq!(event.verdict(), FILTERED, "{closes}");
            let crash = closed + ago;
            video(&mut run.idx, "cam1", T + n(crash), Tier::Hot);
            run.idx.recover_open_events(ms(T + n(crash) + 1)).unwrap();
            let shown = verdict_of(&run.idx, 1) == Verdict::None;
            assert!(shown || !is_kept, "{closes} {ago}");
            // What the engine would have done.
            assert_eq!(run.judge(1, Verdict::None, crash) == 1, is_kept);
        }
    }
    // Long over: it stays hidden.
    let (_f, mut idx) = open_new();
    let bit = EventSource::Analysis.source_bit();
    filtered(&mut idx, 1, CRASH - 300_000);
    idx.conn
        .execute("UPDATE events SET sources = ?1", [bit])
        .unwrap();
    video(&mut idx, "cam1", CRASH, Tier::Hot);
    idx.recover_open_events(ms(STARTED)).unwrap();
    assert_eq!(verdict_of(&idx, 1), FILTERED);
}
