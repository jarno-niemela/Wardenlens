//! Ticket #906, round 2: quarantined files of the main disk beside video, its emergency reserve,
//! and whose turn a retry is.

use std::sync::{Arc, Mutex};

use super::super::fault::count;
use super::refusals::{fail_writes, other_files};
use super::*;

fn name_of(n: i64) -> String {
    Env::rel("cam-1", n).rsplit('/').next().unwrap().to_owned()
}

fn pin_quarantined(w: &World, numbers: impl IntoIterator<Item = usize>) {
    let names = numbers.into_iter();
    let names = names.map(|n| (Tier::Hot, format!("000000-{n:03}.mp4")));
    w.state.lock().unwrap().pinned_files = names.collect();
}

fn quarantined(w: &World) -> usize {
    Env::quarantined(&w.env.hot).len()
}

/// Other files take or give back so much that `free` bytes are left on the main disk.
fn leave_free(w: &World, free: i64) {
    other_files(w, i64::try_from(w.hot_free()).unwrap() - free);
}

fn no_archive(env: &Env) {
    std::fs::remove_file(env.arch.join(crate::ARCHIVE_MARKER)).unwrap();
}

/// The security review's case: the video alone would be enough for the floor.
#[test]
fn a_quarantined_file_that_refused_once_goes_in_the_retry_beside_enough_video() {
    for actions in [1, 3, 8, 64] {
        let env = Env::new();
        for n in 0..40 {
            let tier = if n < 20 { Tier::Archive } else { Tier::Hot };
            env.add("cam-1", n, SEG, tier);
        }
        quarantine(&env.hot, 1);
        let start = Start {
            hot_free: 4_040,
            actions,
            ..SMALL
        };
        let mut w = World::over(env, &start, 40);
        pin_quarantined(&w, [0]);
        w.tick();
        assert_eq!(quarantined(&w), 1);
        pin_quarantined(&w, []);
        let mut last = w.gone_since(0);
        for t in 1..40 {
            if t % 3 == 0 {
                w.record(SEG);
            }
            if t == 17 {
                last = w.gone_since(0);
                leave_free(&w, 4_040);
            }
            w.tick();
            if t == 17 {
                assert_eq!(quarantined(&w), 0, "{actions} actions");
                assert_eq!(w.gone_since(0), last, "{actions} actions: video went too");
            }
        }
    }
}

/// The review's case: no archive, and good files that are needed beside the refused one.
#[test]
fn when_the_refused_file_went_the_good_ones_go_before_any_video() {
    let env = Env::new();
    for n in 0..10 {
        env.add("cam-1", n, SEG, Tier::Hot);
    }
    quarantine(&env.hot, 4);
    let big = env.hot.join("_quarantine/cam-2/2020-01-01/000000-000.mp4");
    std::fs::write(big, vec![7_u8; 3 * 4_096]).unwrap();
    no_archive(&env);
    let start = Start {
        hot_free: 17_600,
        hot_floor: 40,
        arch_free: 50_000,
        ..SMALL
    };
    let mut w = World::over(env, &start, 10);
    pin_quarantined(&w, [0]);
    for _ in 0..16 {
        let r = w.tick();
        assert_eq!((r.quarantine_evicted, r.deleted), (0, 0), "{r:?}");
    }
    pin_quarantined(&w, []);
    w.record(SEG);
    let r = w.tick();
    assert_eq!((r.quarantine_evicted, r.deleted), (4, 0), "{r:?}");
}

#[test]
fn a_plan_that_gives_up_video_for_the_reserve_takes_the_next_quarantined_file_when_one_refuses() {
    // No archive, and other files keep the main disk below its floor for ever.
    for actions in [3, 8, 64] {
        let env = Env::new();
        for n in 0..20 {
            env.add("cam-1", n, SEG, Tier::Hot);
        }
        quarantine(&env.hot, 3);
        no_archive(&env);
        let start = Start {
            hot_free: 3_000,
            hot_floor: 60,
            arch_free: 50_000,
            actions,
            ..SMALL
        };
        let mut w = World::over_with(env, &start, 20, reserve_of_5000);
        pin_quarantined(&w, [0]);
        let r = w.tick();
        assert_eq!(
            (r.quarantine_evicted, r.deleted),
            (1, 0),
            "{actions}: {r:?}"
        );
    }
}

fn reserve_of_5000(mut cfg: crate::StorageConfig) -> crate::StorageConfig {
    cfg.policy.emergency_reserve_bytes = 5_000;
    cfg
}

