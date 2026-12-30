//! Ticket #906, round 3: quarantined files of the main disk that refuse take at most half of the
//! actions, so neither the video nor the good files wait for them, however many they are.

use super::super::fault::count;
use super::refusals::other_files;
use super::*;

fn file_name(n: usize) -> String {
    format!("0000{:02}-{:03}.mp4", n / 60, n % 60)
}

fn refuse(w: &World, files: usize) {
    let files = (0..files).map(|n| (Tier::Hot, file_name(n)));
    w.state.lock().unwrap().pinned_files = files.collect();
}

fn quarantined(w: &World) -> usize {
    Env::quarantined(&w.env.hot).len()
}

fn leave_free(w: &World, free: i64) {
    other_files(w, i64::try_from(w.hot_free()).unwrap() - free);
}

fn no_archive(env: &Env) {
    std::fs::remove_file(env.arch.join(crate::ARCHIVE_MARKER)).unwrap();
}

/// The review's case: files refuse for 200 ticks just above the reserve, then the disk falls below
/// it. The floor is out of reach without the files that refuse.
#[test]
fn good_quarantined_files_free_the_reserve_however_long_others_refused() {
    for (actions, refusing, size) in [(1, 1, 40_960), (3, 6, 8_192), (8, 20, 4_096)] {
        let env = Env::new();
        quarantine(&env.hot, refusing + 9);
        for n in 0..refusing {
            let file = format!("_quarantine/cam-2/2020-01-01/{}", file_name(n));
            std::fs::write(env.hot.join(file), vec![7_u8; size]).unwrap();
        }
        let start = Start {
            hot_cap: 200_000,
            hot_free: 5_500,
            hot_floor: 25,
            arch_free: 50_000,
            actions,
            ..SMALL
        };
        let mut w = World::over_with(env, &start, 0, |mut cfg| {
            cfg.policy.emergency_reserve_bytes = 5_000;
            cfg
        });
        refuse(&w, refusing);
        for t in 0..200 {
            assert_eq!(
                w.tick().quarantine_evicted,
                0,
                "{actions} actions, tick {t}"
            );
        }
        for round in 0..4 {
            leave_free(&w, 4_100);
            // The first of them may still refuse.
            let took = (1..=2).find(|_| {
                w.tick();
                w.hot_free() >= 5_000
            });
            assert!(
                took.is_some(),
                "{actions} actions, round {round}: still low"
            );
            assert_eq!(quarantined(&w), refusing + 8 - round, "{actions} actions");
        }
    }
}

/// The floor needs the file that refused. Below the reserve a good file goes all the same, in the
/// first tick of the retry; exactly at the reserve the one that refused is tried first.
#[test]
fn in_a_retry_below_the_reserve_a_good_file_goes_first() {
    for (free, evicted) in [(4_100, 1), (5_000, 0)] {
        let env = Env::new();
        quarantine(&env.hot, 10);
        let start = Start {
            hot_free: 5_500,
            hot_floor: 45,
            arch_free: 50_000,
            actions: 1,
            ..SMALL
        };
        let mut w = World::over_with(env, &start, 0, |mut cfg| {
            cfg.policy.emergency_reserve_bytes = 5_000;
            cfg
        });
        refuse(&w, 1);
        for _ in 0..16 {
            assert_eq!(w.tick().quarantine_evicted, 0);
        }
        assert_eq!(count(&w.state, Op::Unlink(Tier::Hot)), 1);
        leave_free(&w, free);
        assert_eq!(w.tick().quarantine_evicted, evicted, "{free} free");
        assert_eq!(count(&w.state, Op::Unlink(Tier::Hot)), 2, "{free} free");
    }
}

