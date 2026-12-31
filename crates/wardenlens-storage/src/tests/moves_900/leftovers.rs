//! Ticket #906: what the reviews of #900 left, all about files that refuse for a time.

use wardenlens_core::storage::SegmentId;

use super::super::fault::count;
use super::refusals::other_files;
use super::*;

/// The name of the file of segment `n` of `cam-1`.
fn name_of(n: i64) -> String {
    Env::rel("cam-1", n).rsplit('/').next().unwrap().to_owned()
}

/// `archived` segments in the archive and `hot` newer ones on the main disk.
fn world(archived: i64, hot: i64, start: &Start) -> World {
    let env = Env::new();
    for n in 0..archived + hot {
        let tier = if n < archived {
            Tier::Archive
        } else {
            Tier::Hot
        };
        env.add("cam-1", n, SEG, tier);
    }
    World::over(env, start, archived + hot)
}

/// An archive with 30 segments that all refuse, given up long ago, and one action a tick.
fn given_up() -> World {
    given_up_at(5)
}

fn given_up_at(hot_floor: u8) -> World {
    let start = Start {
        hot_free: 1_000 * u64::from(hot_floor) + 500,
        hot_floor,
        arch_free: 25_900,
        actions: 1,
        ..SMALL
    };
    let mut w = world(30, 40, &start);
    w.state.lock().unwrap().pinned = vec![(Tier::Archive, "cam-1")];
    for t in 0..120 {
        if t % 3 == 0 {
            w.record(SEG);
        }
        w.tick();
    }
    w
}

/// The adversary's round 4: the main disk needs space in every fourth or eighth tick only.
#[test]
fn a_given_up_archive_is_used_again_whatever_the_rhythm_of_the_recording() {
    let mut never = Vec::new();
    for (every, phase) in [(4, 0), (4, 1), (8, 0), (8, 1), (5, 0)] {
        let mut w = given_up();
        w.state.lock().unwrap().pinned.clear();
        let mut moved = 0;
        for t in 0..150 {
            if t % every == phase {
                w.record(SEG);
            }
            moved += w.tick().moved;
        }
        if moved == 0 {
            never.push((every, phase));
        }
        assert_eq!(w.lost, 0);
    }
    assert!(never.is_empty(), "never used again: {never:?}");
}

#[test]
fn a_given_up_archive_is_probed_while_the_main_disk_needs_every_tick() {
    let mut w = given_up_at(28);
    w.state.lock().unwrap().pinned.clear();
    other_files(&w, 27_000);
    for _ in 0..24 {
        let r = w.tick();
        assert_eq!(r.deleted + r.moved, 1, "{r:?}");
    }
    assert!(w.archived_numbers().range(..30).count() < 30);
}

#[test]
fn a_probe_of_a_given_up_archive_never_costs_the_main_disk_two_ticks_in_a_row() {
    for every in [2, 3, 4, 7] {
        let mut w = given_up();
        let (mut probes, mut waited) = (0, 0);
        for t in 0..120 {
            if t % every == 0 {
                w.record(SEG);
            }
            let r = w.tick();
            probes += r.delete_failed;
            waited = if r.delete_failed > 0 && r.deleted == 0 {
                waited + 1
            } else {
                0
            };
            assert!(waited < 2, "one in {every}, tick {t}: {r:?}");
        }
        assert!(probes >= 3, "one in {every}: {probes} probes");
        assert_eq!(w.lost, 0, "one in {every}");
    }
}

#[test]
fn a_given_up_archive_is_probed_for_its_own_floor_too() {
    let mut w = given_up();
    w.state.lock().unwrap().pinned.clear();
    // The main disk needs nothing; the archive falls below its floor.
    other_files(&w, -20_000);
    let other = w.env.arch.join("other");
    let len = std::fs::metadata(&other).unwrap().len();
    let file = std::fs::OpenOptions::new().write(true).open(&other);
    file.unwrap().set_len(len + 5_000).unwrap();
    for _ in 0..40 {
        w.tick();
    }
    assert!(w.arch_free() >= 25_000, "{}", w.arch_free());
}