/// Ten quarantined files and no video; all are needed for the floor of 45 %, and the reserve is
/// 5,000 bytes.
fn reserve_world(free: u64, actions: usize) -> World {
    let env = Env::new();
    quarantine(&env.hot, 10);
    let start = Start {
        hot_free: free,
        hot_floor: 45,
        arch_free: 50_000,
        actions,
        ..SMALL
    };
    World::over_with(env, &start, 0, reserve_of_5000)
}

#[test]
fn one_file_that_refuses_does_not_keep_the_main_disk_below_its_reserve() {
    for actions in [1, 3, 8, 64] {
        // The one that refuses is as large as the other nine and one more.
        let env = Env::new();
        quarantine(&env.hot, 10);
        let big = "_quarantine/cam-2/2020-01-01/000000-000.mp4";
        std::fs::write(env.hot.join(big), vec![7_u8; 40_960]).unwrap();
        let start = Start {
            hot_free: 4_100,
            hot_floor: 55,
            arch_free: 50_000,
            actions,
            ..SMALL
        };
        let mut w = World::over_with(env, &start, 0, reserve_of_5000);
        pin_quarantined(&w, [0]);
        let mut left = 10;
        for round in 0..6 {
            // The refusal takes the first tick at one action, and so does a retry.
            for _ in 0..2 {
                w.tick();
            }
            left -= 1;
            let what = format!("{actions} actions, round {round}");
            assert_eq!(quarantined(&w), left, "{what}");
            assert!(w.hot_free() >= 5_000, "{what}");
            // Above the reserve no more goes for a floor out of reach.
            for _ in 0..3 {
                assert_eq!(w.tick().quarantine_evicted, 0, "{what}");
            }
            leave_free(&w, 4_100);
        }
    }
}

#[test]
fn exactly_at_its_reserve_the_main_disk_keeps_its_quarantine() {
    for (free, gone) in [(4_999, 1), (5_000, 0)] {
        let mut w = reserve_world(free, 64);
        pin_quarantined(&w, [0]);
        for _ in 0..5 {
            w.tick();
        }
        assert_eq!(quarantined(&w), 10 - gone, "{free} free");
    }
}

#[test]
fn for_a_floor_that_is_out_of_reach_anyway_no_quarantined_file_goes() {
    // As before #906: no refusal is the cause here.
    let mut w = reserve_world(4_100, 64);
    pin_quarantined(&w, [0]);
    leave_free(&w, 3_000);
    for _ in 0..40 {
        assert_eq!(w.tick().quarantine_evicted, 0);
    }
    assert_eq!(count(&w.state, Op::Unlink(Tier::Hot)), 0);
}

#[test]
fn of_two_refused_files_only_the_one_that_the_floor_needs_goes() {
    let env = Env::new();
    quarantine(&env.hot, 2);
    let start = Start {
        hot_free: 10_000 - 8_192,
        hot_floor: 10,
        arch_free: 50_000,
        ..SMALL
    };
    let mut w = World::over(env, &start, 0);
    for n in [0, 1] {
        // Each is needed until its refusal; then the other one is not tried for nothing.
        pin_quarantined(&w, [0, 1]);
        w.tick();
        assert_eq!(count(&w.state, Op::Unlink(Tier::Hot)), n + 1);
        leave_free(&w, 10_000 - 4_096);
    }
    pin_quarantined(&w, []);
    for _ in 0..14 {
        assert_eq!(w.tick().quarantine_evicted, 0);
    }
    let mut evicted = 0;
    for _ in 0..3 {
        evicted += w.tick().quarantine_evicted;
    }
    assert_eq!((evicted, w.hot_free()), (1, 10_000));
}

#[test]
fn in_a_retry_a_file_that_never_refused_goes_first_when_one_is_enough() {
    let env = Env::new();
    for n in 0..20 {
        env.add("cam-1", n, SEG, Tier::Hot);
    }
    quarantine(&env.hot, 1);
    let start = Start {
        hot_free: 4_040,
        arch_free: 50_000,
        ..SMALL
    };
    let mut w = World::over(env, &start, 20);
    pin_quarantined(&w, [0]);
    for _ in 0..16 {
        w.tick();
    }
    pin_quarantined(&w, []);
    let folder = w.env.hot.join("_quarantine/cam-2/2020-01-01");
    let [old, new] = ["000000-000.mp4", "000000-001.mp4"].map(|n| folder.join(n));
    std::fs::write(&new, vec![7_u8; 4_096]).unwrap();
    leave_free(&w, 4_040);
    assert_eq!(w.tick().quarantine_evicted, 1);
    assert!(old.exists() && !new.exists());
}

