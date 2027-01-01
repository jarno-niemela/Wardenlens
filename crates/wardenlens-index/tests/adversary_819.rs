//! Adversarial tests for #819 (the verdict in the index): a real engine with crashes and retention at
//! random points, the write-ahead log cut at every frame of the migration, the reset and the prune,
//! listings against an oracle while rows change, and stale writes in every order. Public API and temp databases only; no test depends on time.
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
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    Arrival, Change, EndReason, Engine, EngineInput, EnginePolicy, Event, EventCursor, EventEnd,
    EventFilter, EventId, EventKind, EventLimit, EventParts, EventShow, EventSource, EventSources,
    FilterReason, PrunePolicy, RawSignal, SignalState, Transition, Verdict,
};
use wardenlens_core::recording::SegmentRecord;
use wardenlens_core::storage::{SegmentIndex, Tier};
use wardenlens_core::time::{DurationMs, MonoMs, UnixMs};
use wardenlens_index::Index;

const T: i64 = 1_700_000_000_000;
const FILTERED: Verdict = Verdict::Filtered(FilterReason::UsualMotion);
const CAMS: [&str; 2] = ["cam-a", "cam-b"];

struct Fx {
    dir: tempfile::TempDir,
    path: PathBuf,
}

fn fixture() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join("index.db");
    Fx { dir, path }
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

fn put(idx: &mut Index, e: Event) {
    idx.apply_event(&tr(e)).unwrap();
}

fn video(idx: &mut Index, camera: &str, end: i64) {
    idx.insert(
        &SegmentRecord::new(cam(camera), ms(end - 1000), 1000, 5, 1),
        Tier::Hot,
    )
    .unwrap();
}

fn all(show: EventShow) -> EventFilter {
    EventFilter::new(None, &[], None, None)
        .unwrap()
        .with_show(show)
}

/// Everything stored, by id.
fn stored(idx: &Index) -> BTreeMap<u64, Event> {
    let mut out = BTreeMap::new();
    let mut cursor: Option<EventCursor> = None;
    loop {
        let page = idx
            .list_events(
                &all(EventShow::All),
                EventLimit::new(1000).unwrap(),
                cursor.as_ref(),
            )
            .unwrap();
        for e in page.items {
            assert!(out.insert(e.id().get(), e).is_none(), "listed twice");
        }
        cursor = page.next;
        if cursor.is_none() {
            return out;
        }
    }
}

