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

fn quarantine_name(n: usize) -> String {
    format!("0000{:02}-{:03}.mp4", n / 60, n % 60)
}

/// One deletion on the main disk refused while the archive was away. Now everything moves: that is
/// video that goes, and a folder of the quarantine that refuses costs no recording beside it.
#[test]
fn a_refusal_of_long_ago_says_nothing_about_video_that_moves() {
    let env = Env::new();
    for n in 0..70 {
        let tier = if n < 30 { Tier::Archive } else { Tier::Hot };
        env.add("cam-1", n, SEG, tier);
    }
    quarantine(&env.hot, 300);
    let marker = env.arch.join(crate::ARCHIVE_MARKER);
    let content = std::fs::read(&marker).unwrap();
    std::fs::remove_file(&marker).unwrap();
    let start = Start {
        hot_cap: 1_300_000,
        hot_free: 26_500,
        hot_floor: 2,
        actions: 3,
        ..SMALL
    };
    let mut w = World::over(env, &start, 70);
    // Every file of the main disk refuses for a time.
    w.state.lock().unwrap().pinned = vec![(Tier::Hot, "_quarantine"), (Tier::Hot, "cam-1")];
    for _ in 0..4 {
        w.record(SEG);
        w.tick();
    }
    w.state.lock().unwrap().pinned.pop();
    std::fs::write(&marker, content).unwrap();
    for _ in 0..200 {
        w.record(SEG);
        w.tick();
    }
    assert_eq!(w.lost, 0);
}

/// The archive takes every segment, but none leaves the main disk: the quarantine is not given up.
#[test]
fn video_that_moves_and_stays_all_the_same_is_video_that_refuses() {
    for actions in [3, 8] {
        let refusing = 14 * actions;
        let env = Env::new();
        for n in 0..60 {
            env.add("cam-1", n, SEG, Tier::Hot);
        }
        quarantine(&env.hot, refusing + 60);
        let start = Start {
            hot_cap: 900_000 + 4_096 * u64::try_from(refusing).unwrap(),
            hot_free: 50_000,
            hot_floor: 6,
            arch_cap: 4_000_000,
            arch_free: 3_900_000,
            actions,
            ..SMALL
        };
        let mut w = World::over(env, &start, 60);
        let mut state = w.state.lock().unwrap();
        state.pinned = vec![(Tier::Hot, "cam-1")];
        let files = (0..refusing).map(|n| (Tier::Hot, quarantine_name(n)));
        state.pinned_files = files.collect();
        drop(state);
        for _ in 0..200 {
            w.record(SEG);
            w.tick();
        }
        assert_eq!(w.lost, 0, "{actions} actions");
    }
}

/// The retry of the main disk's video worked and left nothing marked. From then on the archive that
/// was given up is probed again, also while the main disk needs space in every tick.
#[test]
fn an_archive_is_used_again_after_the_retry_of_the_main_disk_worked() {
    for actions in [3, 8] {
        let env = Env::new();
        for n in 0..60 {
            let tier = if n < 30 { Tier::Archive } else { Tier::Hot };
            env.add("cam-1", n, SEG, tier);
        }
        let start = Start {
            hot_cap: 600_000,
            hot_free: 12_500,
            hot_floor: 2,
            actions,
            ..SMALL
        };
        let mut w = World::over(env, &start, 60);
        w.state.lock().unwrap().pinned = vec![(Tier::Archive, "cam-1"), (Tier::Hot, "cam-1")];
        for _ in 0..60 {
            w.record(SEG);
            w.tick();
        }
        w.state.lock().unwrap().pinned.pop();
        for _ in 0..40 {
            w.record(SEG);
            w.tick();
        }
        w.state.lock().unwrap().pinned.clear();
        let moved = (0..40).any(|_| {
            w.record(SEG);
            w.tick().moved > 0
        });
        assert!(moved, "{actions} actions");
    }
}

/// All video of the main disk refused and is repaired, but a large folder of its quarantine goes on
/// refusing. The retry of the video does not wait for the end of the folder.
#[test]
fn a_repaired_main_disk_gets_free_although_its_quarantine_still_refuses() {
    for (actions, refusing) in [(1, 60), (3, 240), (8, 760)] {
        let env = Env::new();
        for n in 0..20 {
            env.add("cam-1", n, SEG, Tier::Hot);
        }
        quarantine(&env.hot, refusing);
        std::fs::remove_file(env.arch.join(crate::ARCHIVE_MARKER)).unwrap();
        let start = Start {
            hot_cap: 4_000_000,
            hot_free: 10_500,
            hot_floor: 2,
            arch_free: 50_000,
            actions,
            ..SMALL
        };
        let mut w = World::over_with(env, &start, 20, |mut cfg| {
            cfg.policy.emergency_reserve_bytes = 80_000;
            cfg
        });
        w.state.lock().unwrap().pinned = vec![(Tier::Hot, "_quarantine"), (Tier::Hot, "cam-1")];
        let mut before = 0;
        for t in 0..85 {
            if t == 75 {
                before = w.state.lock().unwrap().refused;
            }
            w.record(SEG);
            w.tick();
        }
        assert!(w.lost > 0, "the main disk is full");
        let refused = w.state.lock().unwrap().refused - before;
        assert!(refused >= 5 * actions, "the quarantine is still tried");
        w.state.lock().unwrap().pinned.pop();
        let took = (1..=18).find(|_| {
            w.record(SEG);
            w.tick().deleted > 0
        });
        assert!(took.is_some(), "{actions} actions");
    }
}

/// One segment of the main disk goes on refusing. That does not keep a given-up archive, repaired by
/// now, from being used again.
#[test]
fn an_archive_is_used_again_although_a_segment_of_the_main_disk_refuses() {
    for actions in [3, 8] {
        let env = Env::new();
        for n in 0..60 {
            let tier = if n < 30 { Tier::Archive } else { Tier::Hot };
            let camera = if n == 30 { "cam-9" } else { "cam-1" };
            env.add(camera, n, SEG, tier);
        }
        let start = Start {
            hot_cap: 600_000,
            hot_free: 12_500,
            hot_floor: 2,
            actions,
            ..SMALL
        };
        let mut w = World::over(env, &start, 60);
        w.state.lock().unwrap().pinned = vec![(Tier::Hot, "cam-9"), (Tier::Archive, "cam-1")];
        for _ in 0..60 {
            w.record(SEG);
            w.tick();
        }
        w.state.lock().unwrap().pinned.pop();
        let moved = (0..40).any(|_| {
            w.record(SEG);
            w.tick().moved > 0
        });
        assert!(moved, "{actions} actions");
        assert_eq!(w.lost, 0, "{actions} actions");
    }
}