/// More files refuse than it takes to give up the quarantine, then come good ones. The floor is out
/// of reach without those that refuse, and the plan gives up video.
#[test]
fn good_files_go_instead_of_video_soon_after_the_quarantine_was_given_up() {
    for (actions, refusing) in [(1, 11), (3, 21), (8, 42)] {
        let env = Env::new();
        for n in 0..30 {
            env.add("cam-1", n, SEG, Tier::Hot);
        }
        quarantine(&env.hot, refusing + 2);
        no_archive(&env);
        let refused = 4_096 * u64::try_from(refusing).unwrap();
        let start = Start {
            // The floor of 40 % needs two thirds of the files that refuse.
            hot_cap: (46_692 + refused * 2 / 3) * 10 / 4,
            hot_free: 8_500,
            hot_floor: 40,
            arch_free: 50_000,
            actions,
            ..SMALL
        };
        let mut w = World::over(env, &start, 30);
        refuse(&w, refusing);
        let mut gone = None;
        for t in 1..200 {
            if actions > 1 || t % 2 == 0 {
                w.record(SEG);
            }
            w.tick();
            if gone.is_none() && quarantined(&w) < refusing + 2 {
                gone = Some(t);
            }
        }
        // Given up after 10 ticks (20 with one action). At most two that refuse are left before the
        // good one, and each retry comes to the next.
        assert!(
            gone.is_some_and(|t| t <= 21 + 3 * 17),
            "{actions}: {gone:?}"
        );
        assert_eq!(quarantined(&w), refusing, "{actions} actions");
        assert_eq!(w.lost, 0, "{actions} actions");
    }
}

/// The archive is at its floor, so that a segment costs a deletion and a move, and a folder of the
/// quarantine refuses. What is left of the actions is enough for the video.
#[test]
fn a_folder_that_refuses_costs_no_recording_beside_a_full_archive() {
    for (actions, every) in [(1, 3), (3, 1), (8, 1)] {
        for refusing in [12, 100] {
            let env = Env::new();
            for n in 0..70 {
                let tier = if n < 30 { Tier::Archive } else { Tier::Hot };
                env.add("cam-1", n, SEG, tier);
            }
            quarantine(&env.hot, refusing);
            let start = Start {
                hot_cap: 600_000,
                hot_free: 12_500,
                hot_floor: 2,
                actions,
                ..SMALL
            };
            let mut w = World::over(env, &start, 70);
            w.state.lock().unwrap().pinned = vec![(Tier::Hot, "_quarantine")];
            for t in 0..200 {
                if t % every == 0 {
                    w.record(SEG);
                }
                w.tick();
            }
            assert_eq!(w.lost, 0, "{actions} actions, {refusing} files");
        }
    }
}

/// A folder of the quarantine refuses as a whole: more files than ten ticks have actions.
#[test]
fn quarantined_files_that_refuse_never_stop_the_deletion_of_video() {
    for actions in [1, 3, 8, 64_usize] {
        // The floor is in reach by the video, or it is not.
        for (cap, free) in [(4_000_000, 80_000), (12_000_000, 8_500)] {
            let env = Env::new();
            for n in 0..60 {
                env.add("cam-1", n, SEG, Tier::Hot);
            }
            quarantine(&env.hot, 11 * actions);
            no_archive(&env);
            let start = Start {
                hot_cap: cap,
                hot_free: free,
                hot_floor: 2,
                arch_free: 50_000,
                actions,
                ..SMALL
            };
            let mut w = World::over(env, &start, 60);
            w.state.lock().unwrap().pinned = vec![(Tier::Hot, "_quarantine")];
            let what = format!("{actions} actions, {free} free");
            let (mut idle, mut last, mut both) = (0, 0, false);
            // The rolling buffer keeps what is there in its first tick.
            w.tick();
            for t in 0..60 {
                if actions > 1 || t % 2 == 0 {
                    w.record(SEG);
                }
                let before = count(&w.state, Op::Unlink(Tier::Hot));
                let short = w.hot_free() < free;
                let r = w.tick();
                let tries = count(&w.state, Op::Unlink(Tier::Hot)) - before - r.deleted;
                assert!(
                    usize::try_from(tries).unwrap() <= actions.div_ceil(2),
                    "{what}, tick {t}: {tries} refusals"
                );
                both |= tries > 0 && last > 0;
                last = tries;
                idle = if short && r.deleted == 0 { idle + 1 } else { 0 };
                assert!(idle <= usize::from(actions == 1), "{what}, tick {t}: {r:?}");
            }
            assert_eq!(w.lost, 0, "{what}");
            // Only one action has to rest. Where the floor is in reach every second tick needs nothing.
            assert!(
                !both || actions > 1,
                "{what}: refusals in two ticks in a row"
            );
            assert!(both || actions == 1 || free > 8_500, "{what}: it rested");
        }
    }
}

