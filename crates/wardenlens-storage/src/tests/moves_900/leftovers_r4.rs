//! Ticket #906, round 4: everything that may refuse, on both disks, has one share of the actions,
//! also below the emergency reserve.

use super::super::fault::count;
use super::refusals::{fail_writes, other_files};
use super::*;

fn file_name(n: usize) -> String {
    format!("0000{:02}-{:03}.mp4", n / 60, n % 60)
}

/// A tick, and how many files refused in it.
fn tick(w: &mut World) -> (crate::TickReport, usize) {
    let before = w.state.lock().unwrap().refused;
    let r = w.tick();
    let refused = w.state.lock().unwrap().refused - before;
    (r, refused)
}

fn quarantined(w: &World) -> usize {
    Env::quarantined(&w.env.hot).len()
}

/// The archive is at its floor, so that a segment costs a deletion and a move. The quarantine of the
/// main disk refuses, and with `both` the video of the archive too.
fn full_archive(actions: usize, refusing: usize, free: u64, reserve: u64, both: bool) -> World {
    let env = Env::new();
    for n in 0..70 {
        let tier = if n < 30 { Tier::Archive } else { Tier::Hot };
        env.add("cam-1", n, SEG, tier);
    }
    quarantine(&env.hot, refusing);
    let files = 4_096 * u64::try_from(refusing).unwrap();
    let start = Start {
        hot_cap: 600_000.max(60_000 + files),
        hot_free: free,
        hot_floor: 2,
        actions,
        ..SMALL
    };
    let w = World::over_with(env, &start, 70, |mut cfg| {
        cfg.policy.emergency_reserve_bytes = reserve;
        cfg
    });
    let mut state = w.state.lock().unwrap();
    state.pinned = vec![(Tier::Hot, "_quarantine")];
    if both {
        state.pinned.push((Tier::Archive, "cam-1"));
    }
    drop(state);
    w
}

/// The reserve is as high as the percentage floor: below the floor is always below the reserve.
#[test]
fn a_folder_that_refuses_costs_no_recording_when_the_reserve_is_the_floor() {
    for (actions, every, refusing) in [(1, 3, 100), (3, 1, 100), (8, 1, 200)] {
        let mut w = full_archive(actions, refusing, 12_500, 12_000, false);
        for t in 0..300 {
            if t % every == 0 {
                w.record(SEG);
            }
            w.tick();
        }
        assert_eq!(w.lost, 0, "{actions} actions, {refusing} files");
    }
}

/// Both folders refuse: together they take no more than half, so the video of the main disk goes as
/// soon as the archive is given up.
#[test]
fn a_quarantine_and_an_archive_that_refuse_leave_half_of_the_actions_to_the_video() {
    for (actions, every, refusing) in [
        (1, 3, 100),
        (2, 2, 100),
        (3, 1, 100),
        (8, 1, 200),
        (64, 1, 1_000),
    ] {
        for (free, reserve) in [(12_500, 12_000), (12_500, 0), (12_500, 12_600)] {
            let mut w = full_archive(actions, refusing, free, reserve, true);
            let what = format!("{actions} actions, reserve {reserve}, {free} free");
            let (mut first, mut last) = (None, 0);
            for t in 1..=80 {
                if t % every == 0 {
                    w.record(SEG);
                }
                let (r, refused) = tick(&mut w);
                if r.deleted > 0 {
                    first.get_or_insert(t);
                }
                if first.is_some_and(|first| first < t) {
                    assert!(
                        refused <= actions.div_ceil(2),
                        "{what}, tick {t}: {refused}"
                    );
                    assert!(actions > 1 || refused + last < 2, "{what}, tick {t}");
                }
                last = refused;
            }
            assert!(first.is_some_and(|t| t <= 24), "{what}: {first:?}");
            assert_eq!(w.lost, 0, "{what}");
        }
    }
}

/// Neither a move nor a deletion of video can free the main disk: its good quarantined files do not
/// wait for the retry.
#[test]
fn good_quarantined_files_free_the_reserve_when_no_video_can_go() {
    for actions in [1, 3, 8] {
        let refusing = 11 * actions;
        let env = Env::new();
        for n in 0..5 {
            env.add("cam-1", n, SEG, Tier::Hot);
        }
        quarantine(&env.hot, refusing + 9);
        std::fs::remove_file(env.arch.join(crate::ARCHIVE_MARKER)).unwrap();
        let files = 4_096 * u64::try_from(refusing).unwrap();
        let start = Start {
            // The floor of 40 % needs half of the files that refuse.
            hot_cap: (46_000 + files / 2) * 10 / 4,
            hot_free: 5_500,
            hot_floor: 40,
            arch_free: 50_000,
            actions,
            ..SMALL
        };
        let mut w = World::over_with(env, &start, 5, |mut cfg| {
            cfg.policy.emergency_reserve_bytes = 5_000;
            cfg
        });
        w.state.lock().unwrap().pinned = vec![(Tier::Hot, "cam-1")];
        w.state.lock().unwrap().pinned_files =
            (0..refusing).map(|n| (Tier::Hot, file_name(n))).collect();
        for _ in 0..60 {
            w.tick();
        }
        for round in 0..3 {
            let before = quarantined(&w);
            other_files(&w, i64::try_from(w.hot_free()).unwrap() - 4_100);
            // The first time each of the five segments has to refuse too.
            let ticks = if round == 0 { 12 } else { 2 };
            let took = (1..=ticks).find(|_| {
                w.tick();
                w.hot_free() >= 5_000
            });
            assert!(took.is_some(), "{actions} actions, round {round}");
            assert_eq!(quarantined(&w), before - 1, "{actions} actions");
        }
    }
}

