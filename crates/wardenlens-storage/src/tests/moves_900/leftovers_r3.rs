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
            let took = (1..=17).find(|_| {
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

/// In a due retry below the reserve the good file goes in that very tick, whatever refuses.
#[test]
fn in_a_retry_below_the_reserve_a_good_file_goes_first() {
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
    leave_free(&w, 4_100);
    assert_eq!(w.tick().quarantine_evicted, 1);
    // Above it, the one that refused goes first again.
    leave_free(&w, 8_192);
    assert_eq!(w.tick().quarantine_evicted, 0);
    assert_eq!(count(&w.state, Op::Unlink(Tier::Hot)), 3);
}

/// More files than ten ticks can try refuse before a good one, and the plan gives up video.
#[test]
fn a_good_file_behind_many_that_refuse_goes_while_video_is_given_up() {
    for (actions, refusing) in [(1, 12), (3, 33), (8, 90)] {
        let env = Env::new();
        for n in 0..30 {
            env.add("cam-1", n, SEG, Tier::Hot);
        }
        quarantine(&env.hot, refusing + 1);
        no_archive(&env);
        let start = Start {
            hot_cap: 2_000_000,
            hot_free: 8_500,
            hot_floor: 60,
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
            if gone.is_none() && quarantined(&w) == refusing {
                gone = Some(t);
            }
        }
        // Half of the actions try files, each once; a retry can take one more tick in 17.
        let tries =
            2 * (refusing + 1).div_ceil(actions.div_ceil(2) * if actions > 1 { 2 } else { 1 });
        let most = tries + tries / 8 + 2;
        assert!(
            gone.is_some_and(|t| t <= most),
            "{actions} actions: {gone:?} of {most}"
        );
        assert_eq!(w.lost, 0, "{actions} actions");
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
            let mut idle = 0;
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
                idle = if short && r.deleted == 0 { idle + 1 } else { 0 };
                assert!(idle <= usize::from(actions == 1), "{what}, tick {t}: {r:?}");
            }
            assert_eq!(w.lost, 0, "{what}");
        }
    }
}
