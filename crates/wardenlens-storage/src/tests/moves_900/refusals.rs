//! Ticket #900: whatever refuses, on the archive or for single files, the main disk gets free.

use std::os::unix::fs::PermissionsExt;

use super::super::fault::count;
use super::*;

const ARCHIVE_FLOOR: Start = Start {
    hot: 40,
    hot_cap: 200_000,
    hot_free: 25_000,
    hot_floor: 10,
    archive: 60,
    arch_cap: 430_000,
    arch_free: 107_600,
    arch_floor: 25,
    actions: 4,
};

fn unreadable(w: &World, numbers: std::ops::Range<i64>) {
    for n in numbers {
        let file = w.env.hot_file("cam-1", n);
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
    }
}

fn fail_writes(w: &World, sticky: bool) {
    let nth = count(&w.state, Op::CreatePart) + 1;
    w.state.lock().unwrap().fault = Some(Fault {
        sticky,
        ..Fault::once(Op::CreatePart, nth)
    });
}

#[test]
fn an_archive_whose_folders_refuse_everything_does_not_fill_the_main_disk() {
    for actions in [1, 3, 8, 64] {
        let mut w = World::new(&Start {
            actions,
            ..ARCHIVE_FLOOR
        });
        w.state.lock().unwrap().locked = vec![(Tier::Archive, "cam-1")];
        for t in 0..120 {
            if actions > 3 || t % 2 == 0 {
                w.record(SEG);
            }
            w.tick();
        }
        assert_eq!(w.lost, 0, "{actions} actions");
        assert_eq!(w.archived(), 60);
        // The folders work again: so do the moves, soon.
        w.state.lock().unwrap().locked.clear();
        let mut moved = 0;
        for t in 0..20 {
            if t % 3 == 0 {
                w.record(SEG);
            }
            moved += w.tick().moved;
        }
        assert!(
            moved > 0,
            "{actions} actions: the archive is not used again"
        );
    }
}

#[test]
fn a_full_archive_whose_folders_refuse_does_not_keep_the_main_disk_from_deleting() {
    // Nothing of the archive's own is there to delete, so no deletion there ever fails.
    let mut w = World::new(&Start {
        archive: 0,
        arch_free: 100_000,
        ..ARCHIVE_FLOOR
    });
    std::fs::create_dir(w.env.arch.join("cam-1")).unwrap();
    w.state.lock().unwrap().locked = vec![(Tier::Archive, "cam-1")];
    for _ in 0..60 {
        w.record(SEG);
        let r = w.tick();
        assert_eq!(r.delete_failed, 0, "{r:?}");
    }
    assert_eq!(w.lost, 0);
}

#[test]
fn while_the_archive_refuses_the_main_disk_deletes_without_asking_it() {
    let mut w = World::new(&Start {
        hot_free: 19_000,
        actions: 64,
        ..ARCHIVE_FLOOR
    });
    w.state.lock().unwrap().locked = vec![(Tier::Archive, "cam-1")];
    let r = w.tick();
    assert!(r.delete_failed == 60 && r.deleted > 0, "{r:?}");
    assert_eq!(count(&w.state, Op::Open(Tier::Archive)), 0, "{r:?}");
    let asked = count(&w.state, Op::Open(Tier::Archive));
    for _ in 0..10 {
        w.record(SEG);
    }
    let r = w.tick();
    assert!(r.deleted >= 5, "{r:?}");
    assert_eq!(count(&w.state, Op::Open(Tier::Archive)), asked, "{r:?}");
}

#[test]
fn an_archive_that_comes_back_is_tried_again_at_once_and_so_is_the_main_disk() {
    let mut w = World::new(&Start {
        hot_free: 18_000,
        actions: 64,
        ..ARCHIVE_FLOOR
    });
    // The oldest five on each disk.
    {
        let mut s = w.state.lock().unwrap();
        for tier in [Tier::Archive, Tier::Hot] {
            for n in (0..5).chain(70..75) {
                let name = Env::rel("cam-1", n);
                let name = name.rsplit('/').next().unwrap().to_owned();
                s.pinned_files.insert((tier, name));
            }
        }
    }
    let marker = w.env.arch.join(crate::ARCHIVE_MARKER);
    let away = |w: &mut World, away: bool| {
        if away {
            std::fs::remove_file(&marker).unwrap();
        } else {
            std::fs::write(&marker, b"").unwrap();
        }
        for _ in 0..12 {
            w.record(SEG);
        }
        w.tick()
    };
    let r = w.tick();
    assert_eq!(r.delete_failed, 5, "{r:?}");
    let r = away(&mut w, true);
    assert_eq!(r.delete_failed, 5, "{r:?}");
    // Back, and everything can be deleted again: the archive's oldest go in the first tick with
    // moves (the one before runs the pass of a returned archive).
    w.state.lock().unwrap().pinned_files.clear();
    away(&mut w, false);
    w.tick();
    assert!(w.env.find("cam-1", 0).is_none(), "the archive's oldest");
    away(&mut w, true);
    let on_hot = |n| w.env.find("cam-1", n).is_some_and(|r| r.tier == Tier::Hot);
    assert!(!(70..75).any(on_hot), "the main disk's oldest");
}

