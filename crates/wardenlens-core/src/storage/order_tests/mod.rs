//! The order of a plan (ticket #900): the hot volume first, each move with only the archive
//! deletions it needs, the archive's own deletions last. Everything else is compared with the
//! planner of before.

mod before_900;

use std::cell::Cell;
use std::collections::{HashMap, HashSet};

use proptest::prelude::*;
use proptest::test_runner::TestRunner;

use crate::time::{DurationMs, Timestamp};

use super::{
    Action, ArchiveState, ArchiveStatus, Carried, MinFreePercent, Plan, PlanInput, Policy,
    SegmentId, StoredSegment, Tier, VolumeSpace, plan, plan_carried,
};

const fn vol(capacity_bytes: u64, free_bytes: u64) -> VolumeSpace {
    VolumeSpace {
        capacity_bytes,
        free_bytes,
    }
}

fn seg(id: u64, tier: Tier, bytes: u64) -> StoredSegment {
    StoredSegment {
        id: SegmentId::new(id),
        tier,
        bytes,
        ended_at: Timestamp::from_unix_millis(i64::try_from(id).unwrap()),
    }
}

/// Ids are the order in time. Floors of 25 %, no reserve, nothing is aged.
fn input(hot: VolumeSpace, archive: VolumeSpace, segments: &[StoredSegment]) -> PlanInput<'_> {
    PlanInput {
        hot,
        archive: ArchiveState::Available(archive),
        segments,
        now: Timestamp::from_unix_millis(0),
        policy: Policy {
            hot_max_age: DurationMs::from_millis(u64::MAX),
            emergency_reserve_bytes: 0,
            ..Policy::default()
        },
        ingested_bytes: 0,
        rolling_budget: None,
        rolling_ceiling: None,
    }
}

fn del(id: u64) -> Action {
    Action::Delete(SegmentId::new(id))
}

fn mv(id: u64) -> Action {
    Action::MoveToArchive(SegmentId::new(id))
}

fn archive_and_hot(archived: u64, hot: u64) -> Vec<StoredSegment> {
    (0..archived + hot)
        .map(|i| {
            let tier = if i < archived {
                Tier::Archive
            } else {
                Tier::Hot
            };
            seg(i, tier, 10)
        })
        .collect()
}

#[test]
fn each_move_comes_right_after_its_own_deletions_and_the_archives_excess_comes_last() {
    // The archive is 60 below its floor of 250; the hot volume needs two moves.
    let segs = archive_and_hot(12, 5);
    let p = plan(&input(vol(1000, 245), vol(1000, 190), &segs)).unwrap();
    let mut want = vec![del(0), mv(12), del(1), mv(13)];
    want.extend((2..9).map(del)); // from 190 to the target of 260
    assert_eq!(p.actions, want);
    assert_eq!(p.kept_moves, 2);
}

#[test]
fn an_archive_at_its_floor_makes_room_to_the_floor_first_and_the_headroom_last() {
    let segs = archive_and_hot(12, 5);
    let p = plan(&input(vol(1000, 245), vol(1000, 255), &segs)).unwrap();
    assert_eq!(p.actions, vec![del(0), mv(12), del(1), mv(13), del(2)]);
}

#[test]
fn what_the_archive_cannot_keep_passes_through_it_oldest_first() {
    // The archive can hold 30 above its floor and holds 20; 50 have to leave the hot volume.
    let segs = archive_and_hot(2, 8);
    let p = plan(&input(vol(1000, 210), vol(1000, 260), &segs)).unwrap();
    assert_eq!(
        p.actions,
        vec![
            mv(2),
            del(0),
            mv(3),
            del(1),
            mv(4),
            del(2),
            mv(5),
            del(3),
            mv(6)
        ]
    );
    assert_eq!(p.archive, ArchiveStatus::Full);
    assert_eq!(p.kept_moves, 3);
}

#[test]
fn a_segment_larger_than_the_archives_room_is_deleted_and_the_others_still_pass() {
    let mut segs = archive_and_hot(2, 8);
    segs[3].bytes = 40;
    let p = plan(&input(vol(1000, 200), vol(1000, 260), &segs)).unwrap();
    assert_eq!(p.actions, vec![mv(2), del(3), del(0), mv(4), del(1)]);
    assert_eq!(p.kept_moves, 1);
}