/// Files that were never tried wait for the retry once the quarantine was given up, but not below
/// the reserve: whether the floor is in reach, or a plan gives up video for the reserve.
#[test]
fn only_below_the_reserve_are_files_tried_after_the_quarantine_was_given_up() {
    for hot_floor in [10, 85] {
        for (free, least, most) in [(4_999, 10, 21), (5_000, 1, 3)] {
            let env = Env::new();
            for n in 0..60 {
                env.add("cam-1", n, SEG, Tier::Hot);
            }
            quarantine(&env.hot, 40);
            no_archive(&env);
            let start = Start {
                hot_cap: 400_000,
                hot_free: 5_000,
                hot_floor,
                arch_free: 50_000,
                actions: 1,
                ..SMALL
            };
            let mut w = World::over_with(env, &start, 60, |mut cfg| {
                cfg.policy.emergency_reserve_bytes = 5_000;
                cfg
            });
            w.state.lock().unwrap().pinned = vec![(Tier::Hot, "_quarantine")];
            let mut tries = 0;
            for t in 0..64 {
                w.record(SEG);
                leave_free(&w, if t < 24 { 4_999 } else { free });
                let before = count(&w.state, Op::Unlink(Tier::Hot));
                let r = w.tick();
                if t >= 24 {
                    tries += count(&w.state, Op::Unlink(Tier::Hot)) - before - r.deleted;
                }
            }
            assert!(
                (least..=most).contains(&tries),
                "{hot_floor} %, {free} free: {tries}"
            );
        }
    }
}

/// The archive takes the video, so no plan gives up any: the files that refused are tried again.
#[test]
fn a_given_up_quarantine_is_repaired_although_no_video_is_given_up() {
    let env = Env::new();
    quarantine(&env.hot, 23);
    let start = Start {
        hot_cap: 200_000,
        hot_free: 8_500,
        hot_floor: 40,
        arch_cap: 2_000_000,
        arch_free: 1_900_000,
        actions: 3,
        ..SMALL
    };
    let mut w = World::over(env, &start, 0);
    refuse(&w, 21);
    for _ in 0..300 {
        w.record(SEG);
        w.tick();
    }
    assert!(quarantined(&w) > 21, "all good ones went");
    refuse(&w, 0);
    for _ in 0..60 {
        w.record(SEG);
        assert_eq!(w.tick().deleted, 0);
    }
    assert!(w.hot_free() >= 80_000, "{}", w.hot_free());
}

/// Without video there is no plan to wait for.
#[test]
fn a_given_up_quarantine_beside_no_video_is_tried_again_at_once() {
    let env = Env::new();
    quarantine(&env.hot, 10);
    let start = Start {
        hot_free: 4_040,
        hot_floor: 45,
        arch_free: 50_000,
        ..SMALL
    };
    let mut w = World::over(env, &start, 0);
    w.state.lock().unwrap().pinned = vec![(Tier::Hot, "_quarantine")];
    let mut last = 0;
    // The tenth try is the one after which it is given up.
    for t in 0..200 {
        let before = count(&w.state, Op::Unlink(Tier::Hot));
        w.tick();
        if count(&w.state, Op::Unlink(Tier::Hot)) > before {
            last = t;
        }
    }
    let tries = count(&w.state, Op::Unlink(Tier::Hot));
    assert_eq!(tries, 12, "one in 17 ticks, the last in tick {last}");
}
