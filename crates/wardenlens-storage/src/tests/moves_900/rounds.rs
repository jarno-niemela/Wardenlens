//! Ticket #900, round 3: what is known of refusing files, and what it may cost.

use super::refusals::{ARCHIVE_FLOOR, fail_writes, other_files, unreadable};
use super::*;

/// 30 segments in an archive with 1 % free and a floor of 25 %, those of `stuck` refuse.
fn below_floor(stuck: std::ops::Range<i64>, actions: usize) -> World {
    let env = Env::new();
    for n in 0..30 {
        let cam = if stuck.contains(&n) { "cam-9" } else { "cam-1" };
        env.add(cam, n, SEG, Tier::Archive);
    }
    let start = Start {
        hot_free: 50_000,
        arch_free: 1_000,
        actions,
        ..SMALL
    };
    let w = World::over(env, &start, 30);
    w.state.lock().unwrap().pinned = vec![(Tier::Archive, "cam-9")];
    w
}

#[test]
fn the_archive_deletes_nothing_for_a_floor_that_refusals_put_out_of_reach() {
    for actions in [1, 3, 8, 64] {
        // The oldest seven refuse: nothing else goes, retries included.
        let mut w = below_floor(0..7, actions);
        let mut failed = 0;
        for t in 0..40 {
            let r = w.tick();
            assert_eq!(r.deleted, 0, "{actions} actions, tick {t}: {r:?}");
            failed += r.delete_failed;
        }
        assert!(failed > 7, "{actions} actions: no retry");
        // Five good ones are older than the first that refuses: only they go.
        let mut w = below_floor(5..12, actions);
        for _ in 0..40 {
            w.tick();
        }
        let left = w.env.rows_of("cam-1").len();
        assert_eq!(left, 18, "{actions} actions");
    }
}

#[test]
fn a_floor_that_only_just_stays_in_reach_is_the_goal() {
    // Six refuse: the other 24 give the floor and no headroom.
    for actions in [1, 8, 64] {
        let mut w = below_floor(0..6, actions);
        for _ in 0..80 {
            w.tick();
        }
        assert_eq!(w.arch_free(), 25_000, "{actions} actions");
    }
    // The refusals of this very tick put the headroom out of reach, not the floor.
    let mut w = below_floor(0..6, 64);
    w.tick();
    assert_eq!(w.arch_free(), 25_000);
}

#[test]
fn a_floor_out_of_reach_does_not_keep_the_main_disk_from_getting_free() {
    for actions in [1, 3, 8, 64] {
        let env = Env::new();
        for n in 0..30 {
            let cam = if n < 7 { "cam-9" } else { "cam-1" };
            env.add(cam, n, SEG, Tier::Archive);
        }
        for n in 30..60 {
            env.add("cam-1", n, SEG, Tier::Hot);
        }
        let start = Start {
            hot_free: 6_000,
            arch_free: 1_000,
            actions,
            ..SMALL
        };
        let mut w = World::over(env, &start, 60);
        w.state.lock().unwrap().pinned = vec![(Tier::Archive, "cam-9")];
        for t in 0..120 {
            if t % 3 == 0 {
                w.record(SEG);
            }
            w.tick();
        }
        assert_eq!(w.lost, 0, "{actions} actions");
        assert!(w.hot_free() >= 4_000, "{actions}: {}", w.hot_free());
    }
}

/// The archive has 100 quarantined files and video, and is below its floor by more than those hold.
fn stuck_quarantine(actions: usize) -> World {
    let env = Env::new();
    quarantine(&env.arch, 100);
    let start = Start {
        hot_free: 50_000,
        arch_cap: 1_000_000,
        arch_free: 10_000,
        arch_floor: 45,
        actions,
        ..SMALL
    };
    for n in 0..5 {
        env.add("cam-1", n, 60 * SEG, Tier::Archive);
    }
    let w = World::over(env, &start, 5);
    w.state.lock().unwrap().pinned = vec![(Tier::Archive, "_quarantine")];
    w
}