fn restart(w: &mut World, start: &Start) {
    let mut cfg = w.env.cfg().with_max_actions_per_tick(start.actions);
    cfg.policy.hot_min_free = MinFreePercent::new(start.hot_floor).unwrap();
    cfg.policy.archive_min_free = MinFreePercent::new(start.arch_floor).unwrap();
    let shared = w.state.clone();
    let (mut lp, _) = Storage::open_with(cfg, w.env.index.clone(), w.env.usage.clone(), |fs| {
        FaultFs::new(fs, shared)
    })
    .unwrap();
    lp.reconcile_startup().unwrap();
    w.lp = lp;
}

/// One tick's worth of trouble: other files refuse, and perhaps one deletion, or all after it.
fn shake(w: &World, d: &mut Dice) {
    if d.roll(4) == 0 {
        let from = i64::try_from(d.roll(20)).unwrap();
        let len = i64::try_from(d.roll(25)).unwrap();
        let hot = d.roll(3) == 0;
        let mut s = w.state.lock().unwrap();
        s.pinned_files = (from..from + len)
            .map(|n| (Tier::Archive, name_of(n)))
            .collect();
        s.pinned = if d.roll(3) == 0 {
            vec![(Tier::Archive, "_quarantine")]
        } else {
            vec![]
        };
        if hot {
            s.pinned_files
                .extend((30..36).map(|n| (Tier::Hot, name_of(n))));
        }
    }
    let tier = if d.roll(3) == 0 {
        Tier::Hot
    } else {
        Tier::Archive
    };
    let op = Op::Unlink(tier);
    let nth = count(&w.state, op) + 1 + u32::try_from(d.roll(10)).unwrap();
    w.state.lock().unwrap().fault = (d.roll(3) == 0).then(|| Fault {
        sticky: d.roll(2) == 0,
        ..Fault::once(op, nth)
    });
}

/// The adversary's round 4: refusals that begin or end at any single deletion, and restarts.
/// World 32 is the one in which the archive was never used again.
#[test]
fn refusals_that_change_in_the_middle_of_a_tick_cost_no_recording_and_end() {
    let mut bad = Vec::new();
    for number in (0..11_u64).chain([32]) {
        let mut d = Dice(number.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x4444);
        let which = usize::try_from(number % 4).unwrap();
        let (actions, every) = ([1, 3, 8, 64][which], [6, 3, 2, 2][which]);
        let start = Start {
            hot_free: 6_000 + d.roll(6_000),
            arch_free: 1_000 + d.roll(26_000),
            actions,
            ..SMALL
        };
        let mut w = world(30, 40, &start);
        if d.roll(2) == 0 {
            quarantine(&w.env.arch, 2);
        }
        let restarts = d.roll(3) == 0;
        for t in 0..150 {
            if t % every == 0 {
                w.record(SEG);
            }
            shake(&w, &mut d);
            // Kept so that the numbers give the adversary's worlds.
            d.roll(25);
            if restarts && d.roll(12) == 0 {
                restart(&mut w, &start);
            }
            w.tick();
        }
        {
            let mut s = w.state.lock().unwrap();
            s.fault = None;
            s.pinned.clear();
            s.pinned_files.clear();
        }
        let (mut settled, mut moved) = (None, 0);
        for t in 0..160 {
            if t % 8 == 0 {
                w.record(SEG);
            }
            moved += w.tick().moved;
            if settled.is_none() && w.arch_free() >= 25_000 && w.hot_free() >= 4_000 {
                settled = Some(t);
            }
        }
        if w.lost > 0 || settled.is_none_or(|t| t > 70) || moved == 0 {
            bad.push((number, actions, w.lost, settled, moved));
        }
    }
    assert!(bad.is_empty(), "{bad:?}");
}

/// What goes on standing in the way of one segment's moves: nothing about its own file.
#[derive(Debug, Clone, Copy)]
enum Blocker {
    /// The folder of its camera in the archive.
    Archive,
    /// The index refuses to change its row.
    Index,
}

