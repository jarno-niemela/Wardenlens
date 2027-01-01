//! Ticket #900, round 4: no file stays held back for ever.

use std::collections::HashSet;

use super::refusals::{ARCHIVE_FLOOR, fail_writes, other_files};
use super::*;

/// Where the files are of which every one is needed for the floor.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Of {
    HotVideo,
    ArchiveVideo,
    HotQuarantine,
    /// Beside video that would be enough without them.
    HotQuarantineAndVideo,
    ArchiveQuarantine,
}

/// The name of file `n` of a tier.
fn name_of(rel: &str) -> String {
    rel.rsplit('/').next().unwrap().to_owned()
}

/// The names of all files below `dir`.
fn names_below(dir: &std::path::Path) -> Vec<String> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.path().is_dir() {
            out.extend(names_below(&entry.path()));
        } else {
            out.push(entry.file_name().into_string().unwrap());
        }
    }
    out.sort();
    out
}

/// A disk with 10 or 20 files, which are all needed for its floor.
fn all_needed(of: Of, actions: usize) -> World {
    let env = Env::new();
    let beside_video = of == Of::HotQuarantineAndVideo;
    let on_hot = beside_video || matches!(of, Of::HotVideo | Of::HotQuarantine);
    let video = matches!(of, Of::HotVideo | Of::ArchiveVideo);
    let (tier, root) = if on_hot {
        (Tier::Hot, env.hot.clone())
    } else {
        (Tier::Archive, env.arch.clone())
    };
    let (floor, free) = match of {
        _ if video => (25, 5_000),
        Of::HotQuarantineAndVideo => (20, 4_040),
        _ => (45, 4_040),
    };
    if video || beside_video {
        for n in 0..20 {
            env.add("cam-1", n, SEG, tier);
        }
    }
    if !video {
        quarantine(&root, if beside_video { 4 } else { 10 });
    }
    let start = Start {
        hot_cap: 100_000,
        hot_free: if on_hot { free } else { 50_000 },
        hot_floor: if on_hot { floor } else { 10 },
        arch_cap: 100_000,
        arch_free: if on_hot { 50_000 } else { free },
        arch_floor: if on_hot { 0 } else { floor },
        actions,
        ..SMALL
    };
    if of == Of::HotVideo {
        // Else it would move.
        std::fs::remove_file(env.arch.join(crate::ARCHIVE_MARKER)).unwrap();
    }
    World::over(env, &start, 20)
}

/// What is used of the main disk.
fn cap_used(w: &World) -> u64 {
    super::super::support::du(&w.env.hot)
}

/// Longest time from the last refusal until every needed file is gone: the wait of 16 ticks, the
/// tick that begins the retry, one more where only every second tick probes, and the deletions
/// themselves (half of the actions while the archive's video is given up).
fn bound(files: usize, actions: usize) -> usize {
    (16 + 2) + files.div_ceil((actions / 2).max(1)) * if actions == 1 { 2 } else { 1 }
}