#[test]
fn a_frozen_quarantine_goes_once_the_archive_is_mounted_again() {
    let mut w = stuck_quarantine(2);
    // Only the quarantined files are there to be deleted.
    w.state
        .lock()
        .unwrap()
        .pinned
        .push((Tier::Archive, "cam-1"));
    let marker = w.env.arch.join(crate::ARCHIVE_MARKER);
    let mut evicted = 0;
    for _ in 0..14 {
        evicted += w.tick().quarantine_evicted;
    }
    assert_eq!(evicted, 0);
    std::fs::remove_file(&marker).unwrap();
    w.tick();
    w.state.lock().unwrap().pinned.clear();
    std::fs::write(&marker, b"").unwrap();
    let mut first = None;
    for t in 0..80 {
        let r = w.tick();
        if r.quarantine_evicted > 0 {
            first.get_or_insert(t);
        }
        evicted += r.quarantine_evicted;
    }
    assert_eq!((evicted, first), (100, Some(0)));
}

#[test]
fn a_flapping_archive_with_a_frozen_quarantine_does_not_take_every_action() {
    let env = Env::new();
    quarantine(&env.arch, 30);
    for n in 0..30 {
        env.add("cam-1", n, SEG, Tier::Hot);
    }
    let start = Start {
        hot_free: 6_000,
        arch_cap: 400_000,
        arch_free: 100_000,
        actions: 1,
        ..SMALL
    };
    let mut w = World::over(env, &start, 30);
    w.state.lock().unwrap().pinned = vec![(Tier::Archive, "_quarantine")];
    for t in 0..160 {
        if t % 6 == 0 {
            w.record(SEG);
        }
        // There at the start of the tick, away after its only action.
        let mut script = w.env.usage.arch_script.lock().unwrap();
        script.clear();
        script.extend([true, false]);
        drop(script);
        w.tick();
    }
    assert_eq!(w.lost, 0);
}

#[test]
fn a_refusing_file_of_the_main_disk_keeps_its_mark_when_the_archive_flaps() {
    let env = Env::new();
    env.add("cam-9", 0, SEG, Tier::Hot);
    for n in 1..30 {
        env.add("cam-1", n, SEG, Tier::Hot);
    }
    let start = Start {
        hot_free: 6_000,
        arch_free: 20_000,
        actions: 1,
        ..SMALL
    };
    let mut w = World::over(env, &start, 30);
    w.state.lock().unwrap().pinned = vec![(Tier::Hot, "cam-9")];
    let marker = w.env.arch.join(crate::ARCHIVE_MARKER);
    let (mut deleted, mut failed) = (0, 0);
    for t in 0..80 {
        if t % 4 == 0 {
            w.record(SEG);
        }
        if t % 2 == 0 {
            std::fs::remove_file(&marker).unwrap();
        } else {
            std::fs::write(&marker, b"").unwrap();
        }
        let r = w.tick();
        deleted += r.deleted;
        failed += r.delete_failed;
    }
    assert_eq!(w.lost, 0);
    assert!(deleted >= 14 && failed <= 6, "{deleted} {failed}");
}