#[test]
fn room_made_earlier_counts_for_the_next_move_and_only_once() {
    let segs = archive_and_hot(12, 5);
    let pin = input(vol(1000, 245), vol(1000, 190), &segs);
    let first = |room_made| {
        let c = Carried {
            room_made,
            ..Carried::default()
        };
        let p = plan_carried(&pin, &c).unwrap();
        p.actions.into_iter().take(3).collect::<Vec<_>>()
    };
    assert_eq!(first(9), vec![del(0), mv(12), del(1)]);
    assert_eq!(first(10), vec![mv(12), del(0), mv(13)]);
    assert_eq!(first(100), vec![mv(12), del(0), mv(13)]);
}

#[test]
fn room_made_earlier_that_other_files_took_is_made_again() {
    let segs = archive_and_hot(12, 5);
    let mut pin = input(vol(1000, 245), vol(1000, 4), &segs);
    pin.policy.archive_min_free = MinFreePercent::new(0).unwrap();
    let carried = Carried {
        room_made: 100,
        ..Carried::default()
    };
    let p = plan_carried(&pin, &carried).unwrap();
    assert_eq!(p.actions[..2], [del(0), mv(12)]);
}

#[test]
fn an_archive_exactly_at_its_floor_is_not_below_it() {
    let segs = archive_and_hot(4, 5);
    let p = plan(&input(vol(1000, 250), vol(1000, 250), &segs)).unwrap();
    assert_eq!(p.actions, []);
    // Two moves of 10 leave exactly the floor; that is no reason to make headroom.
    let p = plan(&input(vol(1000, 249), vol(1000, 270), &segs)).unwrap();
    assert_eq!(p.actions, [mv(4), mv(5)]);
}

#[test]
fn what_passes_through_goes_before_newer_video_that_was_already_archived() {
    // The archive's two segments are newer than everything on the hot volume.
    let mut segs = archive_and_hot(0, 8);
    segs.extend([seg(8, Tier::Archive, 10), seg(9, Tier::Archive, 10)]);
    let p = plan(&input(vol(1000, 210), vol(1000, 260), &segs)).unwrap();
    assert_eq!(p.kept_moves, 3);
    let want = [
        mv(0),
        del(0),
        mv(1),
        del(1),
        mv(2),
        del(2),
        mv(3),
        del(3),
        mv(4),
    ];
    assert_eq!(p.actions, want);
}

#[test]
fn a_reserve_that_only_undeletable_video_could_restore_is_out_of_reach() {
    let segs = archive_and_hot(0, 5);
    let mut pin = input(vol(1000, 255), vol(1000, 260), &segs);
    pin.archive = ArchiveState::Unavailable;
    pin.policy.emergency_reserve_bytes = 290;
    let stuck = Carried {
        undeletable: [0, 1, 2].map(SegmentId::new).into(),
        ..Carried::default()
    };
    assert!(!plan(&pin).unwrap().reserve_floor_unreachable);
    assert!(
        plan_carried(&pin, &stuck)
            .unwrap()
            .reserve_floor_unreachable
    );
}

#[test]
fn what_cannot_be_moved_stays_unless_the_archive_is_too_small() {
    let stuck = |ids: &[u64]| Carried {
        unmovable: ids.iter().copied().map(SegmentId::new).collect(),
        ..Carried::default()
    };
    // Room for all: the next ones move, and nothing is deleted.
    let segs = archive_and_hot(2, 8);
    let pin = input(vol(1000, 245), vol(1000, 400), &segs);
    let p = plan_carried(&pin, &stuck(&[2, 4])).unwrap();
    assert_eq!((p.actions, p.kept_moves), (vec![mv(3), mv(5)], 2));
    let p = plan_carried(&pin, &stuck(&[2, 3, 4, 5, 6, 7, 8, 9])).unwrap();
    assert_eq!(p.actions, []);
    // Room for 30 and 50 have to go: 3, 5 and 6 are kept, 2 and 4 are given up and cannot pass.
    let pin = input(vol(1000, 210), vol(1000, 260), &segs);
    let p = plan_carried(&pin, &stuck(&[2, 4])).unwrap();
    assert_eq!(p.kept_moves, 3);
    let want = [mv(3), del(0), mv(5), del(1), mv(6), del(2), del(4)];
    assert_eq!(p.actions, want);
    // Only what cannot pass is given up: what moved in stays.
    let p = plan_carried(&pin, &stuck(&[2, 3, 4, 5, 6])).unwrap();
    assert!(!p.actions.contains(&del(7)), "{:?}", p.actions);
}

