//! Ticket #906, round 5: when no video of the main disk goes there is nothing to protect, and
//! nothing else takes the turn of its retry.

use super::*;

/// Both disks refuse everything until the main disk is full. Then only the main disk is repaired.
#[test]
fn a_repaired_main_disk_gets_free_although_the_archive_still_refuses() {
    for (actions, archived) in [(1, 200), (3, 200), (8, 300), (64, 1_600)] {
        for reserve in [0, 12_000] {
            let env = Env::new();
            for n in 0..archived + 20 {
                let tier = if n < archived {
                    Tier::Archive
                } else {
                    Tier::Hot
                };
                env.add("cam-1", n, 100, tier);
            }
            let start = Start {
                hot_cap: 600_000,
                hot_free: 12_500,
                hot_floor: 2,
                arch_cap: 1_000_000,
                arch_free: 250_000,
                actions,
                ..SMALL
            };
            let mut w = World::over_with(env, &start, archived + 20, |mut cfg| {
                cfg.policy.emergency_reserve_bytes = reserve;
                cfg
            });
            w.state.lock().unwrap().pinned = vec![(Tier::Archive, "cam-1"), (Tier::Hot, "cam-1")];
            for _ in 0..60 {
                w.record(SEG);
                w.tick();
            }
            assert!(w.lost > 0, "the main disk is full");
            w.state.lock().unwrap().pinned.pop();
            let took = (1..=18).find(|_| {
                w.record(SEG);
                w.tick().deleted > 0
            });
            assert!(took.is_some(), "{actions} actions, reserve {reserve}");
        }
    }
}

/// New segments go, so the video of the main disk is no longer refusing. The old ones, repaired,
/// still have their turn before the archive that refuses, and the oldest goes first.
#[test]
fn repaired_old_video_goes_before_the_newest_although_the_archive_refuses() {
    for actions in [1, 3, 8] {
        let env = Env::new();
        for n in 0..260 {
            let tier = if n < 200 { Tier::Archive } else { Tier::Hot };
            env.add("cam-1", n, 100, tier);
        }
        let start = Start {
            hot_cap: 600_000,
            hot_free: 14_500,
            hot_floor: 2,
            arch_cap: 1_000_000,
            arch_free: 250_000,
            actions,
            ..SMALL
        };
        let mut w = World::over(env, &start, 260);
        let old = (200..260).map(|n| {
            let rel = Env::rel("cam-1", n);
            (Tier::Hot, rel.rsplit('/').next().unwrap().to_owned())
        });
        w.state.lock().unwrap().pinned_files = old.collect();
        w.state.lock().unwrap().pinned = vec![(Tier::Archive, "cam-1")];
        let every = if actions == 1 { 3 } else { 1 };
        for t in 0..90 {
            if t % every == 0 {
                w.record(SEG);
            }
            w.tick();
        }
        w.state.lock().unwrap().pinned_files.clear();
        let oldest = w.env.hot_file("cam-1", 200);
        let gone = (1..=20).any(|t| {
            if t % every == 0 {
                w.record(SEG);
            }
            w.tick();
            !oldest.exists()
        });
        assert!(gone, "{actions} actions");
    }
}