#[test]
fn refusing_files_of_the_main_disk_are_passed_in_one_plan_while_writes_fail() {
    let env = Env::new();
    for n in 0..83 {
        env.add("cam-9", n, SEG, Tier::Hot);
    }
    for n in 83..120 {
        env.add("cam-1", n, SEG, Tier::Hot);
    }
    let start = Start {
        hot_free: 3_000,
        arch_free: 300_000,
        actions: 70,
        ..ARCHIVE_FLOOR
    };
    let mut w = World::over(env, &start, 120);
    fail_writes(&w, true);
    // Three failed tries, 19 deletions, and the pass of a returned archive.
    assert!(!w.tick().archive.is_available());
    w.tick();
    let gone = w.gone_since(83);
    other_files(&w, i64::try_from(w.hot_free()).unwrap() - 3_000);
    w.state.lock().unwrap().pinned = vec![(Tier::Hot, "cam-9")];
    w.env.index.faults.lock().unwrap().loads = 0;
    let r = w.tick();
    let loads = w.env.index.faults.lock().unwrap().loads;
    assert_eq!(r.delete_failed, 64, "{r:?}");
    assert!(loads <= 5, "{loads} loads, {r:?}");
    assert!(w.gone_since(83) > gone, "the first that can go: {r:?}");
    // And then a try, and one more deletion before each of the next two; no action is wasted.
    assert_eq!(
        (r.deleted, r.archive_failures, r.skipped),
        (3, 3, 0),
        "{r:?}"
    );
}

#[test]
fn what_was_deleted_before_a_try_is_not_moved_in_the_same_plan() {
    let mut w = World::new(&Start {
        hot_free: 3_000,
        actions: 64,
        ..ARCHIVE_FLOOR
    });
    fail_writes(&w, true);
    assert!(!w.tick().archive.is_available());
    w.tick();
    // One more write fails, the oldest refuses to go, and then writes work.
    fail_writes(&w, false);
    other_files(&w, i64::try_from(w.hot_free()).unwrap() - 3_000);
    let oldest = (70..130).find(|n| on_hot(&w, *n)).unwrap();
    let name = Env::rel("cam-1", oldest);
    let name = name.rsplit('/').next().unwrap().to_owned();
    w.state.lock().unwrap().pinned_files = [(Tier::Hot, name)].into();
    let r = w.tick();
    assert_eq!(
        (r.archive_failures, r.delete_failed, r.skipped),
        (1, 1, 0),
        "{r:?}"
    );
    assert!(r.moved > 0, "{r:?}");
}

#[test]
fn a_deletion_that_is_owed_before_a_try_stays_owed_when_the_actions_run_out() {
    let mut w = World::new(&Start {
        hot_free: 3_000,
        actions: 1,
        ..ARCHIVE_FLOOR
    });
    fail_writes(&w, true);
    // The third failure closes the archive; it comes back with a deletion owed.
    let mut refused = false;
    for _ in 0..40 {
        let oldest = (70..130).find(|n| on_hot(&w, *n)).unwrap();
        let name = Env::rel("cam-1", oldest);
        let name = name.rsplit('/').next().unwrap().to_owned();
        w.state.lock().unwrap().pinned_files = [(Tier::Hot, name)].into();
        let r = w.tick();
        assert!(
            !refused || r.archive_failures == 0,
            "a try without one: {r:?}"
        );
        refused = r.delete_failed > 0;
        w.state.lock().unwrap().pinned_files.clear();
    }
}

/// An archive that can keep 6 of the 21 segments that have to go.
fn small_archive() -> World {
    World::new(&Start {
        hot: 60,
        hot_cap: 100_000,
        hot_free: 5_000,
        hot_floor: 25,
        archive: 5,
        arch_cap: 10_000,
        arch_free: 4_000,
        arch_floor: 25,
        actions: 64,
    })
}

fn on_hot(w: &World, n: i64) -> bool {
    let row = w.env.find("cam-1", n);
    row.is_some_and(|row| row.tier == Tier::Hot)
}

/// Copies of segments 15 to 17 that nobody may read are in the archive.
fn unreadable_copies(w: &World) -> Vec<std::path::PathBuf> {
    let copy = |n| {
        let file = put(&w.env.arch, &Env::rel("cam-1", n), &[0; SEG]);
        let none = std::os::unix::fs::PermissionsExt::from_mode(0o000);
        std::fs::set_permissions(&file, none).unwrap();
        file
    };
    (15..18).map(copy).collect()
}

