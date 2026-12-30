//! Attacks on ticket #900: failing moves, files that cannot be deleted, a flapping archive and
//! long random histories.

use std::os::unix::fs::PermissionsExt;

use super::super::fault::count;
use super::*;

fn sticky_write_fault(w: &World) {
    let nth = count(&w.state, Op::CreatePart) + 1;
    w.state.lock().unwrap().fault = Some(Fault {
        sticky: true,
        ..Fault::once(Op::CreatePart, nth)
    });
}

/// An archive that can keep only 7 of the segments: `archive_full` all the time.
fn tiny(actions: usize) -> Start {
    Start {
        hot: 60,
        hot_cap: 100_000,
        hot_free: 20_000,
        hot_floor: 25,
        archive: 7,
        arch_cap: 10_000,
        arch_free: 2_500,
        arch_floor: 25,
        actions,
    }
}

#[test]
fn a_full_archive_whose_writes_fail_does_not_fill_the_main_disk() {
    let mut bad = Vec::new();
    for actions in [1, 2, 3, 4, 8, 64] {
        let mut w = World::new(&tiny(actions));
        sticky_write_fault(&w);
        for t in 0..90 {
            if t % 3 == 0 {
                w.record(SEG);
            }
            w.tick();
        }
        if w.lost > 0 {
            bad.push((actions, w.lost));
        }
    }
    assert!(bad.is_empty(), "recording stopped: {bad:?}");
}

#[test]
fn an_archive_with_room_whose_writes_fail_does_not_fill_the_main_disk() {
    let mut bad = Vec::new();
    for actions in [1, 2, 3, 4, 8, 64] {
        let mut w = World::new(&Start {
            actions,
            hot_free: 20_000,
            ..RAISED
        });
        sticky_write_fault(&w);
        for t in 0..90 {
            if t % 3 == 0 {
                w.record(SEG);
            }
            w.tick();
        }
        if w.lost > 0 {
            bad.push((actions, w.lost));
        }
    }
    assert!(bad.is_empty(), "recording stopped: {bad:?}");
}

#[test]
fn unreadable_hot_files_and_a_full_archive_do_not_fill_the_main_disk() {
    let mut w = World::new(&tiny(64));
    for n in 7..37 {
        let p = w.env.hot_file("cam-1", n);
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o000)).unwrap();
    }
    for _ in 0..60 {
        w.record(SEG);
        w.tick();
    }
    assert_eq!(w.lost, 0, "recording stopped");
}

/// The archive's oldest files cannot be deleted. Newer video on the main disk may go only until the
/// first file that can be deleted is reached: 10 ticks until the freeze, then half of the actions.
/// Only ticks count in which something had to go.
#[test]
fn a_few_undeletable_files_cost_little_newer_video_on_the_main_disk() {
    for (pinned, actions) in [
        (9, 1),
        (12, 1),
        (20, 1),
        (24, 2),
        (12, 2),
        (50, 4),
        (200, 8),
    ] {
        let mut w = pinned_world(pinned, 100, actions);
        let first_hot = i64::try_from(pinned + 100).unwrap();
        let bound = 10 + 2 * pinned / actions + 4;
        let (mut reached, mut gone, mut needed) = (None, 0, 0);
        let mut recorded = 0;
        for t in 0..4 * bound + 30 {
            if t % 3 == 0 {
                w.record(SEG);
                recorded += usize::from(reached.is_none());
            }
            let r = w.tick();
            needed += usize::from(r.moved + r.deleted + r.delete_failed > 0);
            if reached.is_none()
                && w.archived_numbers().first() > Some(&i64::try_from(pinned).unwrap())
            {
                reached = Some(needed);
                gone = w.gone_since(first_hot);
            }
        }
        let ctx = format!(
            "{pinned} pinned, {actions} actions: reached {reached:?} of {bound}, {gone} gone"
        );
        assert_eq!(w.lost, 0, "{ctx}");
        assert!(reached.is_some_and(|t| t <= bound), "{ctx}");
        assert!(gone <= recorded + 1, "{ctx}");
        assert_eq!(w.gone_since(first_hot), gone, "{ctx}: more went after that");
    }
}

/// Every segment ever recorded has a row whose file is on the row's disk, or it was deleted.
fn check_files(w: &World, half: &BTreeSet<i64>, ctx: &str) {
    for r in w.env.rows_of("cam-1") {
        let n = (r.record.started_at_ms.as_i64() - T0) / 60_000;
        let p = if r.tier == Tier::Hot {
            w.env.hot_file("cam-1", n)
        } else {
            w.env.arch_file("cam-1", n)
        };
        let len = std::fs::metadata(&p).map(|m| m.len()).ok();
        if len.is_none() && half.contains(&n) {
            continue;
        }
        assert_eq!(
            len,
            Some(r.record.bytes),
            "{ctx}: segment {n} on {:?}",
            r.tier
        );
    }
}