#[test]
fn what_refused_before_is_deleted_first_with_the_fewest_failures_first() {
    let segs = archive_and_hot(0, 6);
    let carried = Carried {
        retried: [(1, 2), (3, 1), (4, 1)]
            .map(|(id, n)| (SegmentId::new(id), n))
            .into(),
        ..Carried::default()
    };
    // Nothing can be archived: 40 have to go.
    let mut pin = input(vol(1000, 220), vol(1000, 260), &segs);
    pin.archive = ArchiveState::Unavailable;
    let p = plan_carried(&pin, &carried).unwrap();
    assert_eq!(p.actions, [del(3), del(4), del(1), del(0)]);
    // What moves goes in the order of time, also when the archive cannot keep it.
    pin.archive = ArchiveState::Available(vol(1000, 260));
    let p = plan_carried(&pin, &carried).unwrap();
    let moved = moves(&p.actions);
    assert_eq!(p.kept_moves, 1);
    assert_eq!(moved, [mv(0), mv(1), mv(2), mv(3)]);
}

#[test]
fn what_cannot_be_deleted_is_not_chosen_and_gives_no_space() {
    let segs = archive_and_hot(4, 5);
    let carried = |ids: &[u64]| Carried {
        room_made: 0,
        undeletable: ids.iter().copied().map(SegmentId::new).collect(),
        ..Carried::default()
    };
    // The archive's rows: the next one goes instead.
    let pin = input(vol(1000, 255), vol(1000, 250), &segs);
    let hot_low = PlanInput {
        hot: vol(1000, 249),
        ..pin
    };
    let p = plan_carried(&hot_low, &carried(&[0, 2])).unwrap();
    assert_eq!(p.actions[..2], [del(1), mv(4)]);
    // None can go: the archive has no room, so the hot volume deletes.
    let p = plan_carried(&hot_low, &carried(&[0, 1, 2, 3])).unwrap();
    assert_eq!(p.actions, vec![del(4), del(5)]);
    assert_eq!(p.archive, ArchiveStatus::Full);
    // The hot volume's rows, without an archive: skipped, and never a reason to delete the rest
    // when that cannot reach the floor.
    let alone = |free, stuck: &[u64]| {
        let pin = PlanInput {
            hot: vol(1000, free),
            archive: ArchiveState::Unavailable,
            ..pin
        };
        plan_carried(&pin, &carried(stuck)).unwrap()
    };
    assert_eq!(alone(245, &[4, 6]).actions, vec![del(5), del(7)]);
    assert_eq!(alone(210, &[]).actions, (4..9).map(del).collect::<Vec<_>>());
    assert_eq!(alone(210, &[4, 5]).actions, vec![]);
}

fn volume() -> impl Strategy<Value = VolumeSpace> {
    (1_u64..=1_000_000).prop_flat_map(|c| (Just(c), 0..=c).prop_map(|(c, f)| vol(c, f)))
}

type World = (
    VolumeSpace,
    ArchiveState,
    Vec<StoredSegment>,
    Policy,
    u64,
    Option<u64>,
    Option<u64>,
);

prop_compose! {
    fn world()(
        hot in volume(),
        archive in prop::option::weighted(0.9, volume()),
        segs in prop::collection::vec((any::<bool>(), 0_u64..50_000, 0_i64..2_000_000), 0..40),
        // Half the worlds are in the normal order: the archive older than the hot volume.
        in_order in any::<bool>(),
        (hot_pct, arch_pct) in (0_u8..=90, 0_u8..=90),
        max_age in 0_u64..2_000_000,
        reserve in prop_oneof![Just(0_u64), 0_u64..500_000],
        (ingested, budget, ceiling) in (
            0_u64..100_000,
            prop::option::of(0_u64..200_000),
            prop::option::of(0_u64..200_000),
        ),
    ) -> World {
        let segs = segs
            .into_iter()
            .enumerate()
            .map(|(i, (is_hot, bytes, ended))| StoredSegment {
                id: SegmentId::new(u64::try_from(i).unwrap()),
                tier: if is_hot { Tier::Hot } else { Tier::Archive },
                bytes,
                ended_at: Timestamp::from_unix_millis(
                    if in_order && is_hot { ended + 2_000_000 } else { ended },
                ),
            })
            .collect();
        let policy = Policy {
            hot_min_free: MinFreePercent::new(hot_pct).unwrap(),
            archive_min_free: MinFreePercent::new(arch_pct).unwrap(),
            hot_max_age: DurationMs::from_millis(max_age),
            emergency_reserve_bytes: reserve,
        };
        let state = archive.map_or(ArchiveState::Unavailable, ArchiveState::Available);
        (hot, state, segs, policy, ingested, budget, ceiling)
    }
}