#[test]
fn a_move_that_failed_for_another_cause_is_tried_once_more_before_the_segment_is_deleted() {
    // A copy in the archive that cannot be read; then the index.
    for by_index in [false, true] {
        let mut w = small_archive();
        if by_index {
            w.env.index.faults.lock().unwrap().set_tier = true;
        } else {
            unreadable_copies(&w);
        }
        let there = |w: &World| (15..18).all(|n| w.env.find("cam-1", n).is_some());
        let r = w.tick();
        assert!(there(&w), "index {by_index}: {r:?}");
        for _ in 0..3 {
            for _ in 0..4 {
                w.record(SEG);
            }
            w.tick();
        }
        // Those that became due last have failed once so far.
        w.tick();
        w.tick();
        assert!(w.hot_free() >= 25_000, "index {by_index}: {}", w.hot_free());
        assert!(!there(&w), "index {by_index}");
    }
    // It was chance: the segments move in the next tick.
    let mut w = small_archive();
    let copies = unreadable_copies(&w);
    assert_eq!(w.tick().unverified, 3);
    for file in copies {
        std::fs::remove_file(file).unwrap();
        w.record(SEG);
    }
    let oldest_on_hot = |w: &World| (15..18).filter(|n| on_hot(w, *n)).count();
    assert_eq!(oldest_on_hot(&w), 3);
    let r = w.tick();
    assert_eq!((r.moved, r.unverified), (3, 0), "{r:?}");
    assert_eq!(oldest_on_hot(&w), 0);
}

/// The main disk is 3 segments below its reserve, nothing on it can be read, its two oldest
/// refuse, and the archive has something of its own to delete. `other` is what the other files on
/// the disk grow by whenever one of its files is deleted.
fn below_reserve(other: i64) -> World {
    let env = Env::new();
    for n in 0..60 {
        env.add("cam-1", n, SEG, Tier::Archive);
    }
    for n in 60..100 {
        env.add("cam-1", n, SEG, Tier::Hot);
    }
    let start = Start {
        hot_free: 2_500,
        arch_cap: 400_000,
        arch_free: 98_000,
        arch_floor: 25,
        actions: 64,
        ..ARCHIVE_FLOOR
    };
    let mut w = World::over_with(env, &start, 100, |mut cfg| {
        cfg.policy.emergency_reserve_bytes = 5_000;
        cfg
    });
    unreadable(&w, 60..100);
    let r = w.tick();
    assert_eq!(w.gone_since(60), 0, "{r:?}");
    // The archive is below its floor once more.
    for n in 0..8 {
        w.env.add("cam-9", n, SEG, Tier::Archive);
    }
    let hot = w.env.hot.join("other");
    let mut s = w.state.lock().unwrap();
    for n in [60, 61] {
        let name = Env::rel("cam-1", n);
        let name = name.rsplit('/').next().unwrap().to_owned();
        s.pinned_files.insert((Tier::Hot, name));
    }
    s.after_unlink = Some(Box::new(move |tier| {
        if tier == Tier::Hot {
            let len = std::fs::metadata(&hot).unwrap().len();
            let file = std::fs::OpenOptions::new().write(true).open(&hot);
            file.unwrap()
                .set_len(len.checked_add_signed(other).unwrap())
                .unwrap();
        }
    }));
    drop(s);
    w
}

#[test]
fn the_reserve_is_freed_once_a_tick_and_not_beyond_the_gap_that_was_measured() {
    // What is deleted stays open somewhere: the space comes back late.
    let mut w = below_reserve(i64::try_from(SEG).unwrap());
    let r = w.tick();
    assert_eq!(w.gone_since(60), 3, "{r:?}");
    assert_eq!(r.delete_failed, 2, "{r:?}");
    assert!(r.deleted > 3, "the archive's own too: {r:?}");
    // Other files leave at the same time: one is enough.
    let mut w = below_reserve(-2 * i64::try_from(SEG).unwrap());
    let r = w.tick();
    assert_eq!(w.gone_since(60), 1, "{r:?}");
}