fn counts_hold(path: &Path) {
    let c = Connection::open(path).unwrap();
    let bad: i64 = c
        .query_row(
            "SELECT count(*) FROM (SELECT camera_id, n FROM event_counts WHERE n <> 0 \
             EXCEPT SELECT camera_id, count(*) FROM events GROUP BY camera_id) \
             FULL JOIN (SELECT camera_id AS c2, count(*) AS n2 FROM events GROUP BY camera_id \
             EXCEPT SELECT camera_id, n FROM event_counts) ON 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(bad, 0, "event_counts drifted");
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

fn arrival(s: u64) -> Arrival {
    Arrival {
        wall: ms(T + s as i64),
        mono: MonoMs::from_millis(s),
    }
}

/// Two cameras, a random `hold`, signals that flap or are lost, verdicts of every kind, recordings and
/// retention in between, and a crash at a random step. Whatever the engine could still have taken back
/// is stored and shown after the start; nothing but an old filtered event is ever gone; a real event
/// stays real; an end never changes.
#[test]
fn a_crash_at_any_step_of_a_real_engine_hides_no_event_that_was_still_open_to_a_verdict() {
    let (mut kept, mut pruned, mut still_hidden) = (0u64, 0u64, 0u64);
    for seed in 0..24u64 {
        let mut rng = Rng(seed);
        let hold = [0, 5_000, 30_000, 60_000][rng.below(4) as usize];
        let policy =
            EnginePolicy::new(DurationMs::from_millis(hold), DurationMs::from_secs(60)).unwrap();
        let mut engine = Engine::new(policy, eid(1));
        let f = fixture();
        let mut idx = Index::open(&f.path).unwrap();
        for c in CAMS {
            video(&mut idx, c, T);
        }
        // The last write of every event, and those that retention took as filtered.
        let mut last: BTreeMap<u64, Event> = BTreeMap::new();
        let mut gone: BTreeSet<u64> = BTreeSet::new();
        let steps = 300 + rng.below(900);
        let mut now = 0;
        let mut out = Vec::new();
        for _ in 0..steps {
            now += 250 + rng.below(1_500);
            out.clear();
            for c in CAMS {
                engine.step(
                    EngineInput::Analysis {
                        camera: cam(c),
                        at: arrival(now),
                    },
                    &mut out,
                );
            }
            let c = CAMS[rng.below(2) as usize];
            let source = [EventSource::Onvif, EventSource::Baichuan][rng.below(2) as usize];
            match rng.below(12) {
                n @ 0..=6 => engine.step(
                    EngineInput::Signal(RawSignal::new(
                        cam(c),
                        EventKind::Motion,
                        source,
                        [
                            SignalState::Active,
                            SignalState::Inactive,
                            SignalState::Pulse,
                        ][(n % 3) as usize],
                        arrival(now),
                    )),
                    &mut out,
                ),
                7 => engine.step(
                    EngineInput::Lost {
                        camera: cam(c),
                        source,
                        at: arrival(now),
                    },
                    &mut out,
                ),
                _ => {}
            }
            // Nearly every pending event is filtered at once; a few turn real or none later.
            for (id, e) in last.iter().rev().take(16) {
                let to = match (e.verdict(), rng.below(800)) {
                    (Verdict::Pending, 0..=720) => FILTERED,
                    (_, 798) => Verdict::Real,
                    (_, 799) => Verdict::None,
                    _ => continue,
                };
                engine.step(
                    EngineInput::Judged {
                        id: eid(*id),
                        camera: e.camera().clone(),
                        verdict: to,
                        complete: false,
                        at: arrival(now),
                    },
                    &mut out,
                );
            }
            idx.apply_events(&out).unwrap();
            for t in &out {
                last.insert(t.event.id().get(), t.event.clone());
                gone.remove(&t.event.id().get());
            }
            if rng.below(20) == 0 {
                video(&mut idx, CAMS[rng.below(2) as usize], T + now as i64);
            }
            if rng.below(60) == 0 {
                let before = stored(&idx);
                let r = idx
                    .prune_events(&PrunePolicy::default(), ms(T + now as i64))
                    .unwrap();
                assert_eq!((r.recording_rule, r.camera_cap, r.backstop), (0, 0, 0));
                pruned += r.filtered;
                let after = stored(&idx);
                for (id, e) in before {
                    if !after.contains_key(&id) {
                        assert!(
                            e.verdict().filter_reason().is_some() && !e.is_open(),
                            "{e:?}"
                        );
                        gone.insert(id);
                    }
                }
            }
        }
        assert_eq!(engine.counters().kept_evicted, 0);
        drop(idx); // the crash
        let mut idx = Index::open(&f.path).unwrap();
        idx.recover_open_events(ms(T + now as i64 + 1)).unwrap();
        let after = stored(&idx);
        for (id, e) in &last {
            let Some(now_stored) = after.get(id) else {
                assert!(gone.contains(id), "seed {seed}: lost {e:?}");
                out.clear();
                engine.step(
                    EngineInput::Judged {
                        id: eid(*id),
                        camera: e.camera().clone(),
                        verdict: Verdict::Real,
                        complete: false,
                        at: arrival(now),
                    },
                    &mut out,
                );
                assert!(out.is_empty(), "seed {seed}: pruned while held: {e:?}");
                continue;
            };
            assert!(!now_stored.is_open());
            assert_ne!(now_stored.verdict(), Verdict::Pending);
            if !e.is_open() {
                assert_eq!(now_stored.end(), e.end(), "seed {seed}");
            }
            assert_eq!(
                e.verdict() == Verdict::Real,
                now_stored.verdict() == Verdict::Real
            );
            if now_stored.verdict().filter_reason().is_some() {
                still_hidden += 1;
                out.clear();
                engine.step(
                    EngineInput::Judged {
                        id: eid(*id),
                        camera: e.camera().clone(),
                        verdict: Verdict::Real,
                        complete: false,
                        at: arrival(now),
                    },
                    &mut out,
                );
                assert!(
                    out.is_empty(),
                    "seed {seed} hold {hold}: hidden but held: {e:?}"
                );
            } else if e.verdict().filter_reason().is_some() {
                kept += 1;
            }
        }
        drop(idx);
        counts_hold(&f.path);
    }
    assert!(
        kept > 50 && pruned > 50 && still_hidden > 50,
        "{kept} {pruned} {still_hidden}"
    );
}

/// Copies the main file and the first `len` bytes of its log, as a crash would leave them.
fn crashed(from: &Path, wal: &[u8], len: usize) -> Fx {
    let to = fixture();
    let own = |p: &Path| {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600)).unwrap();
    };
    std::fs::copy(from, &to.path).unwrap();
    own(&to.path);
    let log = to.dir.path().join("index.db-wal");
    std::fs::write(&log, &wal[..len]).unwrap();
    own(&log);
    to
}