/// The ids a plan takes from the hot volume, in order, and the ids it deletes from the archive.
fn sides(actions: &[Action], segs: &[StoredSegment]) -> (Vec<SegmentId>, Vec<SegmentId>) {
    let mut on_hot: HashSet<SegmentId> = segs
        .iter()
        .filter(|s| s.tier == Tier::Hot)
        .map(|s| s.id)
        .collect();
    let (mut leaving, mut evicted) = (Vec::new(), Vec::new());
    for a in actions {
        let (Action::MoveToArchive(id) | Action::Delete(id)) = a;
        if on_hot.remove(id) {
            leaving.push(*id);
        } else {
            evicted.push(*id);
        }
    }
    (leaving, evicted)
}

fn moves(actions: &[Action]) -> Vec<Action> {
    let is_move = |a: &&Action| matches!(a, Action::MoveToArchive(_));
    actions.iter().filter(is_move).copied().collect()
}

/// Checks every step of `p` with its own arithmetic: a move leaves the archive at its floor or no
/// fuller than before the deletions made for it, with not one deletion too many, and nothing of
/// the archive's own comes before anything that leaves the hot volume.
fn check_steps(p: &Plan, pin: &PlanInput<'_>, room_made: u64) -> Result<(), TestCaseError> {
    let ArchiveState::Available(space) = pin.archive else {
        return Ok(());
    };
    let floor = space.capacity_bytes * u64::from(pin.policy.archive_min_free.get()) / 100;
    let by_id: HashMap<SegmentId, StoredSegment> =
        pin.segments.iter().map(|s| (s.id, *s)).collect();
    let mut hot: HashSet<SegmentId> = pin
        .segments
        .iter()
        .filter(|s| s.tier == Tier::Hot)
        .map(|s| s.id)
        .collect();
    let mut free = space.free_bytes;
    let mut before = free.saturating_sub(room_made);
    let mut last = None;
    let last_hot = p
        .actions
        .iter()
        .rposition(|a| matches!(a, Action::MoveToArchive(_)));
    for (i, a) in p.actions.iter().enumerate() {
        match a {
            Action::MoveToArchive(id) => {
                let bytes = by_id[id].bytes;
                prop_assert!(hot.remove(id));
                prop_assert!(bytes <= free, "no room at all");
                let after = free - bytes;
                prop_assert!(after >= floor.min(before), "{after} left, floor {floor}");
                if let Some(last) = last {
                    let without = after.saturating_sub(last);
                    prop_assert!(
                        bytes == 0 || free - last < bytes || without < floor.min(before),
                        "the last deletion was not needed"
                    );
                }
                free = after;
                (before, last) = (free, None);
            }
            Action::Delete(id) if hot.remove(id) => {
                prop_assert!(last.is_none() && last_hot.is_none_or(|l| i < l || before == free));
            }
            Action::Delete(id) => {
                free += by_id[id].bytes;
                last = Some(by_id[id].bytes);
            }
        }
    }
    Ok(())
}