#[test]
fn long_random_histories_lose_no_file_and_settle() {
    for number in 0..10_u64 {
        let mut d = Dice(number.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x4D);
        let env = Env::new();
        let size = |d: &mut Dice| usize::try_from(100 + d.roll(2900)).unwrap();
        let (archived, on_hot) = (d.roll(25), 5 + d.roll(20));
        for n in 0..archived + on_hot {
            let tier = if n < archived {
                Tier::Archive
            } else {
                Tier::Hot
            };
            env.add("cam-1", i64::try_from(n).unwrap(), size(&mut d), tier);
        }
        let start = Start {
            hot: 0,
            hot_cap: 120_000,
            hot_free: 8_000 + d.roll(10_000),
            hot_floor: 10,
            archive: 0,
            arch_cap: 90_000,
            arch_free: d.roll(20_000),
            arch_floor: u8::try_from(d.roll(40)).unwrap(),
            actions: [1, 2, 5, 64][usize::try_from(d.roll(4)).unwrap()],
        };
        let mut w = World::over(env, &start, i64::try_from(archived + on_hot).unwrap());
        let floor = 900 * u64::from(start.arch_floor);
        let marker = w.env.arch.join(crate::ARCHIVE_MARKER);
        let mut sound_for = 0;
        let mut half = BTreeSet::new();
        for t in 0..60 {
            if t % 6 == 0 {
                w.record(size(&mut d));
            }
            let _ = std::fs::write(&marker, b"");
            w.state.lock().unwrap().fault = None;
            w.env.usage.arch_script.lock().unwrap().clear();
            sound_for += 1;
            match d.roll(9) {
                0 => {
                    std::fs::remove_file(&marker).unwrap();
                    sound_for = 0;
                }
                1 => {
                    let ops = [
                        Op::CreatePart,
                        Op::Rename,
                        Op::Write,
                        Op::SyncPart,
                        Op::Unlink(Tier::Archive),
                        Op::Unlink(Tier::Hot),
                    ];
                    let op = ops[usize::try_from(d.roll(6)).unwrap()];
                    let nth = count(&w.state, op) + 1 + u32::try_from(d.roll(3)).unwrap();
                    w.state.lock().unwrap().fault = Some(Fault {
                        sticky: d.roll(2) == 0,
                        ..Fault::once(op, nth)
                    });
                    sound_for = 0;
                }
                2 => {
                    let mut s = w.env.usage.arch_script.lock().unwrap();
                    for _ in 0..8 {
                        s.push_back(d.roll(2) == 0);
                    }
                    sound_for = 0;
                }
                _ => {}
            }
            let before = w.arch_free();
            let held = w.archived_numbers();
            let r = w.tick();
            let ctx = format!("world {number} tick {t} {start:?} {r:?}");
            if r.delete_failed > 0 {
                // A deletion that failed half way (the file went, the other tier's unlink or the
                // fsync failed) keeps its row until the retry.
                let rows = w.env.rows_of("cam-1");
                half.extend(
                    rows.iter()
                        .map(|r| (r.record.started_at_ms.as_i64() - T0) / 60_000)
                        .filter(|n| {
                            !w.env.hot_file("cam-1", *n).exists()
                                && !w.env.arch_file("cam-1", *n).exists()
                        }),
                );
                assert!(half.len() <= 6, "{ctx}: {half:?}");
            }
            check_files(&w, &half, &ctx);
            let kept = w.archived_numbers();
            if sound_for > 0 {
                assert!(
                    w.arch_free() + 3_000 >= floor.min(before),
                    "{ctx}: archive {before} -> {}",
                    w.arch_free()
                );
                let gone = held.difference(&kept).count() as u64;
                assert!(gone + u64::from(r.moved) <= start.actions as u64, "{ctx}");
            }
        }
        let _ = std::fs::write(&marker, b"");
        w.state.lock().unwrap().fault = None;
        w.env.usage.arch_script.lock().unwrap().clear();
        let mut quiet = 0;
        for _ in 0..200 {
            let r = w.tick();
            quiet = if r.moved + r.deleted == 0 {
                quiet + 1
            } else {
                0
            };
        }
        assert!(quiet >= 20, "world {number}: deletes again and again");
        let (hot, arch) = (w.hot_free(), w.arch_free());
        let video = w.env.index.bytes_by_tier().unwrap();
        assert!(
            hot >= 12_000 || hot + video.hot.bytes < 12_000,
            "world {number} {start:?}: main disk {hot}"
        );
        assert!(
            arch >= floor || arch + video.archive.bytes < floor,
            "world {number}: archive {arch} of {floor}"
        );
        // Never far more than needed: the newest video is still there.
        assert!(
            w.env.find("cam-1", w.next - 1).is_some() || w.lost > 0,
            "world {number}: the newest is gone"
        );
    }
}

#[test]
fn a_flapping_archive_never_costs_more_than_the_main_disk_needs() {
    for number in 0..7_u64 {
        let mut d = Dice(number + 5);
        let mut w = World::new(&Start {
            hot_free: 13_000,
            actions: 6,
            ..RAISED
        });
        for t in 0..60 {
            if t % 2 == 0 {
                w.record(SEG);
            }
            {
                let mut s = w.env.usage.arch_script.lock().unwrap();
                s.clear();
                for _ in 0..10 {
                    s.push_back(d.roll(3) > 0);
                }
            }
            let (arch, held) = (w.arch_free(), w.archived_numbers());
            let r = w.tick();
            let kept = w.archived_numbers();
            // Room made in an earlier tick may be used now: at most one segment.
            assert!(
                w.arch_free() + SEG_U >= arch && w.arch_free() >= 110_000,
                "world {number} tick {t}: fuller {r:?}"
            );
            let gone = held.difference(&kept).max();
            assert!(
                gone.is_none_or(|g| kept.iter().all(|k| g < k)),
                "world {number} tick {t}: went {:?}, oldest left {:?}, skipped {} replans {}",
                held.difference(&kept).collect::<Vec<_>>(),
                kept.iter().take(3).collect::<Vec<_>>(),
                r.skipped,
                r.replans
            );
            assert!(
                w.hot_free() <= 14_000,
                "world {number} tick {t}: too much left the main disk {r:?}"
            );
        }
        assert_eq!(w.lost, 0, "world {number}");
    }
}
