//! Adversarial tests for #819 round 2: runs that crash, record and fail their recovery again and
//! again. What the engine still held at a crash is shown in the end, whatever came in between, and what
//! had been judged long before stays hidden. Public API and temp databases only.
#![allow(
    clippy::unwrap_used,
    clippy::too_many_lines,
    clippy::many_single_char_names,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "adversary tests: a failed setup step is a test failure"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    Arrival, Change, EndReason, Engine, EngineInput, EnginePolicy, Event, EventEnd, EventId,
    EventKind, EventParts, EventSource, EventSources, FilterReason, RawSignal, SignalState,
    Transition, Verdict,
};
use wardenlens_core::recording::SegmentRecord;
use wardenlens_core::storage::{SegmentIndex, Tier};
use wardenlens_core::time::{DurationMs, MonoMs, UnixMs};
use wardenlens_index::Index;

const T: i64 = 1_700_000_000_000;
const FILTERED: Verdict = Verdict::Filtered(FilterReason::UsualMotion);
const CAMS: [&str; 2] = ["cam-a", "cam-b"];

struct Fx {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

fn fixture() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join("index.db");
    Fx { _dir: dir, path }
}

fn cam(s: &str) -> CameraId {
    CameraId::new(s).unwrap()
}

fn ms(n: i64) -> UnixMs {
    UnixMs::new(n).unwrap()
}

fn eid(n: u64) -> EventId {
    EventId::new(n).unwrap()
}

fn ev(id: u64, camera: &str, start: i64, end: Option<i64>, verdict: Verdict) -> Event {
    Event::new(EventParts {
        id: eid(id),
        camera: cam(camera),
        kind: EventKind::Motion,
        sources: EventSources::of(EventSource::Onvif),
        started_at: ms(start),
        end: end.map_or(EventEnd::Open, |at| EventEnd::Closed {
            at: ms(at),
            reason: EndReason::Stopped,
        }),
        updated_at: ms(end.unwrap_or(start)),
        verdict,
    })
    .unwrap()
}

fn tr(event: Event) -> Transition {
    Transition {
        seq: 1,
        change: Change::Updated,
        event,
    }
}

fn video(idx: &mut Index, camera: &str, end: i64) {
    // One that ends at the same instant may be there already.
    let _ = idx.insert(
        &SegmentRecord::new(cam(camera), ms(end - 1000), 1000, 5, 1),
        Tier::Hot,
    );
}

/// Small deterministic generator (`SplitMix64`).
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ (z >> 31)) % n
    }
}

fn verdict(idx: &Index, id: u64) -> Option<Verdict> {
    idx.get_event(eid(id)).unwrap().map(|e| e.verdict())
}

/// One start-up up to a random point after the window was stored (dying earlier, with recordings, is a
/// gap that ADR 0017 names): `None` when the run dies before its recovery has finished.
fn recover(idx: &mut Index, started: i64, rng: &mut Rng, may_die: bool) -> Option<()> {
    let mut budget = if may_die { 1 + rng.below(6) } else { u64::MAX };
    let mut spend = || {
        budget = budget.checked_sub(1)?;
        Some(())
    };
    spend()?;
    let window = idx.crash_window(ms(started)).unwrap();
    loop {
        spend()?;
        if idx.recover_open_step().unwrap() < 250 {
            break;
        }
    }
    loop {
        spend()?;
        if idx.reset_unwatched_step(&window).unwrap() < 250 {
            return Some(());
        }
    }
}