/// Video of the main disk that refused has its retry within the share: what never refused goes in
/// the same tick.
#[test]
fn a_retry_of_refused_video_leaves_half_of_the_actions_to_the_rest() {
    for reserve in [0, 21_000] {
        let env = Env::new();
        for n in 0..90 {
            let camera = if n < 40 { "cam-9" } else { "cam-1" };
            env.add(camera, n, SEG, Tier::Hot);
        }
        let start = Start {
            hot_cap: 400_000,
            hot_free: 24_500,
            hot_floor: 5,
            arch_free: 50_000,
            actions: 8,
            ..SMALL
        };
        let mut w = World::over_with(env, &start, 90, |mut cfg| {
            cfg.policy.emergency_reserve_bytes = reserve;
            cfg
        });
        std::fs::remove_file(w.env.arch.join(crate::ARCHIVE_MARKER)).unwrap();
        w.state.lock().unwrap().pinned = vec![(Tier::Hot, "cam-9")];
        let mut retries = 0;
        for t in 0..120 {
            for _ in 0..3 {
                w.record(SEG);
            }
            let low = w.hot_free() < 20_000;
            let r = w.tick();
            if t > 10 {
                assert!(r.delete_failed <= 4, "tick {t}: {r:?}");
                assert!(!low || r.deleted > 0, "tick {t}: {r:?}");
                retries += r.delete_failed;
            }
        }
        assert!(retries >= 16, "{retries}");
        assert_eq!(w.lost, 0);
    }
}

/// The quarantine of the archive refuses as a whole: half of the actions stay with its video.
#[test]
fn a_quarantine_of_the_archive_that_refuses_leaves_half_of_the_actions_to_its_video() {
    for (actions, every) in [(1, 4), (3, 2), (8, 1)] {
        for reserve in [0, 12_000] {
            let mut w = full_archive(actions, 0, 12_500, reserve, false);
            quarantine(&w.env.arch, 10);
            // The same free space as before.
            let other = w.env.arch.join("other");
            let len = other.metadata().unwrap().len() - 10 * 4_096;
            std::fs::write(&other, vec![0_u8; usize::try_from(len).unwrap()]).unwrap();
            w.state.lock().unwrap().pinned = vec![(Tier::Archive, "_quarantine")];
            let mut last = 0;
            for t in 0..120 {
                if t % every == 0 {
                    w.record(SEG);
                }
                let (_, tries) = tick(&mut w);
                assert!(
                    tries <= actions.div_ceil(2),
                    "{actions} actions, tick {t}: {tries}"
                );
                assert!(actions > 1 || tries + last < 2, "tick {t}");
                last = tries;
            }
            assert_eq!(w.lost, 0, "{actions} actions");
        }
    }
}

/// While writes to the archive fail, a deletion comes before each try to move. In a retry it passes
/// the video that refused once the half of the actions is spent.
#[test]
fn the_deletion_before_a_try_to_move_is_not_held_up_by_a_retry() {
    let env = Env::new();
    for n in 0..100 {
        let camera = if n < 40 { "cam-9" } else { "cam-1" };
        env.add(camera, n, SEG, Tier::Hot);
    }
    let start = Start {
        hot_cap: 400_000,
        hot_free: 20_500,
        hot_floor: 5,
        arch_cap: 400_000,
        arch_free: 300_000,
        actions: 8,
        ..SMALL
    };
    let mut w = World::over(env, &start, 100);
    fail_writes(&w, true);
    w.state.lock().unwrap().pinned = vec![(Tier::Hot, "cam-9")];
    let mut retried = 0;
    for t in 0..80 {
        w.record(SEG);
        let low = w.hot_free() < 20_000;
        let r = w.tick();
        if t > 14 {
            assert!(r.delete_failed <= 4, "tick {t}: {r:?}");
            assert!(!low || r.deleted > 0, "tick {t}: {r:?}");
            retried += r.delete_failed;
        }
    }
    assert!(retried >= 8, "{retried}");
    assert_eq!(w.lost, 0);
}

/// The space of deleted files comes back late, so that every new plan needs as much as the first.
/// The quarantine is listed before the plan and once for it, and only as much goes.
#[test]
fn a_plan_that_goes_on_giving_up_video_takes_the_quarantine_once_a_tick() {
    let env = Env::new();
    for n in 0..30 {
        env.add("cam-1", n, SEG, Tier::Hot);
    }
    quarantine(&env.hot, 20);
    std::fs::remove_file(env.arch.join(crate::ARCHIVE_MARKER)).unwrap();
    let start = Start {
        hot_cap: 400_000,
        hot_free: 5_000,
        hot_floor: 2,
        arch_free: 50_000,
        ..SMALL
    };
    let mut w = World::over_with(env, &start, 30, |mut cfg| {
        cfg.policy.emergency_reserve_bytes = 8_000;
        cfg
    });
    let other = w.env.hot.join("other");
    w.state.lock().unwrap().after_unlink = Some(Box::new(move |_| {
        let len = other.metadata().unwrap().len() + 4_096;
        std::fs::write(&other, vec![0_u8; usize::try_from(len).unwrap()]).unwrap();
    }));
    let lists = count(&w.state, Op::List(Tier::Hot));
    let r = w.tick();
    // Two walks of three folders.
    assert_eq!(count(&w.state, Op::List(Tier::Hot)) - lists, 6, "{r:?}");
    assert!((2..10).contains(&r.quarantine_evicted), "{r:?}");
    assert!(r.deleted > 0, "{r:?}");
}
