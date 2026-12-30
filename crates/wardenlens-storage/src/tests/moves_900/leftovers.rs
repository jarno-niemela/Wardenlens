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