/// The number of the segment on the main disk that never moves.
const BLOCKED: i64 = 9;

/// 20 segments that all have to leave the main disk, in an archive that can keep them.
fn all_have_to_move(actions: usize) -> (World, SegmentId) {
    let env = Env::new();
    let mut blocked = None;
    for n in 0..20 {
        let cam = if n == BLOCKED { "cam-2" } else { "cam-1" };
        let id = env.add(cam, n, SEG, Tier::Hot);
        if n == BLOCKED {
            blocked = Some(id);
        }
    }
    let start = Start {
        hot_floor: 25,
        arch_free: 50_000,
        arch_floor: 0,
        actions,
        ..SMALL
    };
    (World::over(env, &start, 20), blocked.unwrap())
}

fn set_mode(w: &World, n: i64, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let cam = if n == BLOCKED { "cam-2" } else { "cam-1" };
    let file = w.env.hot_file(cam, n);
    if file.exists() {
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(mode)).unwrap();
    }
}

/// The property of `every_file_that_a_floor_needs_...` (retries) for moves: files that cannot be
/// read come and go. In the end all can be read, and only the archive or the index refuses one
/// segment, for ever. The others move; one that failed more often is not held back by it.
#[test]
fn every_other_segment_moves_soon_while_the_archive_or_the_index_refuses_one() {
    let mut late = Vec::new();
    for blocker in [Blocker::Archive, Blocker::Index] {
        for number in 0..12_u64 {
            let mut d = Dice(number.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x906);
            let actions = [1, 3, 8, 64][usize::try_from(number % 4).unwrap()];
            let (mut w, blocked) = all_have_to_move(actions);
            for n in 0..20 {
                set_mode(&w, n, 0);
            }
            for _ in 0..40 + d.roll(60) {
                if d.roll(8) == 0 {
                    for n in 0..20 {
                        // Few can be read, and seldom the one that is refused later.
                        let mode = if d.roll(12) == 0 { 0o600 } else { 0 };
                        set_mode(&w, n, mode);
                    }
                }
                w.tick();
            }
            match blocker {
                Blocker::Archive => {
                    w.state.lock().unwrap().locked = vec![(Tier::Archive, "cam-2")];
                }
                Blocker::Index => {
                    w.env.index.faults.lock().unwrap().set_tier_of = Some(blocked);
                }
            }
            for n in 0..20 {
                set_mode(&w, n, 0o600);
            }
            let left = |w: &World| {
                let rows = w.env.rows_of("cam-1").into_iter();
                rows.filter(|r| r.tier == Tier::Hot).count()
            };
            // One round of retries for each count of failures that differs, and the moves.
            let most = 8 * 17 + 20;
            for _ in 0..most {
                w.tick();
            }
            if left(&w) > 0 {
                late.push((blocker, number, actions, left(&w)));
            }
            // All but the refused one, which is of another camera.
            assert_eq!(w.gone_since(0), 1, "{blocker:?}, world {number}");
        }
    }
    assert!(late.is_empty(), "held back: {late:?}");
}

/// Other files take `bytes` more of the archive's disk, or give them back.
fn archive_files(w: &World, bytes: i64) {
    let other = w.env.arch.join("other");
    let len = std::fs::metadata(&other).unwrap().len();
    let file = std::fs::OpenOptions::new().write(true).open(&other);
    file.unwrap()
        .set_len(len.checked_add_signed(bytes).unwrap())
        .unwrap();
}

/// `refusing` old segments in the archive that refuse and `good` newer ones, a floor of 25 %, and
/// nothing to do on the main disk.
fn refusing_video(refusing: i64, good: i64, arch_free: u64, actions: usize) -> World {
    let env = Env::new();
    for n in 0..refusing + good {
        let cam = if n < refusing { "cam-9" } else { "cam-1" };
        env.add(cam, n, SEG, Tier::Archive);
    }
    let start = Start {
        hot_free: 50_000,
        arch_free,
        actions,
        ..SMALL
    };
    let w = World::over(env, &start, refusing + good);
    w.state.lock().unwrap().pinned = vec![(Tier::Archive, "cam-9")];
    w
}