#[test]
fn every_file_that_a_floor_needs_is_tried_soon_after_the_last_refusal() {
    for of in [
        Of::HotVideo,
        Of::ArchiveVideo,
        Of::HotQuarantine,
        Of::HotQuarantineAndVideo,
        Of::ArchiveQuarantine,
    ] {
        for number in 0..12_u64 {
            let mut d = Dice(number.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x44);
            let actions = [1, 3, 8, 64][usize::try_from(number % 4).unwrap()];
            let mut w = all_needed(of, actions);
            let (tier, root) = match of {
                Of::HotVideo | Of::HotQuarantine | Of::HotQuarantineAndVideo => {
                    (Tier::Hot, w.env.hot.clone())
                }
                _ => (Tier::Archive, w.env.arch.clone()),
            };
            let files = |w: &World| {
                let dir = match of {
                    Of::HotVideo | Of::ArchiveVideo => root.join("cam-1"),
                    _ => root.join("_quarantine"),
                };
                let _ = w;
                names_below(&dir)
            };
            let other = root.join("other");
            let at_first = std::fs::metadata(&other).unwrap().len();
            let resize = |len: u64| {
                let file = std::fs::OpenOptions::new().write(true).open(&other);
                file.unwrap().set_len(len).unwrap();
            };
            let all: HashSet<_> = files(&w).into_iter().map(|n| (tier, n)).collect();
            w.state.lock().unwrap().pinned_files = all;
            for _ in 0..40 + d.roll(60) {
                // Some are repaired, some refuse again; never all at once.
                if d.roll(8) == 0 {
                    let left = files(&w);
                    let keep = d.roll(4);
                    let refuse = left.into_iter().filter(|_| d.roll(4) >= keep.min(1));
                    let refuse = refuse.map(|n| (tier, n)).collect();
                    w.state.lock().unwrap().pinned_files = refuse;
                }
                // Other programs take and give space.
                if d.roll(4) == 0 {
                    resize(at_first - d.roll(12_000) + d.roll(4_000));
                }
                if tier == Tier::Archive {
                    let mut script = w.env.usage.arch_script.lock().unwrap();
                    script.clear();
                    script.extend((0..3).map(|_| d.roll(12) > 0));
                }
                w.tick();
            }
            w.env.usage.arch_script.lock().unwrap().clear();
            w.state.lock().unwrap().pinned_files.clear();
            resize(at_first);
            let left = files(&w).len();
            let most = bound(left, actions);
            let took = (0..most).find(|_| {
                files(&w).is_empty() || {
                    if of == Of::HotQuarantineAndVideo {
                        // New video, and other files take what the last tick freed.
                        while w.env.index.bytes_by_tier().unwrap().hot.segments < 20 {
                            w.env.add("cam-1", w.next, SEG, Tier::Hot);
                            w.next += 1;
                        }
                        let used = cap_used(&w);
                        resize(std::fs::metadata(&other).unwrap().len() + 95_960 - used);
                    }
                    w.tick();
                    false
                }
            });
            assert!(
                took.is_some() || files(&w).is_empty(),
                "{of:?}, world {number}, {actions} actions: {} of {left} left after {most} ticks",
                files(&w).len()
            );
        }
    }
}

#[test]
fn a_retry_that_became_due_with_the_archives_return_waits_until_it_is_needed() {
    // Frozen quarantine; when the archive comes back it is exactly at its floor.
    let env = Env::new();
    quarantine(&env.arch, 10);
    for n in 0..30 {
        env.add("cam-1", n, SEG, Tier::Archive);
    }
    let start = Start {
        hot_free: 50_000,
        arch_free: 24_000,
        actions: 1,
        ..SMALL
    };
    let mut w = World::over(env, &start, 30);
    w.state.lock().unwrap().pinned = vec![(Tier::Archive, "_quarantine"), (Tier::Archive, "cam-1")];
    for _ in 0..24 {
        w.tick();
    }
    let marker = w.env.arch.join(crate::ARCHIVE_MARKER);
    std::fs::remove_file(&marker).unwrap();
    w.tick();
    std::fs::write(&marker, b"").unwrap();
    w.state.lock().unwrap().pinned.clear();
    let other = w.env.arch.join("other");
    let len = std::fs::metadata(&other).unwrap().len();
    let resize = |len| {
        let file = std::fs::OpenOptions::new().write(true).open(&other);
        file.unwrap().set_len(len).unwrap();
    };
    resize(len - 1_000);
    assert_eq!(w.arch_free(), 25_000);
    for _ in 0..5 {
        let r = w.tick();
        assert_eq!((r.quarantine_evicted, r.deleted), (0, 0), "{r:?}");
    }
    resize(len);
    let mut evicted = 0;
    for _ in 0..2 {
        let r = w.tick();
        assert_eq!(r.deleted, 0, "{r:?}");
        evicted += r.quarantine_evicted;
    }
    assert_eq!(evicted, 1);
}