fn wal_of(path: &Path) -> Vec<u8> {
    std::fs::read(path.with_file_name("index.db-wal")).unwrap()
}

/// Every cut of the log worth a look: each frame boundary and the middle of each frame.
fn cuts(wal: &[u8], from: usize) -> Vec<usize> {
    let page = u32::from_be_bytes(wal[8..12].try_into().unwrap()) as usize;
    let frame = page + 24;
    (0..=(wal.len() - 32) / frame)
        .flat_map(|n| [32 + n * frame, 32 + n * frame + frame / 2])
        .filter(|cut| *cut >= from && *cut <= wal.len())
        .collect()
}

/// A power cut in the middle of the migration: the next start finds version 6 or 7 and ends with every
/// row, unjudged.
#[test]
fn a_migration_cut_at_any_frame_of_the_log_keeps_every_event() {
    let f = fixture();
    {
        let mut idx = Index::open(&f.path).unwrap();
        let batch: Vec<Transition> = (1..=400u64)
            .map(|id| {
                let start = T + id as i64 * 10;
                let end = (id % 50 != 0).then_some(start + 5);
                tr(ev(id, CAMS[(id % 2) as usize], start, end, Verdict::None))
            })
            .collect();
        idx.apply_events(&batch).unwrap();
    }
    let c = Connection::open(&f.path).unwrap();
    c.execute_batch(
        "ALTER TABLE cameras DROP COLUMN motion_detect; ALTER TABLE cameras DROP COLUMN motion_method; ALTER TABLE cameras DROP COLUMN motion_sensitivity; ALTER TABLE cameras DROP COLUMN motion_device; \
             DROP TABLE motion_masks; ALTER TABLE cameras DROP COLUMN registration; DROP TABLE event_recovery; DROP INDEX events_filtered; DROP INDEX events_pending; \
         ALTER TABLE users DROP COLUMN must_change_password; ALTER TABLE events DROP COLUMN filter_reason; ALTER TABLE events DROP COLUMN verdict; \
         PRAGMA user_version = 6; PRAGMA wal_checkpoint(TRUNCATE);",
    )
    .unwrap();
    // `c` stays open, so the log is not folded into the main file when the index closes.
    let main = std::fs::read(&f.path).unwrap();
    let want = {
        let idx = Index::open(&f.path).unwrap();
        stored(&idx)
    };
    assert_eq!(
        std::fs::read(&f.path).unwrap(),
        main,
        "all of it is in the log"
    );
    assert_eq!(want.len(), 400);
    let wal = wal_of(&f.path);
    let all_cuts = cuts(&wal, 32);
    assert!(all_cuts.len() > 10, "{}", all_cuts.len());
    for cut in all_cuts {
        let g = crashed(&f.path, &wal, cut);
        let idx = Index::open(&g.path).unwrap_or_else(|e| panic!("cut at {cut}: {e:?}"));
        assert_eq!(stored(&idx), want, "cut at {cut}");
        drop(idx);
        counts_hold(&g.path);
    }
    drop(c);
}