/// The security review's example, 1:100.
#[test]
fn a_retry_of_video_costs_no_quarantined_file_for_a_floor_out_of_reach() {
    for actions in [1, 3, 8, 64] {
        let mut w = refusing_video(7, 13, 5_096, actions);
        for _ in 0..8 {
            assert_eq!(w.tick().deleted, 0);
        }
        quarantine(&w.env.arch, 1);
        let mut failed = 0;
        for t in 0..60 {
            let r = w.tick();
            failed += r.delete_failed;
            assert_eq!(
                (r.quarantine_evicted, r.deleted),
                (0, 0),
                "{actions} actions, tick {t}: {r:?}"
            );
        }
        assert!(failed >= 3, "{actions} actions: {failed} tries");
    }
}

#[test]
fn a_quarantined_file_that_refuses_costs_no_other_for_a_floor_out_of_reach() {
    for tier in [Tier::Hot, Tier::Archive] {
        for actions in [1, 3, 8, 64] {
            // All ten are needed for the floor, and the oldest refuses.
            let env = Env::new();
            let on_hot = tier == Tier::Hot;
            let root = if on_hot { &env.hot } else { &env.arch };
            quarantine(root, 10);
            let (low, high) = ((4_040, 45), (90_000, 10));
            let (hot, arch) = if on_hot { (low, high) } else { (high, low) };
            let start = Start {
                hot_cap: 100_000,
                hot_free: hot.0.min(50_000),
                hot_floor: hot.1,
                arch_free: arch.0.min(50_000),
                arch_floor: arch.1,
                actions,
                ..SMALL
            };
            let mut w = World::over(env, &start, 0);
            let oldest = (tier, "000000-000.mp4".to_owned());
            w.state.lock().unwrap().pinned_files = [oldest].into();
            for t in 0..60 {
                let r = w.tick();
                let what = format!("{tier:?}, {actions} actions, tick {t}");
                assert_eq!(r.quarantine_evicted, 0, "{what}: {r:?}");
            }
            let tries = count(&w.state, Op::Unlink(tier));
            assert!((3..=6).contains(&tries), "{tier:?}: {tries} tries");
            // It can go: so do all, the floor being in reach.
            w.state.lock().unwrap().pinned_files.clear();
            for _ in 0..40 {
                w.tick();
            }
            let root = if on_hot { &w.env.hot } else { &w.env.arch };
            assert_eq!(Env::quarantined(root).len(), 0, "{tier:?}, {actions}");
        }
    }
}

#[test]
fn only_as_much_refused_video_as_the_floor_needs_goes_before_the_quarantine() {
    // 15,000 are missing, or 16,000 with the headroom, and the quarantine holds 8,192.
    let mut w = refusing_video(9, 0, 18_192, 64);
    for _ in 0..16 {
        assert_eq!(w.tick().deleted, 0);
    }
    w.state.lock().unwrap().pinned.clear();
    quarantine(&w.env.arch, 2);
    assert_eq!(w.arch_free(), 10_000);
    let r = w.tick();
    assert_eq!((r.quarantine_evicted, r.deleted), (2, 8), "{r:?}");
}

#[test]
fn a_retry_costs_no_quarantined_file_for_a_move_there_is_no_room_for() {
    // The archive is at its floor. The move needs 6,000, and the quarantine holds 4,096.
    let mut w = refusing_video(8, 0, 24_900, 64);
    assert_eq!(w.tick().delete_failed, 8);
    quarantine(&w.env.arch, 1);
    archive_files(&w, -4_196);
    assert_eq!(w.arch_free(), 25_000);
    for _ in 0..16 {
        w.tick();
    }
    w.record(6 * SEG);
    other_files(&w, i64::try_from(w.hot_free()).unwrap() - 4_500);
    let r = w.tick();
    assert!(r.delete_failed > 0, "no retry: {r:?}");
    assert_eq!(r.quarantine_evicted, 0, "{r:?}");
    assert!(w.hot_free() >= 5_000, "{r:?}");
}