#[test]
fn a_retry_on_the_main_disk_costs_no_good_video_for_a_floor_out_of_reach() {
    // The seven oldest refuse, and the floor needs all but five of 30.
    for actions in [1, 3, 8, 64] {
        let env = Env::new();
        for n in 0..30 {
            env.add("cam-1", n, SEG, Tier::Hot);
        }
        std::fs::remove_file(env.arch.join(crate::ARCHIVE_MARKER)).unwrap();
        let start = Start {
            hot_free: 1_000,
            hot_floor: 26,
            arch_free: 50_000,
            actions,
            ..SMALL
        };
        let mut w = World::over(env, &start, 30);
        let refuse = (0..7).map(|n| (Tier::Hot, name_of(&Env::rel("cam-1", n))));
        w.state.lock().unwrap().pinned_files = refuse.collect();
        let (mut known, mut failed) = (0, 0);
        for t in 0..80 {
            let r = w.tick();
            failed += r.delete_failed;
            if t < 8 {
                known += r.deleted;
            } else {
                assert_eq!(r.deleted, 0, "{actions} actions, tick {t}: {r:?}");
            }
        }
        assert!(
            failed > 7,
            "{actions} actions: no retry ({known} went before)"
        );
    }
}

#[test]
fn a_file_of_the_main_disk_that_never_goes_does_not_hide_one_that_can() {
    // Two refuse, then only the older. One action a tick, one new segment every second tick.
    let env = Env::new();
    for n in 0..30 {
        env.add("cam-1", n, SEG, Tier::Hot);
    }
    std::fs::remove_file(env.arch.join(crate::ARCHIVE_MARKER)).unwrap();
    let start = Start {
        hot_free: 12_000,
        arch_free: 50_000,
        hot_floor: 10,
        actions: 1,
        ..SMALL
    };
    let mut w = World::over(env, &start, 30);
    let refuse = |of: &[i64]| -> HashSet<_> {
        of.iter()
            .map(|n| (Tier::Hot, name_of(&Env::rel("cam-1", *n))))
            .collect()
    };
    w.state.lock().unwrap().pinned_files = refuse(&[0, 1]);
    for t in 0..100 {
        if t == 20 {
            w.state.lock().unwrap().pinned_files = refuse(&[0]);
        }
        if t % 2 == 0 {
            w.record(SEG);
        }
        w.tick();
    }
    assert!(w.env.find("cam-1", 0).is_some());
    assert!(w.env.find("cam-1", 1).is_none());
}

#[test]
fn only_the_deletion_owed_before_a_try_is_passed_without_asking_the_archive() {
    // Writes failed, and the deletion owed for that is done. Then a segment too large for the
    // archive refuses to go. The archive can take the others: none is deleted in its place.
    let env = Env::new();
    for n in 0..60 {
        env.add("cam-1", n, SEG, Tier::Hot);
    }
    let start = Start {
        hot_cap: 200_000,
        hot_free: 6_000,
        arch_cap: 60_000,
        arch_free: 50_000,
        actions: 64,
        ..ARCHIVE_FLOOR
    };
    let mut w = World::over(env, &start, 60);
    fail_writes(&w, true);
    assert!(!w.tick().archive.is_available());
    w.tick();
    w.state.lock().unwrap().fault = None;
    let oldest = (0..60).find(|n| w.env.find("cam-1", *n).is_some()).unwrap();
    other_files(&w, i64::try_from(w.hot_free()).unwrap() - 66_000);
    w.env.add("cam-9", oldest - 1, 60 * SEG, Tier::Hot);
    w.state.lock().unwrap().pinned = vec![(Tier::Hot, "cam-9")];
    assert_eq!(w.hot_free(), 6_000);
    let r = w.tick();
    assert_eq!((r.deleted, r.delete_failed), (0, 1), "{r:?}");
    assert!(r.moved > 0, "{r:?}");
}