#[test]
fn a_file_that_just_reaches_the_headroom_is_enough() {
    let env = Env::new();
    quarantine(&env.hot, 2);
    let start = Start {
        hot_free: 11_000 - 4_096,
        hot_floor: 10,
        arch_free: 50_000,
        ..SMALL
    };
    let mut w = World::over(env, &start, 0);
    assert_eq!(w.tick().quarantine_evicted, 1);
}

#[test]
fn a_refusal_and_the_deletion_for_the_reserve_fit_in_one_tick() {
    let mut w = reserve_world(4_100, 2);
    pin_quarantined(&w, [0]);
    assert_eq!(w.tick().quarantine_evicted, 1);
    assert!(w.hot_free() >= 5_000);
}

#[test]
fn no_more_quarantined_files_go_when_another_program_gave_back_the_space() {
    // Two are missing for the floor; with the first one, other files go.
    let env = Env::new();
    quarantine(&env.hot, 5);
    let start = Start {
        hot_free: 4_000,
        hot_floor: 10,
        arch_free: 50_000,
        ..SMALL
    };
    let mut w = World::over(env, &start, 0);
    let other = w.env.hot.join("other");
    w.state.lock().unwrap().after_unlink = Some(Box::new(move |_| {
        let len = std::fs::metadata(&other).unwrap().len();
        let file = std::fs::OpenOptions::new().write(true).open(&other);
        file.unwrap().set_len(len - 5_000).unwrap();
    }));
    assert_eq!(w.tick().quarantine_evicted, 1);
}

type Heard = Arc<Mutex<Vec<(Tier, usize)>>>;

fn listen(w: &mut World) -> Heard {
    let told = Told(Arc::default());
    let heard = Arc::clone(&told.0);
    w.lp.set_observer(Box::new(told));
    heard
}

#[test]
fn one_warning_a_tick_tells_how_many_quarantined_files_went() {
    // Four of ten refuse, and six are more than enough.
    let env = Env::new();
    quarantine(&env.hot, 10);
    let start = Start {
        hot_free: 4_040,
        hot_floor: 20,
        arch_free: 50_000,
        ..SMALL
    };
    let mut w = World::over(env, &start, 0);
    let heard = listen(&mut w);
    pin_quarantined(&w, [0, 2, 3, 5]);
    let r = w.tick();
    assert_eq!(r.quarantine_evicted, 5, "{r:?}");
    assert_eq!(*heard.lock().unwrap(), [(Tier::Hot, 5)]);
    // Both ways in which a tick deletes them: for the floor, and in place of video.
    w.tick();
    assert_eq!(heard.lock().unwrap().len(), 1);
}

#[test]
fn nothing_is_told_of_quarantined_files_that_all_refuse() {
    for tier in [Tier::Hot, Tier::Archive] {
        let env = Env::new();
        let on_hot = tier == Tier::Hot;
        quarantine(if on_hot { &env.hot } else { &env.arch }, 4);
        let start = Start {
            hot_free: if on_hot { 4_040 } else { 50_000 },
            arch_free: if on_hot { 50_000 } else { 20_000 },
            hot_floor: 10,
            ..SMALL
        };
        let mut w = World::over(env, &start, 0);
        let heard = listen(&mut w);
        w.state.lock().unwrap().pinned = vec![(tier, "_quarantine")];
        for _ in 0..20 {
            w.tick();
        }
        assert!(count(&w.state, Op::Unlink(tier)) > 1, "{tier:?}: no try");
        assert_eq!(*heard.lock().unwrap(), [], "{tier:?}");
    }
}

