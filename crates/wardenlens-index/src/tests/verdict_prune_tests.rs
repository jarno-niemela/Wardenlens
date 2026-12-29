//! Retention rule 0 (ticket #819, ADR 0017 section 6): the 20 newest closed filtered events of a
//! camera stay, and the rule deletes nothing else.

use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;
use wardenlens_core::events::{PrunePolicy, PruneReport, Verdict};
use wardenlens_core::storage::{SegmentIndex, Tier};

use super::event_tests::*;
use super::verdict_tests::*;
use super::*;
use crate::EVENT_BATCH_ROWS;

const KEEP: usize = 20;

fn prune(idx: &mut Index) -> PruneReport {
    idx.prune_events(&PrunePolicy::default(), ms(T)).unwrap()
}

fn all_ids(idx: &Index) -> Vec<u64> {
    let mut s = idx
        .conn
        .prepare("SELECT id FROM events ORDER BY id")
        .unwrap();
    s.query_map([], |r| r.get::<_, i64>(0))
        .unwrap()
        .map(|id| u64::try_from(id.unwrap()).unwrap())
        .collect()
}

/// Closed filtered rows for `camera`, as [`bulk`] writes them.
fn bulk_filtered(idx: &Index, camera: &str, start: i64, n: i64) {
    bulk(idx, camera, start, 10, n, false);
    idx.conn
        .execute(
            "UPDATE events SET verdict = 3, filter_reason = 1 \
             WHERE camera_id = ?1 AND started_at_ms >= ?2",
            rusqlite::params![camera, start],
        )
        .unwrap();
}

#[test]
fn the_newest_20_closed_filtered_events_of_each_camera_stay() {
    for rows in [0i64, 19, 20, 21, 45] {
        let (_f, mut idx) = open_new();
        bulk_filtered(&idx, "cam-a", T, rows);
        bulk_filtered(&idx, "cam-b", T, 21);
        let r = prune(&mut idx);
        let gone = u64::try_from(rows - 20).unwrap_or(0);
        assert_eq!(
            (r.filtered, r.recording_rule, r.camera_cap, r.backstop),
            (gone + 1, 0, 0, 0),
            "{rows}"
        );
        let first = i64::max(1, rows - 19);
        let want: Vec<u64> = (first..=rows)
            .chain(rows + 2..=rows + 21)
            .map(|id| u64::try_from(id).unwrap())
            .collect();
        assert_eq!(all_ids(&idx), want, "{rows}");
        assert_eq!(counts(&idx), group_by(&idx));
        assert_eq!(prune(&mut idx), PruneReport::default(), "a second run");
    }
}

#[test]
fn the_start_decides_and_the_id_breaks_a_tie() {
    let (_f, mut idx) = open_new();
    // The older the id, the newer the start, two events to each start.
    for id in 1..=24u64 {
        let start = T + 1000 - n(id / 2);
        idx.apply_event(&tr(judged(closed(id, "cam1", start, start + 5), FILTERED)))
            .unwrap();
    }
    assert_eq!(prune(&mut idx).filtered, 4);
    // By start: 1, then 2 and 3, 4 and 5, ...; the last place goes to 21, not to 20.
    let want: Vec<u64> = (1..=19).chain([21]).collect();
    assert_eq!(all_ids(&idx), want);
}

#[test]
fn open_events_and_every_other_verdict_neither_go_nor_count() {
    let (_f, mut idx) = open_new();
    let mut id = 0;
    for v in [Verdict::None, Verdict::Pending, Verdict::Real] {
        for _ in 0..30 {
            id += 1;
            idx.apply_event(&tr(judged(closed(id, "cam1", T + n(id), T + n(id)), v)))
                .unwrap();
        }
    }
    for _ in 0..30 {
        id += 1;
        idx.apply_event(&tr(judged(open(id, "cam1", T + n(id)), FILTERED)))
            .unwrap();
    }
    // 20 closed filtered ones, older than all of the above.
    for i in 1..=20 {
        id += 1;
        idx.apply_event(&tr(judged(closed(id, "cam1", T - n(i), T), FILTERED)))
            .unwrap();
    }
    assert_eq!(prune(&mut idx), PruneReport::default());
    assert_eq!(n_rows(&idx), 140);
}

#[test]
fn a_step_deletes_at_most_250_rows_in_one_transaction() {
    for (rows, txs) in [(20i64, 0i64), (21, 1), (270, 1), (271, 2), (520, 2)] {
        let (_f, mut idx) = open_new();
        bulk_filtered(&idx, "cam1", T, rows);
        let mut plan = idx.prune_plan(&PrunePolicy::default()).unwrap();
        let mut steps = 0;
        loop {
            let g = generation(&idx);
            let Some(r) = idx.prune_step(&mut plan).unwrap() else {
                assert_eq!(generation(&idx), g);
                break;
            };
            assert_eq!(generation(&idx) - g, 1);
            assert!(r.filtered >= 1 && r.filtered <= n_batch());
            steps += 1;
        }
        assert_eq!(steps, txs, "{rows}");
        assert_eq!(n_rows(&idx), 20);
    }
}

fn n_batch() -> u64 {
    u64::try_from(EVENT_BATCH_ROWS).unwrap()
}

/// What rule 0 takes counts for the camera's row cap, so rule 2 takes no unfiltered event for it.
#[test]
fn rows_deleted_by_rule_0_are_not_deleted_again_by_the_row_cap() {
    let (_f, mut idx) = open_new();
    bulk(&idx, "cam1", T, 10, 80, false); // older, not filtered
    bulk_filtered(&idx, "cam1", T + 1_000_000, 60);
    let r = idx
        .prune_events(&PrunePolicy::new(100).unwrap(), ms(T))
        .unwrap();
    assert_eq!((r.filtered, r.camera_cap), (40, 0));
    assert_eq!(n_rows(&idx), 100);
}