/// A power cut anywhere in the start-up reset and in retention: the next start and run end where an
/// uninterrupted one does, and no shown event is lost.
#[test]
fn a_reset_and_a_prune_cut_at_any_frame_of_the_log_end_in_the_same_state() {
    const CRASH: i64 = T + 10_000_000;
    let f = fixture();
    let mut idx = Index::open(&f.path).unwrap();
    let batch: Vec<Transition> = (1..=700u64)
        .map(|id| {
            let c = CAMS[(id % 2) as usize];
            // Old filtered, new filtered, pending, and events that are shown.
            let (start, v) = match id % 5 {
                0 => (T + id as i64, FILTERED),
                1 => (CRASH - 80_000 + id as i64, FILTERED),
                2 => (T + id as i64, Verdict::Pending),
                3 => (T + id as i64, Verdict::Real),
                _ => (T + id as i64, Verdict::None),
            };
            tr(ev(id, c, start, (id % 7 != 0).then_some(start + 5), v))
        })
        .collect();
    idx.apply_events(&batch).unwrap();
    idx.insert(
        &SegmentRecord::new(cam("cam-a"), ms(CRASH - 1000), 1000, 5, 1),
        Tier::Archive,
    )
    .unwrap();
    // No recording of these cameras begins after their events, or rule 1 would take them.
    for c in CAMS {
        video(&mut idx, c, T);
    }
    drop(idx);
    let c = Connection::open(&f.path).unwrap();
    c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); BEGIN; SELECT count(*) FROM events;")
        .unwrap();
    let finish = |idx: &mut Index| {
        idx.recover_open_events(ms(CRASH + 1)).unwrap();
        idx.prune_events(&PrunePolicy::default(), ms(CRASH))
            .unwrap();
        stored(idx)
    };
    let mut idx = Index::open(&f.path).unwrap();
    let want = finish(&mut idx);
    let wal = wal_of(&f.path);
    let hidden = |s: &BTreeMap<u64, Event>| {
        s.values()
            .filter(|e| e.verdict().filter_reason().is_some())
            .count()
    };
    assert_eq!(hidden(&want), 40, "20 for each camera");
    let all_cuts = cuts(&wal, 32);
    assert!(all_cuts.len() > 30, "{}", all_cuts.len());
    for cut in all_cuts.into_iter().step_by(3) {
        let g = crashed(&f.path, &wal, cut);
        let mut idx = Index::open(&g.path).unwrap_or_else(|e| panic!("cut at {cut}: {e:?}"));
        assert_eq!(finish(&mut idx), want, "cut at {cut}");
        drop(idx);
        counts_hold(&g.path);
    }
    drop(idx);
    drop(c);
}

