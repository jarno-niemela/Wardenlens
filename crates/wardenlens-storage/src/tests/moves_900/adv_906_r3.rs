//! Ticket #906, round 3 of the adversary: a folder of the quarantine that refuses while the main
//! disk is below its emergency reserve, and a repaired file among refusing ones.

use super::super::fault::count;
use super::refusals::other_files;
use super::*;

fn file_name(n: usize) -> String {
    format!("0000{:02}-{:03}.mp4", n / 60, n % 60)
}

fn hot_tries(w: &World) -> u32 {
    count(&w.state, Op::Unlink(Tier::Hot))
}

/// The archive is at its floor, so a segment costs a deletion and a move. Other files bring the main
/// disk below its reserve, and more quarantined files refuse than ten ticks can try.
#[test]
fn below_the_reserve_a_folder_that_refuses_costs_no_recording() {
    let mut lost = Vec::new();
    // Actions per tick, a tick with new segments every so many ticks, and how many.
    for (actions, every, segments) in [(1, 3, 1), (3, 1, 1), (8, 1, 3), (64, 1, 3)] {
        let env = Env::new();
        for n in 0..70 {
            let tier = if n < 30 { Tier::Archive } else { Tier::Hot };
            env.add("cam-1", n, SEG, tier);
        }
        quarantine(&env.hot, 700);
        let start = Start {
            hot_cap: 3_500_000,
            hot_free: 70_500,
            hot_floor: 2,
            actions,
            ..SMALL
        };
        let mut w = World::over_with(env, &start, 70, |mut cfg| {
            cfg.policy.emergency_reserve_bytes = 70_000;
            cfg
        });
        w.state.lock().unwrap().pinned = vec![(Tier::Hot, "_quarantine")];
        for t in 0..150 {
            if t % every == 0 {
                for _ in 0..segments {
                    w.record(SEG);
                }
            }
            if t == 30 {
                let free = i64::try_from(w.hot_free()).unwrap();
                other_files(&w, free - 20_000);
            }
            w.tick();
        }
        if w.lost > 0 {
            lost.push((actions, every, segments, w.lost, w.hot_free()));
        }
    }
    assert!(lost.is_empty(), "{lost:?}");
}

/// In a retry one file refuses again and the next one, repaired, goes. The first is not tried again
/// when the plan then gives up video in the same tick.
#[test]
fn a_file_that_refused_is_not_tried_again_because_another_one_went() {
    let mut twice = Vec::new();
    for actions in [8, 64] {
        let env = Env::new();
        for n in 0..30 {
            env.add("cam-1", n, SEG, Tier::Hot);
        }
        quarantine(&env.hot, 3);
        std::fs::remove_file(env.arch.join(crate::ARCHIVE_MARKER)).unwrap();
        let start = Start {
            hot_cap: 400_000,
            hot_free: 8_500,
            hot_floor: 2,
            arch_free: 50_000,
            actions,
            ..SMALL
        };
        let mut w = World::over(env, &start, 30);
        w.state.lock().unwrap().pinned = vec![(Tier::Hot, "_quarantine")];
        let mut repaired = false;
        for t in 0..60 {
            let known = hot_tries(&w);
            if t == 12 {
                // Only the last one can go from now on.
                let mut s = w.state.lock().unwrap();
                s.pinned.clear();
                s.pinned_files = (0..2).map(|n| (Tier::Hot, file_name(n))).collect();
                repaired = true;
            }
            let free = i64::try_from(w.hot_free()).unwrap();
            other_files(&w, free - 500);
            let r = w.tick();
            let refusals = hot_tries(&w) - known - r.deleted - r.quarantine_evicted;
            if repaired && refusals > 2 {
                twice.push((actions, t, refusals, r.quarantine_evicted, r.deleted));
            }
        }
        assert_eq!(Env::quarantined(&w.env.hot).len(), 2);
    }
    assert!(twice.is_empty(), "{twice:?}");
}