fn mode(w: &World, n: i64, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let file = w.env.hot_file("cam-1", n);
    std::fs::set_permissions(file, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// Segment 10 cannot be read twice, then it can, and in the retry the archive refuses the write.
#[test]
fn a_write_that_fails_in_the_retry_of_a_move_costs_the_oldest_bytes_at_most() {
    for (arch_free, most) in [(60_000, 0), (25_000, 1)] {
        for actions in [1, 3, 8, 64] {
            let gone = [false, true].map(|fault| {
                let env = Env::new();
                for n in 0..50 {
                    let tier = if n < 10 { Tier::Archive } else { Tier::Hot };
                    env.add("cam-1", n, SEG, tier);
                }
                let start = Start {
                    arch_free,
                    actions,
                    ..SMALL
                };
                let mut w = World::over(env, &start, 50);
                mode(&w, 10, 0);
                let mut failed = 0;
                for t in 0..60 {
                    if t == 12 {
                        mode(&w, 10, 0o600);
                    }
                    if t % 4 == 0 {
                        w.record(SEG);
                    }
                    if fault && t > 12 && failed == 0 {
                        fail_writes(&w, false);
                    }
                    failed += w.tick().archive_failures;
                }
                assert_eq!(w.lost, 0);
                assert_eq!(failed > 0, fault);
                if most == 0 {
                    assert!(w.env.find("cam-1", 10).is_some(), "{actions} actions");
                }
                w.gone_since(0)
            });
            assert!(gone[1] <= gone[0] + most, "{actions} actions: {gone:?}");
        }
    }
}

/// `size` more is taken by other files on the disk of `tier`.
fn grow(w: &World, tier: Tier, size: i64) {
    let disk = if tier == Tier::Hot {
        &w.env.hot
    } else {
        &w.env.arch
    };
    let path = disk.join("other");
    let len = std::fs::metadata(&path).unwrap().len();
    let file = std::fs::OpenOptions::new().write(true).open(&path);
    file.unwrap()
        .set_len(len.checked_add_signed(size).unwrap())
        .unwrap();
}

/// A disk of 1 MB with a floor of 2 %, just above it, and 400 segments; the other disk is roomy or
/// not there.
fn long_world(tier: Tier, actions: usize) -> World {
    let env = Env::new();
    for n in 0..400 {
        env.add("cam-1", n, SEG, tier);
    }
    let (low, high) = ((1_000_000, 20_900, 2), (1_000_000, 500_000, 0));
    let (hot, arch) = if tier == Tier::Hot {
        no_archive(&env);
        (low, high)
    } else {
        (high, low)
    };
    let start = Start {
        hot_cap: hot.0,
        hot_free: hot.1,
        hot_floor: hot.2,
        arch_cap: arch.0,
        arch_free: arch.1,
        arch_floor: arch.2,
        actions,
        ..SMALL
    };
    World::over(env, &start, 400)
}

/// One segment in eight refuses for ever, and the disk comes to a new one every 16 ticks. The
/// oldest, which refused often, is repaired.
#[test]
fn repaired_video_goes_from_both_disks_although_more_video_goes_on_refusing() {
    let mut held = Vec::new();
    for tier in [Tier::Hot, Tier::Archive] {
        for actions in [1, 3, 8, 64] {
            let mut w = long_world(tier, actions);
            let refuse = |from: i64| {
                let bad = (0..400).filter(|n| (from..4).contains(n) || (*n > 3 && n % 8 == 0));
                bad.map(|n| (tier, name_of(n))).collect()
            };
            w.state.lock().unwrap().pinned_files = refuse(0);
            let mut done = None;
            for t in 0..600 {
                if t == 150 {
                    w.state.lock().unwrap().pinned_files = refuse(1);
                }
                if t % 2 == 0 {
                    grow(&w, tier, 1_000);
                }
                w.tick();
                if done.is_none() && w.env.find("cam-1", 0).is_none() {
                    done = Some(t);
                }
            }
            if done.is_none_or(|t| t > 450) {
                held.push((tier, actions, done));
            }
        }
    }
    assert!(held.is_empty(), "held back: {held:?}");
}

/// The same for quarantined files, beside video that is enough: every tenth tick a new one comes
/// that refuses for ever, and between them one that goes.
#[test]
fn a_repaired_quarantined_file_goes_although_new_ones_go_on_refusing() {
    for tier in [Tier::Hot, Tier::Archive] {
        let mut w = long_world(tier, 1);
        let root = if tier == Tier::Hot {
            w.env.hot.clone()
        } else {
            w.env.arch.clone()
        };
        let name = |n: usize| format!("{:02}{:02}00-000.mp4", n / 60, n % 60);
        let path = |n: usize| root.join("_quarantine/cam-2/2020-01-01").join(name(n));
        std::fs::create_dir_all(path(0).parent().unwrap()).unwrap();
        for t in 0..500_usize {
            if t % 10 == 0 {
                std::fs::write(path(t / 10), [7_u8; 1]).unwrap();
                let from = usize::from(t >= 150);
                let bad = (from..=t / 10).map(|n| (tier, name(n)));
                w.state.lock().unwrap().pinned_files = bad.collect();
            }
            if t % 10 == 5 {
                std::fs::write(path(t / 10 + 100), [7_u8; 1]).unwrap();
            }
            // Always 500 bytes below the floor.
            let free = if tier == Tier::Hot {
                w.hot_free()
            } else {
                w.arch_free()
            };
            grow(&w, tier, i64::try_from(free).unwrap() - 19_500);
            w.tick();
        }
        assert!(!path(0).exists(), "{tier:?}: held back");
        assert!(path(1).exists());
    }
}