/// Listings of every choice, camera, kind set and range equal core's own filter, page by page, while
/// verdicts change and retention runs between the pages: nothing twice, in order, and whatever was
/// selected all along is there.
#[test]
fn every_listing_matches_the_core_filter_while_verdicts_and_rows_change_between_pages() {
    let mut pages = 0;
    for seed in 0..60u64 {
        let mut rng = Rng(1_000 + seed);
        let f = fixture();
        let mut idx = Index::open(&f.path).unwrap();
        let batch: Vec<Transition> = (1..=90u64)
            .map(|id| {
                let start = T + rng.below(40) as i64 * 100;
                let end = (rng.below(6) != 0).then_some(start + rng.below(500) as i64);
                let v = match rng.below(8) {
                    0 => Verdict::None,
                    1 => Verdict::Real,
                    2 => Verdict::Pending,
                    _ => FILTERED,
                };
                let mut p = ev(id, CAMS[rng.below(2) as usize], start, end, v).into_parts();
                if rng.below(6) == 0 {
                    p.kind = EventKind::Person;
                    p.verdict = Verdict::None;
                }
                tr(Event::new(p).unwrap())
            })
            .collect();
        idx.apply_events(&batch).unwrap();
        let camera = [None, Some(cam(CAMS[0])), Some(cam(CAMS[1]))][rng.below(3) as usize].clone();
        let kinds: &[EventKind] =
            [&[][..], &[EventKind::Motion], &[EventKind::Person]][rng.below(3) as usize];
        let a = T + rng.below(45) as i64 * 100;
        let b = a + rng.below(30) as i64 * 100;
        let from = (rng.below(2) == 0).then_some(ms(a));
        let to = (rng.below(2) == 0).then_some(ms(b));
        for show in EventShow::ALL {
            let filter = EventFilter::new(camera.clone(), kinds, from, to)
                .unwrap()
                .with_show(show);
            let select = |idx: &Index| -> BTreeSet<u64> {
                stored(idx)
                    .values()
                    .filter(|e| filter.matches(e))
                    .map(|e| e.id().get())
                    .collect()
            };
            let mut always = select(&idx);
            let mut ever = always.clone();
            let limit = EventLimit::new(1 + rng.below(9) as usize).unwrap();
            let (mut seen, mut cursor) = (Vec::new(), None);
            loop {
                let page = idx.list_events(&filter, limit, cursor.as_ref()).unwrap();
                pages += 1;
                seen.extend(page.items.iter().map(|e| (e.started_at(), e.id())));
                cursor = page.next;
                if cursor.is_none() {
                    break;
                }
                match rng.below(4) {
                    0 => {
                        idx.prune_events(&PrunePolicy::default(), ms(T)).unwrap();
                    }
                    1 | 2 => {
                        let have = stored(&idx);
                        let e = have.values().nth(rng.below(have.len() as u64) as usize);
                        let mut p = e.unwrap().clone().into_parts();
                        if p.kind == EventKind::Motion {
                            p.verdict =
                                [Verdict::None, Verdict::Real, FILTERED][rng.below(3) as usize];
                            put(&mut idx, Event::new(p).unwrap());
                        }
                    }
                    _ => {}
                }
                let now = select(&idx);
                always.retain(|id| now.contains(id));
                ever.extend(now);
            }
            assert!(
                seen.windows(2).all(|w| w[0] > w[1]),
                "seed {seed} {show:?}: {seen:?}"
            );
            let seen: BTreeSet<u64> = seen.iter().map(|(_, id)| id.get()).collect();
            assert!(always.is_subset(&seen), "seed {seed} {show:?}: skipped");
            assert!(
                seen.is_subset(&ever),
                "seed {seed} {show:?}: never selected"
            );
        }
        drop(idx);
        counts_hold(&f.path);
    }
    assert!(pages > 500, "{pages}");
}

/// The writes of one event, and any of them again later (a retry after a time-out that did commit):
/// the row ends as the last one says, closed, whatever order the repeats come in.
#[test]
fn a_repeated_earlier_write_never_undoes_a_later_one() {
    let open = |v| ev(1, "cam-a", T, None, v);
    let closed = |v| ev(1, "cam-a", T, Some(T + 5_000), v);
    let histories = [
        vec![
            open(Verdict::Pending),
            closed(Verdict::Pending),
            closed(FILTERED),
            closed(Verdict::None),
            closed(Verdict::Real),
        ],
        vec![
            open(Verdict::Pending),
            open(FILTERED),
            closed(FILTERED),
            closed(Verdict::Real),
        ],
        vec![
            open(Verdict::Pending),
            open(FILTERED),
            closed(FILTERED),
            closed(Verdict::None),
        ],
        vec![
            open(Verdict::Pending),
            closed(Verdict::None),
            closed(Verdict::Real),
        ],
        vec![open(Verdict::Real), closed(Verdict::Real)],
    ];
    for h in histories {
        // Bit `i` of `skip`: write `i` was coalesced away in the queue.
        for skip in 0..(1u32 << (h.len() - 1)) {
            let kept: Vec<&Event> = h
                .iter()
                .enumerate()
                .filter(|(i, _)| skip & (1 << i) == 0)
                .map(|(_, e)| e)
                .collect();
            for again in 0..kept.len() {
                let f = fixture();
                let mut idx = Index::open(&f.path).unwrap();
                for (i, e) in kept.iter().enumerate() {
                    put(&mut idx, (*e).clone());
                    if i >= again {
                        put(&mut idx, kept[again].clone());
                    }
                }
                let got = idx.get_event(eid(1)).unwrap().unwrap();
                assert_eq!(
                    got.verdict(),
                    h.last().unwrap().verdict(),
                    "{skip:b} {again}"
                );
                assert_eq!(got.end(), h.last().unwrap().end());
            }
        }
    }
}
