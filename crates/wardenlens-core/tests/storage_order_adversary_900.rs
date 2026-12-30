//! Attacks on the order within a tick (ticket #900), through the public planner only: every plan
//! is carried out step by step on a naive model of the two disks, for some of its actions only.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code; failures should panic"
)]

use std::collections::HashMap;

use proptest::prelude::*;
use wardenlens_core::storage::{
    Action, ArchiveState, ArchiveStatus, Carried, MinFreePercent, PlanInput, Policy, SegmentId,
    StoredSegment, Tier, VolumeSpace, plan_carried,
};
use wardenlens_core::time::{DurationMs, Timestamp};

const CAP: u64 = 1000;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4000))]
    #[test]
    fn a_plan_cut_off_anywhere_keeps_the_oldest_first_and_both_disks_safe(
        archived in prop::collection::vec(1_u64..60, 0..15),
        on_hot in prop::collection::vec(1_u64..60, 0..15),
        hot_other in 0_u64..600,
        arch_other in 0_u64..600,
        floors in (0_u8..50, 0_u8..50),
        actions in prop::sample::select(vec![1_usize, 2, 5, 64]),
        // Segments the archive cannot delete, by position.
        stuck in prop::collection::vec(0_usize..15, 0..3),
        now in 0_i64..40,
    ) {
        let mut segs: Vec<StoredSegment> = archived.iter().map(|b| (Tier::Archive, *b))
            .chain(on_hot.iter().map(|b| (Tier::Hot, *b)))
            .enumerate()
            .map(|(i, (tier, bytes))| StoredSegment {
                id: SegmentId::new(u64::try_from(i).unwrap()),
                tier,
                bytes,
                ended_at: Timestamp::from_unix_millis(i64::try_from(i).unwrap()),
            })
            .collect();
        let used = |segs: &[StoredSegment], tier| segs.iter().filter(|s| s.tier == tier).map(|s| s.bytes).sum::<u64>();
        prop_assume!(used(&segs, Tier::Hot) + hot_other <= CAP && used(&segs, Tier::Archive) + arch_other <= CAP);
        let mut carried = Carried::default();
        carried.undeletable.extend(stuck.iter().filter(|i| **i < archived.len()).map(|i| SegmentId::new(u64::try_from(*i).unwrap())));
        let (hot_floor, arch_floor) = (CAP * u64::from(floors.0) / 100, CAP * u64::from(floors.1) / 100);
        let (mut quiet, mut full) = (false, false);
        for _ in 0..200 {
            let free = |segs: &[StoredSegment]| (
                CAP - hot_other - used(segs, Tier::Hot),
                CAP - arch_other - used(segs, Tier::Archive),
            );
            let (hot_free, arch_free) = free(&segs);
            let vol = |free_bytes| VolumeSpace { capacity_bytes: CAP, free_bytes };
            let p = plan_carried(&PlanInput {
                hot: vol(hot_free),
                archive: ArchiveState::Available(vol(arch_free)),
                segments: &segs,
                now: Timestamp::from_unix_millis(now),
                policy: Policy {
                    hot_min_free: MinFreePercent::new(floors.0).unwrap(),
                    archive_min_free: MinFreePercent::new(floors.1).unwrap(),
                    hot_max_age: DurationMs::from_millis(20),
                    emergency_reserve_bytes: 0,
                },
                ingested_bytes: 0,
                rolling_budget: None,
                rolling_ceiling: None,
            }, &carried).unwrap();
            full |= p.archive == ArchiveStatus::Full;
            quiet = p.actions.is_empty();
            if quiet {
                break;
            }
            // Below its floor a move may use the room that was made for it since, in any tick.
            let least = arch_floor.min(arch_free.saturating_sub(carried.room_made));
            let mut account = p.archive_account.unwrap();
                        for a in p.actions.iter().take(actions) {
                let at: HashMap<SegmentId, usize> = segs.iter().enumerate().map(|(i, s)| (s.id, i)).collect();
                match a {
                    Action::MoveToArchive(id) => {
                        let s = &mut segs[at[id]];
                        prop_assert_eq!(s.tier, Tier::Hot);
                        s.tier = Tier::Archive;
                        account.moved_in(s.bytes);
                    }
                    Action::Delete(id) => {
                        prop_assert!(!carried.undeletable.contains(id));
                        let s = segs.remove(at[id]);
                        if s.tier == Tier::Archive {
                            let older = segs.iter().find(|o| o.ended_at < s.ended_at && !carried.undeletable.contains(&o.id));
                            prop_assert!(older.is_none(), "{:?} went before {:?}", s, older);
                            account.deleted_for_move(s.bytes);
                        } else {
                            // Only what cannot fit the archive at all.
                            let stuck: u64 = segs.iter().filter(|o| carried.undeletable.contains(&o.id)).map(|o| o.bytes).sum();
                            prop_assert!(CAP - arch_other - stuck < arch_floor + s.bytes);
                        }
                    }
                    _ => unreachable!(),
                }
                let (_, now_free) = free(&segs);
                prop_assert!(
                    now_free >= least,
                    "a move made the archive fuller: {} to {} with a floor of {}", arch_free, now_free, arch_floor
                );
            }
            carried.room_made = account.room_made();
        }
        prop_assert!(quiet, "never comes to rest (full: {})", full);
        let hot_free = CAP - hot_other - used(&segs, Tier::Hot);
        prop_assert!(hot_free >= hot_floor || CAP - hot_other < hot_floor, "main disk {} of {}", hot_free, hot_floor);
    }
}