/// The same for the global backstop: what rule 0 took makes room, so no camera gives up more.
#[test]
fn rows_deleted_by_rule_0_make_room_under_the_global_backstop() {
    let (_f, mut idx) = open_new();
    bulk_filtered(&idx, "cam-a", T, 60);
    bulk(&idx, "cam-b", T, 10, 100, false);
    let policy = PrunePolicy::default();
    let r = idx.prune_with_backstop(policy, 120).unwrap().report;
    assert_eq!((r.filtered, r.camera_cap, r.backstop), (40, 0, 0));
    assert_eq!(n_rows(&idx), 120);
}

#[derive(Debug, Clone)]
enum Op {
    /// A new open or closed event with this start and verdict.
    New(usize, i64, bool, usize),
    /// A verdict, late or not, for one of the events seen so far.
    Judge(usize, usize),
    /// Closes one of the events seen so far.
    Close(usize),
    Prune,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        // Mostly filtered (index 3 and above), few starts so that they tie.
        12 => (0usize..2, 0i64..40, any::<bool>(), prop_oneof![1 => 0usize..3, 6 => 3usize..6])
            .prop_map(|(c, s, open, v)| Op::New(c, s, open, v)),
        3 => (any::<usize>(), 0usize..6).prop_map(|(i, v)| Op::Judge(i, v)),
        3 => any::<usize>().prop_map(Op::Close),
        1 => Just(Op::Prune),
    ]
}

/// Many runs over random events, against a model: after every run at most 20 closed filtered events
/// per camera, exactly the newest, and nothing else has gone. The counters and the recordings hold.
#[test]
fn random_events_verdicts_and_runs_never_lose_an_event_that_is_not_an_old_filtered_one() {
    use proptest::test_runner::{Config, RngAlgorithm, TestRng, TestRunner};
    const CAMS: [&str; 2] = ["cam-a", "cam-b"];
    let config = Config {
        cases: 20,
        failure_persistence: None,
        ..Config::default()
    };
    // Always the same cases, so that the count at the end is too.
    let rng = TestRng::deterministic_rng(RngAlgorithm::ChaCha);
    let mut runner = TestRunner::new_with_rng(config, rng);
    let ops = proptest::collection::vec(op(), 100..200);
    let deleted_in = std::cell::Cell::new(0u64);
    runner
        .run(&ops, |ops| {
            let (_f, mut idx) = open_new();
            idx.insert(&rec("cam-a", T - 1000, 1000, 5, 1), Tier::Hot)
                .unwrap();
            // What the store must hold: the event as last written.
            let mut model: BTreeMap<u64, wardenlens_core::events::Event> = BTreeMap::new();
            let pick = |model: &BTreeMap<u64, _>, i: usize| {
                model.keys().nth(i % model.len().max(1)).copied()
            };
            let mut next = 1u64;
            for op in ops.into_iter().chain([Op::Prune]) {
                match op {
                    Op::New(c, s, is_open, v) => {
                        let e = if is_open {
                            open(next, CAMS[c], T + s)
                        } else {
                            closed(next, CAMS[c], T + s, T + s + 5)
                        };
                        let e = judged(e, verdicts()[v]);
                        idx.apply_event(&tr(e.clone())).unwrap();
                        model.insert(next, e);
                        next += 1;
                    }
                    Op::Judge(i, v) => {
                        let Some(id) = pick(&model, i) else { continue };
                        let e = model[&id].clone();
                        let to = verdicts()[v];
                        idx.apply_event(&tr(judged(e.clone(), to))).unwrap();
                        let taken = if e.is_open() {
                            e.verdict() != Verdict::Real
                        } else {
                            e.verdict().may_become(to)
                        };
                        if taken {
                            model.insert(id, judged(e, to));
                        }
                    }
                    Op::Close(i) => {
                        let Some(id) = pick(&model, i) else { continue };
                        let e = model[&id].clone();
                        if e.is_open() {
                            let start = e.started_at().as_i64();
                            let camera = e.camera().as_str().to_owned();
                            let e = judged(closed(id, &camera, start, start + 5), e.verdict());
                            idx.apply_event(&tr(e.clone())).unwrap();
                            model.insert(id, e);
                        }
                    }
                    Op::Prune => {
                        for c in CAMS {
                            let mut old: Vec<_> = model
                                .values()
                                .filter(|e| e.camera().as_str() == c && !e.is_open())
                                .filter(|e| e.verdict().filter_reason().is_some())
                                .map(|e| (std::cmp::Reverse(e.started_at()), e.id()))
                                .collect();
                            old.sort_by_key(|(start, id)| (*start, std::cmp::Reverse(*id)));
                            for (_, id) in old.iter().skip(KEEP) {
                                model.remove(&id.get());
                            }
                        }
                        let r = prune(&mut idx);
                        deleted_in.set(deleted_in.get() + r.filtered);
                        prop_assert_eq!((r.recording_rule, r.camera_cap, r.backstop), (0, 0, 0));
                    }
                }
                let stored: BTreeSet<u64> = all_ids(&idx).into_iter().collect();
                prop_assert_eq!(&stored, &model.keys().copied().collect());
                prop_assert_eq!(counts(&idx), group_by(&idx));
            }
            for (id, e) in &model {
                prop_assert_eq!(idx.get_event(eid(*id)).unwrap(), Some(e.clone()));
            }
            prop_assert_eq!(idx.bytes_by_tier().unwrap().hot.segments, 1);
            Ok(())
        })
        .unwrap();
    let deleted = deleted_in.get();
    assert!(deleted > 50, "the rule was reached: {deleted}");
}