#[test]
fn probes_of_a_given_up_archive_cost_no_quarantined_file_for_a_floor_out_of_reach() {
    // One action a tick: ten of the 40 were tried when it is given up.
    let mut w = refusing_video(40, 0, 6_000, 1);
    for _ in 0..11 {
        assert_eq!(w.tick().deleted, 0);
    }
    quarantine(&w.env.arch, 1);
    archive_files(&w, -4_096);
    let mut failed = 0;
    for t in 0..80 {
        let r = w.tick();
        failed += r.delete_failed;
        assert_eq!(r.quarantine_evicted, 0, "tick {t}: {r:?}");
    }
    assert!(failed >= 10, "{failed} tries");
}

#[test]
fn after_a_refusal_the_main_disk_gives_up_no_more_of_its_quarantine_than_is_needed() {
    // 4,096 are missing, and 1,000 for the headroom: two files. The second refuses, and what is deleted stays open somewhere,
    // so that its space comes back late.
    let env = Env::new();
    quarantine(&env.hot, 5);
    let start = Start {
        hot_free: 5_904,
        hot_floor: 10,
        arch_free: 90_000,
        ..SMALL
    };
    let mut w = World::over(env, &start, 0);
    let other = w.env.hot.join("other");
    {
        let mut s = w.state.lock().unwrap();
        s.pinned_files = [(Tier::Hot, "000000-001.mp4".to_owned())].into();
        s.after_unlink = Some(Box::new(move |_| {
            let len = std::fs::metadata(&other).unwrap().len();
            let file = std::fs::OpenOptions::new().write(true).open(&other);
            file.unwrap().set_len(len + 4_096).unwrap();
        }));
    }
    assert_eq!(w.tick().quarantine_evicted, 2);
}

#[test]
fn a_file_that_may_refuse_does_not_go_first_when_the_quarantine_is_just_enough() {
    // The archive is at its floor, and the move needs exactly the one quarantined file. The two
    // actions are enough only without a try before that.
    let mut w = refusing_video(1, 0, 24_900, 2);
    assert_eq!(w.tick().delete_failed, 1);
    for _ in 0..15 {
        w.tick();
    }
    quarantine(&w.env.arch, 1);
    archive_files(&w, -4_196);
    assert_eq!(w.arch_free(), 25_000);
    w.record(4_096);
    other_files(&w, i64::try_from(w.hot_free()).unwrap() - 4_900);
    let r = w.tick();
    assert_eq!((r.moved, r.quarantine_evicted), (1, 1), "{r:?}");
}

#[test]
fn a_quarantined_file_that_refused_is_not_tried_for_a_floor_that_needs_more_than_it() {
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
    w.tick();
    let tried = count(&w.state, Op::Unlink(Tier::Hot));
    assert_eq!(tried, 1);
    w.state.lock().unwrap().pinned.clear();
    other_files(&w, 1_000);
    for _ in 0..40 {
        w.tick();
    }
    assert_eq!(count(&w.state, Op::Unlink(Tier::Hot)), tried);
}

#[test]
fn a_quarantined_file_that_refuses_is_passed_over_when_video_has_to_go_anyway() {
    // No archive, and other files keep the main disk below its floor for ever.
    let env = Env::new();
    for n in 0..20 {
        env.add("cam-1", n, SEG, Tier::Hot);
    }
    quarantine(&env.hot, 3);
    std::fs::remove_file(env.arch.join(crate::ARCHIVE_MARKER)).unwrap();
    let start = Start {
        hot_free: 9_000,
        hot_floor: 60,
        arch_free: 50_000,
        ..SMALL
    };
    let mut w = World::over(env, &start, 20);
    let oldest = (Tier::Hot, "000000-000.mp4".to_owned());
    w.state.lock().unwrap().pinned_files = [oldest].into();
    assert_eq!(w.tick().quarantine_evicted, 0);
    for _ in 0..5 {
        w.record(SEG);
    }
    let r = w.tick();
    // The five new segments are more than one file holds, so the next goes too.
    assert_eq!(r.quarantine_evicted, 2, "{r:?}");
}