#[test]
fn a_quarantined_file_that_never_goes_does_not_hide_one_that_can() {
    for of in [Of::HotQuarantine, Of::ArchiveQuarantine] {
        let mut w = all_needed(of, 1);
        let (tier, root) = if of == Of::HotQuarantine {
            (Tier::Hot, w.env.hot.clone())
        } else {
            (Tier::Archive, w.env.arch.clone())
        };
        let names = names_below(&root.join("_quarantine"));
        // The oldest two refuse, then only the oldest.
        let refuse = |n: usize| names[..n].iter().map(|n| (tier, n.clone())).collect();
        w.state.lock().unwrap().pinned_files = refuse(2);
        let other = root.join("other");
        let len = std::fs::metadata(&other).unwrap().len();
        let file = std::fs::OpenOptions::new().write(true).open(&other);
        file.unwrap().set_len(len.saturating_sub(4_096)).unwrap();
        for _ in 0..12 {
            w.tick();
        }
        w.state.lock().unwrap().pinned_files = refuse(1);
        for _ in 0..80 {
            w.tick();
        }
        assert_eq!(names_below(&root.join("_quarantine")), names[..1], "{of:?}");
    }
}

#[test]
fn an_archive_that_refuses_a_retry_does_not_cost_the_main_disk_the_tick() {
    let env = Env::new();
    for n in 0..5 {
        env.add("cam-9", n, SEG, Tier::Archive);
    }
    for n in 5..45 {
        env.add("cam-1", n, SEG, Tier::Hot);
    }
    let start = Start {
        hot_free: 6_000,
        ..SMALL
    };
    let mut w = World::over(env, &start, 45);
    w.state.lock().unwrap().pinned = vec![(Tier::Archive, "cam-9")];
    let mut failed = 0;
    for t in 0..40 {
        w.record(2 * SEG);
        let r = w.tick();
        failed += r.delete_failed;
        assert!(w.hot_free() >= 5_000, "tick {t}: {r:?}");
    }
    assert!(failed > 5, "no retry");
}

#[test]
fn a_retry_in_which_nothing_refuses_needs_no_second_plan() {
    let env = Env::new();
    for n in 0..30 {
        env.add("cam-1", n, SEG, Tier::Hot);
    }
    std::fs::remove_file(env.arch.join(crate::ARCHIVE_MARKER)).unwrap();
    let start = Start {
        arch_free: 50_000,
        ..SMALL
    };
    let mut w = World::over(env, &start, 30);
    let oldest = (Tier::Hot, name_of(&Env::rel("cam-1", 0)));
    w.state.lock().unwrap().pinned_files = [oldest].into();
    assert_eq!(w.tick().delete_failed, 1);
    w.state.lock().unwrap().pinned_files.clear();
    for _ in 0..20 {
        w.tick();
    }
    for _ in 0..4 {
        w.record(SEG);
    }
    w.env.index.faults.lock().unwrap().loads = 0;
    let r = w.tick();
    let loads = w.env.index.faults.lock().unwrap().loads;
    assert!(w.env.find("cam-1", 0).is_none(), "{r:?}");
    assert!(r.deleted >= 2, "{r:?}");
    // For the plan and for the row cap.
    assert_eq!(loads, 2, "{r:?}");
}

#[test]
fn a_file_whose_move_failed_can_still_be_deleted_by_a_retry_in_that_tick() {
    let env = Env::new();
    for n in 0..30 {
        env.add("cam-1", n, SEG, Tier::Hot);
    }
    let marker = env.arch.join(crate::ARCHIVE_MARKER);
    std::fs::remove_file(&marker).unwrap();
    let start = Start {
        arch_free: 50_000,
        ..SMALL
    };
    let mut w = World::over(env, &start, 30);
    let oldest = (Tier::Hot, name_of(&Env::rel("cam-1", 0)));
    w.state.lock().unwrap().pinned_files = [oldest].into();
    assert_eq!(w.tick().delete_failed, 1);
    w.state.lock().unwrap().pinned_files.clear();
    std::fs::write(&marker, b"").unwrap();
    for _ in 0..20 {
        w.tick();
    }
    // The archive fails until it counts as unavailable, and the main disk deletes.
    fail_writes(&w, true);
    for _ in 0..4 {
        w.record(SEG);
    }
    let r = w.tick();
    assert_eq!(r.archive_failures, 3, "{r:?}");
    assert!(r.deleted > 0 && w.env.find("cam-1", 0).is_none(), "{r:?}");
}