#[test]
fn over_many_crashes_and_failed_recoveries_nothing_held_stays_hidden_and_nothing_old_is_shown() {
    let (mut held_seen, mut old_seen, mut failed, mut behind) = (0u64, 0u64, 0u64, 0u64);
    for seed in 0..14u64 {
        let mut rng = Rng(7_000 + seed);
        let f = fixture();
        let mut now = T;
        // Events that must be shown from the next finished recovery on, and those that must stay hidden.
        let mut must_show: BTreeSet<u64> = BTreeSet::new();
        let mut must_hide: BTreeSet<u64> = BTreeSet::new();
        // In some histories no recording is ever stored after the first.
        let records = !seed.is_multiple_of(4);
        {
            let mut idx = Index::open(&f.path).unwrap();
            for c in CAMS {
                video(&mut idx, c, T);
            }
        }
        for run in 0..6 {
            // Starts whose recovery dies, each recording for a while.
            for _ in 0..rng.below(4) {
                let mut idx = Index::open(&f.path).unwrap();
                now += 1_000 + rng.below(100_000) as i64;
                if recover(&mut idx, now, &mut rng, true).is_some() {
                    break;
                }
                failed += 1;
                now += rng.below(900_000) as i64;
                if records {
                    video(&mut idx, CAMS[rng.below(2) as usize], now);
                }
            }
            let mut idx = Index::open(&f.path).unwrap();
            now += 1_000 + rng.below(100_000) as i64;
            // Sometimes the clock is far behind until the time is synchronised.
            let mut started = now;
            if rng.below(8) == 0 {
                started = now - rng.below(20_000_000) as i64;
                behind += 1;
                must_hide.clear(); // showing more is allowed then
            }
            recover(&mut idx, started, &mut rng, false).unwrap();
            for id in &must_show {
                assert_eq!(
                    verdict(&idx, *id),
                    Some(Verdict::None),
                    "seed {seed} run {run}: event {id} was held at a crash and is hidden"
                );
            }
            for id in &must_hide {
                assert_eq!(
                    verdict(&idx, *id),
                    Some(FILTERED),
                    "seed {seed} run {run}: event {id} was judged long before and is shown"
                );
            }
            held_seen += must_show.len() as u64;
            old_seen += must_hide.len() as u64;
            must_show.clear(); // `None` never becomes filtered again

            // The run itself.
            let hold = [0, 5_000, 60_000][rng.below(3) as usize];
            let policy =
                EnginePolicy::new(DurationMs::from_millis(hold), DurationMs::from_secs(60))
                    .unwrap();
            let mut engine = Engine::new(policy, idx.next_event_id().unwrap());
            let base = now;
            let mut mono = 0u64;
            let mut last: BTreeMap<u64, Event> = BTreeMap::new();
            let mut out = Vec::new();
            for _ in 0..rng.below(250) {
                mono += 200 + rng.below(3_000);
                now = base + mono as i64;
                let at = Arrival {
                    wall: ms(now),
                    mono: MonoMs::from_millis(mono),
                };
                let camera = cam(CAMS[rng.below(2) as usize]);
                out.clear();
                for c in CAMS {
                    engine.step(EngineInput::Analysis { camera: cam(c), at }, &mut out);
                }
                let state = match rng.below(5) {
                    0 | 1 => Some(SignalState::Active),
                    2 | 3 => Some(SignalState::Inactive),
                    _ => None,
                };
                if let Some(state) = state {
                    engine.step(
                        EngineInput::Signal(RawSignal::new(
                            camera,
                            EventKind::Motion,
                            EventSource::Onvif,
                            state,
                            at,
                        )),
                        &mut out,
                    );
                }
                let pending: Vec<Event> = last
                    .values()
                    .rev()
                    .take(8)
                    .filter(|e| e.verdict() == Verdict::Pending)
                    .cloned()
                    .collect();
                for e in pending {
                    engine.step(
                        EngineInput::Judged {
                            id: e.id(),
                            camera: e.camera().clone(),
                            verdict: FILTERED,
                            complete: false,
                            at,
                        },
                        &mut out,
                    );
                }
                for t in &out {
                    last.insert(t.event.id().get(), t.event.clone());
                }
                idx.apply_events(&out).unwrap();
                if records && rng.below(20) == 0 {
                    video(&mut idx, CAMS[rng.below(2) as usize], now);
                }
            }
            // The crash. What does the engine hold, and what is the newest time in the store?
            let at = Arrival {
                wall: ms(now),
                mono: MonoMs::from_millis(mono),
            };
            for (id, e) in &last {
                if e.verdict().filter_reason().is_none() {
                    continue;
                }
                out.clear();
                engine.step(
                    EngineInput::Judged {
                        id: eid(*id),
                        camera: e.camera().clone(),
                        verdict: Verdict::Real,
                        complete: false,
                        at,
                    },
                    &mut out,
                );
                if !out.is_empty() {
                    must_show.insert(*id);
                } else if e.ended_at().is_some_and(|end| end.as_i64() < now - 200_000) && records {
                    must_hide.insert(*id);
                }
            }
            if rng.below(3) == 0 {
                // Enough of them that the reset takes several steps.
                let first = idx.next_event_id().unwrap().get();
                let batch: Vec<Transition> = (first..first + 300)
                    .map(|id| {
                        let end = now - (id % 30_000) as i64;
                        tr(ev(id, CAMS[0], end - 5, Some(end), FILTERED))
                    })
                    .collect();
                idx.apply_events(&batch).unwrap();
                must_show.extend(first..first + 300);
            }
            if records {
                video(&mut idx, CAMS[0], now);
            }
        }
    }
    assert!(
        held_seen > 1_000 && old_seen > 50 && failed > 20 && behind > 4,
        "{held_seen} {old_seen} {failed} {behind}"
    );
}