#[test]
fn a_move_the_archive_could_keep_is_never_replaced_by_a_deletion() {
    for actions in [1, 3, 64] {
        let mut w = World::new(&Start {
            hot_free: 15_000,
            arch_free: 300_000,
            archive: 10,
            actions,
            ..ARCHIVE_FLOOR
        });
        unreadable(&w, 10..20);
        let mut moved = 0;
        for t in 0..60 {
            if t % 3 == 0 {
                w.record(SEG);
            }
            let r = w.tick();
            moved += r.moved;
            assert_eq!(r.deleted, 0, "{actions} actions, tick {t}: {r:?}");
        }
        assert_eq!(w.lost, 0);
        assert!(w.hot_free() >= 19_000, "the others go instead: {moved}");
        for n in 10..20 {
            assert_eq!(w.env.find("cam-1", n).unwrap().tier, Tier::Hot);
        }
        // They are tried again, and go once they can be read.
        for n in 10..20 {
            let file = w.env.hot_file("cam-1", n);
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        for _ in 0..60 {
            w.record(SEG);
            w.tick();
        }
        for n in 10..20 {
            assert_eq!(w.env.find("cam-1", n).unwrap().tier, Tier::Archive, "{n}");
        }
    }
}

#[test]
fn an_unreadable_file_the_archive_cannot_keep_is_deleted_in_the_same_tick() {
    let mut w = World::new(&Start {
        hot: 60,
        hot_cap: 100_000,
        hot_free: 5_000,
        hot_floor: 25,
        archive: 5,
        arch_cap: 10_000,
        arch_free: 4_000,
        arch_floor: 25,
        actions: 64,
    });
    // 21 have to go and the archive keeps 6: 5 to 10 are kept moves.
    unreadable(&w, 15..18);
    let r = w.tick();
    assert_eq!((r.moved, r.unverified), (18, 3), "{r:?}");
    assert_eq!(w.hot_free(), 26_000, "{r:?}");
    for n in 15..18 {
        assert!(w.env.find("cam-1", n).is_none());
    }
}

#[test]
fn single_failed_writes_never_cost_a_segment_of_the_main_disk() {
    for actions in [1, 2, 3, 8] {
        let mut w = World::new(&Start {
            actions,
            hot_free: 25_000,
            ..RAISED
        });
        for t in 0..90 {
            if t % 3 == 0 {
                w.record(SEG);
            }
            if t % 5 == 0 {
                fail_writes(&w, false);
            }
            w.tick();
        }
        assert_eq!(w.gone_since(320), 0, "{actions} actions");
    }
}

#[test]
fn quarantined_files_still_go_while_no_video_can() {
    let env = Env::new();
    for n in 0..60 {
        env.add("cam-1", n, SEG, Tier::Archive);
    }
    for n in 60..90 {
        env.add("cam-1", n, SEG, Tier::Hot);
    }
    let mut w = World::over(
        env,
        &Start {
            hot_free: 19_000,
            actions: 2,
            ..ARCHIVE_FLOOR
        },
        90,
    );
    w.state.lock().unwrap().pinned = vec![(Tier::Archive, "cam-1")];
    // Ten ticks of failures, and more.
    for _ in 0..12 {
        w.record(SEG);
        w.tick();
    }
    quarantine(&w.env.arch, 5);
    for _ in 0..4 {
        w.record(SEG);
    }
    let r = w.tick();
    assert!(r.quarantine_evicted > 0, "{r:?}");
}

#[test]
fn a_tick_full_of_failures_loads_the_rows_a_few_times_only() {
    for tier in [Tier::Archive, Tier::Hot] {
        let mut w = World::new(&Start {
            hot: 100,
            archive: 100,
            hot_free: 10_000,
            actions: 64,
            ..ARCHIVE_FLOOR
        });
        w.state.lock().unwrap().pinned = vec![(tier, "cam-1")];
        if tier == Tier::Hot {
            std::fs::remove_file(w.env.arch.join(crate::ARCHIVE_MARKER)).unwrap();
        }
        let r = w.tick();
        assert_eq!(r.delete_failed, 64, "{tier:?} {r:?}");
        let loads = w.env.index.faults.lock().unwrap().loads;
        assert!(loads <= 3, "{tier:?}: {loads} loads");
    }
}

#[test]
fn rows_beyond_the_loaded_ones_are_no_space_while_the_archive_deletes_nothing() {
    let mut w = pinned_world(60, 0, 4);
    w.lp.set_max_segments(45);
    for t in 0..70 {
        if t % 2 == 0 {
            w.record(SEG);
        }
        w.tick();
    }
    assert_eq!(w.lost, 0);
}

#[test]
fn a_long_run_of_undeletable_files_on_the_main_disk_is_passed_without_a_pause() {
    // No archive. 100 files refuse, 4 a tick are tried: 25 ticks, and one of retries between.
    let env = Env::new();
    for n in 0..100 {
        env.add("cam-9", n, SEG, Tier::Hot);
    }
    for n in 100..130 {
        env.add("cam-1", n, SEG, Tier::Hot);
    }
    let start = Start {
        hot_free: 18_000,
        ..ARCHIVE_FLOOR
    };
    let mut w = World::over(env, &start, 130);
    std::fs::remove_file(w.env.arch.join(crate::ARCHIVE_MARKER)).unwrap();
    w.state.lock().unwrap().pinned = vec![(Tier::Hot, "cam-9")];
    let mut first = None;
    for t in 0..40 {
        if t % 2 == 0 {
            w.record(SEG);
        }
        if w.tick().deleted > 0 {
            first.get_or_insert(t);
        }
    }
    assert_eq!((w.lost, first), (0, Some(26)));
}

#[test]
fn an_archive_that_refuses_and_goes_away_in_every_tick_does_not_take_all_actions() {
    let mut w = pinned_world(60, 0, 1);
    for t in 0..120 {
        if t % 4 == 0 {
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
    assert_eq!(w.env.rows_of("cam-9").len(), 60);
}

#[test]
fn a_file_that_can_neither_be_moved_nor_deleted_is_replaced_in_the_same_tick() {
    let mut w = World::new(&Start {
        hot: 60,
        hot_cap: 100_000,
        hot_free: 5_000,
        hot_floor: 25,
        archive: 5,
        arch_cap: 10_000,
        arch_free: 4_000,
        arch_floor: 25,
        actions: 64,
    });
    unreadable(&w, 15..18);
    for n in 15..18 {
        let rel = Env::rel("cam-1", n);
        let name = rel.rsplit('/').next().unwrap().to_owned();
        let mut s = w.state.lock().unwrap();
        s.pinned_files.insert((Tier::Hot, name));
    }
    let r = w.tick();
    assert_eq!((r.unverified, r.delete_failed), (3, 3), "{r:?}");
    assert!(w.hot_free() >= 25_000, "{} {r:?}", w.hot_free());
}

#[test]
fn newer_video_is_not_deleted_for_a_refusing_file_when_the_archive_can_take_it() {
    // The oldest on the main disk is larger than the archive could ever hold, and refuses. The
    // next ones fit, at once or after a deletion there.
    for (archived, arch_free) in [(10, 25_500), (0, 35_500)] {
        let env = Env::new();
        for n in 0..archived {
            env.add("cam-1", n, SEG, Tier::Archive);
        }
        env.add("cam-9", 10, 40 * SEG, Tier::Hot);
        for n in 11..40 {
            env.add("cam-1", n, SEG, Tier::Hot);
        }
        let start = Start {
            hot_free: 4_500,
            arch_free,
            ..SMALL
        };
        let mut w = World::over(env, &start, 40);
        w.state.lock().unwrap().pinned = vec![(Tier::Hot, "cam-9")];
        let r = w.tick();
        assert_eq!(r.delete_failed, 1, "{r:?}");
        assert_eq!(w.gone_since(11), 0, "{r:?}");
        assert!(w.env.find("cam-1", 0).is_none(), "the archive's oldest");
        assert!(w.hot_free() >= 5_000, "{r:?}");
    }
}

#[test]
fn while_writes_fail_every_other_action_is_for_the_main_disk_and_the_others_try() {
    let mut w = World::new(&Start {
        actions: 1,
        hot_free: 14_000,
        ..RAISED
    });
    fail_writes(&w, true);
    for t in 0..200 {
        if t % 2 == 0 {
            w.record(SEG);
        }
        w.tick();
    }
    assert_eq!(w.lost, 0);
    // The disk works again: the next try finds out.
    w.state.lock().unwrap().fault = None;
    let mut moved = 0;
    for _ in 0..12 {
        w.record(SEG);
        moved += w.tick().moved;
    }
    assert!(moved >= 5, "{moved} moves");
}

#[test]
fn segments_that_cannot_be_moved_load_the_rows_a_few_times_only() {
    let mut w = World::new(&Start {
        hot_free: 19_500,
        arch_free: 300_000,
        archive: 10,
        actions: 64,
        ..ARCHIVE_FLOOR
    });
    unreadable(&w, 10..50);
    w.tick();
    let loads = w.env.index.faults.lock().unwrap().loads;
    assert!(loads <= 4, "{loads} loads");
}

#[test]
fn failing_writes_do_not_make_refusing_files_tried_again() {
    let mut w = World::new(&Start {
        hot_free: 18_000,
        ..ARCHIVE_FLOOR
    });
    w.state.lock().unwrap().pinned_files = (60..70)
        .map(|n| {
            let rel = Env::rel("cam-1", n);
            (Tier::Hot, rel.rsplit('/').next().unwrap().to_owned())
        })
        .collect();
    fail_writes(&w, true);
    let mut failed = 0;
    for _ in 0..60 {
        w.record(SEG);
        failed += w.tick().delete_failed;
    }
    assert_eq!(w.lost, 0);
    // Ten files, and in one tick of 16 those with the fewest failures again.
    assert!((10..=50).contains(&failed), "{failed} failures");
}

#[test]
fn segments_that_cannot_be_moved_are_replaced_in_the_same_tick() {
    let mut w = World::new(&Start {
        hot_free: 15_000,
        arch_free: 300_000,
        archive: 10,
        actions: 64,
        ..ARCHIVE_FLOOR
    });
    unreadable(&w, 10..13);
    let r = w.tick();
    assert_eq!((r.unverified, r.deleted), (3, 0), "{r:?}");
    assert!(w.hot_free() >= 20_000, "{} {r:?}", w.hot_free());
}

#[test]
fn a_move_the_index_refuses_and_the_archive_cannot_keep_is_deleted_in_the_same_tick() {
    let mut w = World::new(&Start {
        hot: 60,
        hot_cap: 100_000,
        hot_free: 5_000,
        hot_floor: 25,
        archive: 5,
        arch_cap: 10_000,
        arch_free: 4_000,
        arch_floor: 25,
        actions: 64,
    });
    w.env.index.faults.lock().unwrap().set_tier = true;
    let r = w.tick();
    assert!(r.deleted > 0 && r.moved == 0, "{r:?}");
}

#[test]
fn a_new_plan_makes_no_room_for_a_move_that_failed() {
    // One write fails, and a segment that cannot be read makes the loop plan again.
    let mut w = World::new(&Start {
        hot_free: 15_000,
        arch_free: 112_000,
        actions: 64,
        ..ARCHIVE_FLOOR
    });
    fail_writes(&w, false);
    unreadable(&w, 62..63);
    let before = w.arch_free();
    let r = w.tick();
    assert_eq!((r.archive_failures, r.unverified), (1, 1), "{r:?}");
    assert_eq!((w.arch_free(), r.deleted), (before, r.moved), "{r:?}");
}

#[test]
fn failing_writes_leave_room_for_one_segment_a_tick() {
    for actions in [2, 3, 4, 8] {
        let mut w = World::new(&Start {
            hot_free: 18_000,
            actions,
            ..ARCHIVE_FLOOR
        });
        fail_writes(&w, true);
        for _ in 0..80 {
            w.record(SEG);
            w.tick();
        }
        assert_eq!(w.lost, 0, "{actions} actions");
    }
}

/// Writes failed until the archive counted as unavailable, and the main disk needs much space.
fn writes_failed(actions: usize) -> World {
    let mut w = World::new(&Start {
        hot_free: 8_000,
        actions,
        ..ARCHIVE_FLOOR
    });
    fail_writes(&w, true);
    while w.tick().archive.is_available() {}
    let r = w.tick();
    assert_eq!(r.archive_failures, 0, "the pass of a returned archive");
    w
}

#[test]
fn a_try_after_failed_writes_waits_for_a_deletion_that_worked() {
    let mut w = writes_failed(4);
    let hot = w.env.rows_of("cam-1").into_iter();
    let first = hot
        .filter(|r| r.tier == Tier::Hot)
        .map(|r| (r.record.started_at_ms.as_i64() - T0) / 60_000)
        .min()
        .unwrap();
    w.state.lock().unwrap().pinned_files = (first..first + 3)
        .map(|n| {
            let rel = Env::rel("cam-1", n);
            (Tier::Hot, rel.rsplit('/').next().unwrap().to_owned())
        })
        .collect();
    let r = w.tick();
    assert_eq!((r.archive_failures, r.delete_failed), (1, 3), "{r:?}");
}

#[test]
fn a_deletion_the_index_refused_is_not_tried_twice_in_a_tick() {
    let mut w = writes_failed(4);
    w.env.index.faults.lock().unwrap().delete = true;
    let r = w.tick();
    assert_eq!((r.archive_failures, r.index_errors), (3, 1), "{r:?}");
}

#[test]
fn the_deletion_after_a_failed_write_waits_until_the_main_disk_needs_it() {
    let mut w = writes_failed(1);
    assert_eq!(w.tick().archive_failures, 1);
    let other = w.env.hot.join("other");
    let len = std::fs::metadata(&other).unwrap().len();
    let resize = |len| {
        let file = std::fs::OpenOptions::new().write(true).open(&other);
        file.unwrap().set_len(len).unwrap();
    };
    resize(len - 50 * SEG_U);
    let r = w.tick();
    assert_eq!((r.deleted, r.archive_failures), (0, 0), "{r:?}");
    resize(len);
    let r = w.tick();
    assert_eq!((r.deleted, r.archive_failures), (1, 0), "{r:?}");
}

/// Everything at once: folders of the archive that refuse, single files that cannot be deleted on
/// either disk, failing writes, and files of the main disk that cannot be read. No recording is
/// lost, and what the archive deletes is older than what it keeps, but for the refusing files.
#[test]
fn nothing_recorded_is_lost_whatever_refuses() {
    let mut seen = [0_u32; 5];
    for number in (0..6_u64).chain([77]) {
        let actions = [1, 3, 8, 64][usize::try_from(number % 4).unwrap()];
        let mut d = Dice(number.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x384);
        let (archived, on_hot) = (d.roll(40), 30 + d.roll(20));
        let env = Env::new();
        for n in 0..archived + on_hot {
            let tier = if n < archived {
                Tier::Archive
            } else {
                Tier::Hot
            };
            // Two cameras in the archive, so that one folder can refuse alone.
            let cam = if n < archived && n % 3 == 0 {
                "cam-2"
            } else {
                "cam-1"
            };
            env.add(cam, i64::try_from(n).unwrap(), SEG, tier);
        }
        let start = Start {
            hot: 0,
            hot_cap: 120_000,
            hot_free: 30_000 + d.roll(10_000),
            hot_floor: 25,
            archive: 0,
            arch_cap: 100_000,
            arch_free: [1_000, 25_500, 40_000][usize::try_from(d.roll(3)).unwrap()],
            arch_floor: 25,
            actions,
        };
        let mut w = World::over(env, &start, i64::try_from(archived + on_hot).unwrap());
        let first_hot = i64::try_from(archived).unwrap();
        if d.roll(2) == 0 {
            unreadable(&w, first_hot..first_hot + 8);
        }
        for t in 0..160 {
            let every = match actions {
                1 => 4,
                3 => 2,
                _ => 1,
            };
            if t % every == 0 {
                w.record(SEG);
            }
            if t % 20 == 0 {
                let kind = usize::try_from(d.roll(5)).unwrap();
                seen[kind] += 1;
                let next = i64::try_from(d.roll(20)).unwrap() + w.next - 40;
                let mut s = w.state.lock().unwrap();
                s.fault = None;
                s.locked.clear();
                match kind {
                    0 => s.locked = vec![(Tier::Archive, "cam-1"), (Tier::Archive, "cam-2")],
                    1 => s.locked = vec![(Tier::Archive, "cam-2")],
                    2 => {
                        for n in (0..60).step_by(3).chain(next..next + 5) {
                            let rel = Env::rel("cam-1", n);
                            let name = rel.rsplit('/').next().unwrap().to_owned();
                            let tier = if n % 2 == 0 { Tier::Hot } else { Tier::Archive };
                            s.pinned_files.insert((tier, name));
                        }
                    }
                    3 => {
                        drop(s);
                        fail_writes(&w, true);
                    }
                    _ => s.pinned_files.clear(),
                }
            }
            let r = w.tick();
            assert_eq!(w.lost, 0, "world {number} tick {t} {start:?} {r:?}");
        }
        {
            let mut s = w.state.lock().unwrap();
            s.fault = None;
            s.locked.clear();
            s.pinned_files.clear();
        }
        for _ in 0..150 {
            w.tick();
        }
        assert!(w.hot_free() >= 30_000, "world {number}: {}", w.hot_free());
    }
    assert!(seen.iter().all(|n| *n > 0), "{seen:?}");
}