/// Compared with the planner of before: the same states, the same video leaves the hot volume in the
/// same order, and while the archive can keep what moves, the very same actions, only ordered anew.
/// When it cannot, what was deleted from the hot volume passes through the archive.
#[test]
fn only_the_order_differs_from_before() {
    // How many cases had moves with deletions on the archive, and how many passed video through.
    let (reordered, passed) = (Cell::new(0_u32), Cell::new(0_u32));
    let one = |(
        hot,
        archive,
        segments,
        policy,
        ingested_bytes,
        rolling_budget,
        rolling_ceiling,
    ): World| {
        let pin = PlanInput {
            hot,
            archive,
            segments: &segments,
            now: Timestamp::from_unix_millis(2_000_000),
            policy,
            ingested_bytes,
            rolling_budget,
            rolling_ceiling,
        };
        let old = before_900::plan(&pin).unwrap();
        let new = plan(&pin).unwrap();
        prop_assert_eq!(new.archive, old.archive);
        prop_assert_eq!(new.hot, old.hot);
        prop_assert_eq!(new.rolling_budget, old.rolling_budget);
        prop_assert_eq!(new.rolling_ceiling, old.rolling_ceiling);
        prop_assert_eq!(new.archive_below_floor, old.archive_below_floor);
        prop_assert_eq!(new.reserve_floor_unreachable, old.reserve_floor_unreachable);
        let (old_leaving, old_evicted) = sides(&old.actions, &segments);
        let (leaving, evicted) = sides(&new.actions, &segments);
        prop_assert_eq!(&leaving, &old_leaving);
        let (old_moves, new_moves) = (moves(&old.actions), moves(&new.actions));
        prop_assert_eq!(new.kept_moves, old_moves.len());
        prop_assert_eq!(&new_moves[..new.kept_moves], &old_moves[..]);
        if new_moves.len() == old_moves.len() {
            reordered
                .set(reordered.get() + u32::from(!evicted.is_empty() && !new_moves.is_empty()));
            prop_assert_eq!(evicted, old_evicted);
        } else {
            passed.set(passed.get() + 1);
        }
        check_steps(&new, &pin, 0)
    };
    let mut runner = TestRunner::new(ProptestConfig::with_cases(1500));
    runner.run(&world(), one).unwrap();
    assert!(reordered.get() > 0, "no case with moves and deletions");
    assert!(passed.get() > 0, "no case passed video through the archive");
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1500))]

    /// The same step rules with room carried over and files that cannot be deleted.
    #[test]
    fn every_move_gets_only_the_room_it_needs(
        (hot, archive, segments, policy, ingested_bytes, rolling_budget, rolling_ceiling) in world(),
        room_made in 0_u64..60_000,
        stuck in prop::collection::hash_set(0_u64..40, 0..10),
        unreadable in prop::collection::hash_set(0_u64..40, 0..10),
    ) {
        let pin = PlanInput {
            hot, archive, segments: &segments, now: Timestamp::from_unix_millis(2_000_000),
            policy, ingested_bytes, rolling_budget, rolling_ceiling,
        };
        let carried = Carried {
            room_made,
            undeletable: stuck.into_iter().map(SegmentId::new).collect(),
            unmovable: unreadable.into_iter().map(SegmentId::new).collect(),
            ..Carried::default()
        };
        let p = plan_carried(&pin, &carried).unwrap();
        check_steps(&p, &pin, room_made)?;
        let moved = moves(&p.actions);
        for id in &carried.unmovable {
            prop_assert!(!moved.contains(&Action::MoveToArchive(*id)));
        }
        for id in &carried.undeletable {
            prop_assert!(!p.actions.contains(&Action::Delete(*id)) || moved.contains(&Action::MoveToArchive(*id)));
        }
    }

    /// With the archive in its normal order (older than the hot volume), what is lost is always
    /// the oldest of all, unless a segment does not fit the archive.
    #[test]
    fn the_oldest_video_goes_first(
        archived in 0_u64..30, on_hot in 1_u64..30,
        hot_free in 0_u64..300, arch_free in 0_u64..400,
    ) {
        let segs = archive_and_hot(archived, on_hot);
        let p = plan(&input(vol(1000, hot_free), vol(1000, arch_free), &segs)).unwrap();
        let moved = moves(&p.actions);
        let gone: Vec<u64> = p.actions.iter().filter_map(|a| match a {
            Action::Delete(id) => Some(id.as_u64()),
            Action::MoveToArchive(_) => None,
        }).collect();
        if gone.iter().any(|id| *id >= archived && !moved.contains(&mv(*id))) {
            // Deleted from the hot volume: only when not one segment fits the archive.
            prop_assert!(moved.is_empty() && arch_free + archived * 10 < 260);
            return Ok(());
        }
        prop_assert!(gone.iter().copied().eq((0..).take(gone.len())), "{gone:?}");
    }
}
