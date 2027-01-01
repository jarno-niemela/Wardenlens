//! Ticket #906, round 1 of the adversary.

use super::super::fault::count;
use super::refusals::other_files;
use super::*;

fn name_of(n: i64) -> String {
    Env::rel("cam-1", n).rsplit('/').next().unwrap().to_owned()
}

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

fn mode(w: &World, n: i64, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let f = w.env.hot_file("cam-1", n);
    if f.exists() {
        std::fs::set_permissions(f, std::fs::Permissions::from_mode(mode)).unwrap();
    }
}

fn on_hot(w: &World, n: i64) -> bool {
    w.env.find("cam-1", n).is_some_and(|r| r.tier == Tier::Hot)
}

/// Old segments that failed often can be read again; one new segment in eight never can.
#[test]
fn repaired_files_move_although_new_ones_go_on_failing() {
    let mut held = Vec::new();
    for (actions, one_in) in [(8, 1_000), (8, 16), (1, 8), (3, 8), (8, 8), (64, 8)] {
        let start = Start {
            hot_free: 9_000,
            actions,
            hot_cap: 400_000,
            hot_floor: 2,
            arch_cap: 1_000_000,
            arch_free: 900_000,
            arch_floor: 5,
            ..SMALL
        };
        let mut w = world(2, 90, &start);
        for n in 2..6 {
            mode(&w, n, 0);
        }
        let bad = |n: i64| n >= 6 && n % one_in == 0;
        for n in 6..92 {
            if bad(n) {
                mode(&w, n, 0);
            }
        }
        let mut done = None;
        for t in 0..900 {
            if t == 150 {
                for n in 2..6 {
                    mode(&w, n, 0o600);
                }
            }
            if t % 2 == 0 {
                let n = w.next;
                w.record(SEG);
                if bad(n) {
                    mode(&w, n, 0);
                }
            }
            w.tick();
            if t > 150 && done.is_none() && !(2..6).any(|n| on_hot(&w, n)) {
                done = Some(t - 150);
            }
        }
        if done.is_none_or(|t| t > 200) {
            held.push((actions, one_in, done));
        }
    }
    assert!(held.is_empty(), "held back: {held:?}");
}

/// A segment costs two actions, so one in three ticks leaves one action in three for refusals.
#[test]
fn one_action_a_tick_loses_nothing_when_the_rhythm_leaves_room_for_refusals() {
    for refusing in [3, 8, 20] {
        for (sick, arch_free) in [(45, 24_000), (90, 24_000), (90, 1_000)] {
            let start = Start {
                hot_free: 6_000,
                arch_free,
                actions: 1,
                ..SMALL
            };
            let mut w = world(30, 30, &start);
            w.state.lock().unwrap().pinned_files =
                (0..refusing).map(|n| (Tier::Archive, name_of(n))).collect();
            for t in 0..sick {
                if t % 3 == 0 {
                    w.record(SEG);
                }
                w.tick();
            }
            assert_eq!(w.lost, 0, "{refusing} refuse for {sick} ticks");
        }
    }
}

/// The archive refuses every write for minutes while repaired files wait for their retry, and it
/// cannot keep all. That costs at most one segment more than no fault.
#[test]
fn a_short_archive_fault_while_repaired_files_wait_costs_at_most_one_segment() {
    for arch_free in [27_000, 60_000] {
        for actions in [1, 8, 64] {
            let gone = [0, 4, 20].map(|ticks| {
                let start = Start {
                    hot_free: 5_500,
                    arch_free,
                    actions,
                    ..SMALL
                };
                let mut w = world(10, 40, &start);
                for n in 10..16 {
                    mode(&w, n, 0);
                }
                for t in 0..200 {
                    if t == 40 {
                        for n in 10..16 {
                            mode(&w, n, 0o600);
                        }
                        let next = count(&w.state, Op::CreatePart) + 1;
                        w.state.lock().unwrap().fault = Some(Fault {
                            sticky: true,
                            ..Fault::once(Op::CreatePart, next)
                        });
                    }
                    if t == 40 + ticks {
                        w.state.lock().unwrap().fault = None;
                    }
                    if t % 4 == 0 {
                        w.record(SEG);
                    }
                    w.tick();
                }
                assert_eq!(w.lost, 0);
                w.gone_since(0)
            });
            let what = format!("{arch_free} free, {actions} actions: {gone:?}");
            assert!(gone.iter().all(|n| *n <= gone[0] + 1), "{what}");
        }
    }
}

/// Anything at all goes wrong for a while: refusals, files that cannot be read, index and write
/// faults, other files, an archive that goes, quarantined files on both disks, sizes that differ.
#[test]
fn after_any_trouble_both_disks_get_free_and_the_archive_is_used() {
    let mut bad = Vec::new();
    for number in 0..12_u64 {
        let mut d = Dice(number.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x0906);
        let which = usize::try_from(number % 4).unwrap();
        let (actions, every) = ([1, 3, 8, 64][which], [8, 4, 2, 2][which]);
        let start = Start {
            hot_free: 8_000 + d.roll(6_000),
            arch_free: 5_000 + d.roll(30_000),
            actions,
            ..SMALL
        };
        let mut w = world(30, 40, &start);
        if d.roll(2) == 0 {
            quarantine(&w.env.arch, 2);
        }
        let hot_q = d.roll(3) == 0;
        if hot_q {
            other_files(&w, -8_192);
            quarantine(&w.env.hot, 2);
        }
        let marker = w.env.arch.join(crate::ARCHIVE_MARKER);
        let saved = std::fs::read(&marker).unwrap();
        for t in 0..140 {
            if t % every == 0 {
                w.record(if d.roll(4) == 0 { 2 * SEG } else { SEG / 2 });
            }
            if d.roll(5) == 0 {
                let a = i64::try_from(d.roll(40)).unwrap();
                let len = i64::try_from(d.roll(30)).unwrap();
                let mut s = w.state.lock().unwrap();
                s.pinned_files = (a..a + len).map(|n| (Tier::Archive, name_of(n))).collect();
                if d.roll(3) == 0 {
                    s.pinned_files
                        .extend((a..a + 8).map(|n| (Tier::Hot, name_of(n))));
                }
                s.pinned.clear();
                for tier in [Tier::Hot, Tier::Archive] {
                    if d.roll(3) == 0 {
                        s.pinned.push((tier, "_quarantine"));
                    }
                }
            }
            if d.roll(5) == 0 {
                for n in 30..w.next {
                    mode(&w, n, if d.roll(5) == 0 { 0 } else { 0o600 });
                }
            }
            {
                let mut f = w.env.index.faults.lock().unwrap();
                f.set_tier = d.roll(12) == 0;
                f.delete = d.roll(16) == 0;
            }
            let op = [
                Op::CreatePart,
                Op::Rename,
                Op::Unlink(Tier::Archive),
                Op::Unlink(Tier::Hot),
            ][usize::try_from(d.roll(4)).unwrap()];
            let nth = count(&w.state, op) + 1 + u32::try_from(d.roll(6)).unwrap();
            w.state.lock().unwrap().fault = (d.roll(4) == 0).then(|| Fault {
                sticky: d.roll(2) == 0,
                ..Fault::once(op, nth)
            });
            if d.roll(20) == 0 {
                if marker.exists() {
                    std::fs::remove_file(&marker).unwrap();
                } else {
                    std::fs::write(&marker, &saved).unwrap();
                }
            }
            let _ = w.lp.tick(young());
        }
        let lost = w.lost;
        if !marker.exists() {
            std::fs::write(&marker, &saved).unwrap();
        }
        {
            let mut s = w.state.lock().unwrap();
            s.fault = None;
            s.pinned.clear();
            s.pinned_files.clear();
            let mut f = w.env.index.faults.lock().unwrap();
            f.set_tier = false;
            f.delete = false;
        }
        for n in 30..w.next {
            mode(&w, n, 0o600);
        }
        let (mut moved, mut hot_ok, mut arch_ok) = (0, None, None);
        for t in 0..200 {
            if t % 8 == 0 && t < 190 {
                w.record(SEG);
            }
            moved += w.tick().moved;
            if w.hot_free() >= 5_000 {
                hot_ok.get_or_insert(t);
            }
            if w.arch_free() >= 25_000 {
                arch_ok.get_or_insert(t);
            }
        }
        let end = (w.hot_free() >= 5_000, w.arch_free() >= 25_000);
        if w.lost > 0
            || hot_ok.is_none_or(|t| t > 40)
            || arch_ok.is_none_or(|t| t > 70)
            || moved == 0
            || end != (true, true)
        {
            bad.push(format!("world {number} actions {actions}: lost {lost}+{} hot {hot_ok:?} arch {arch_ok:?} moved {moved} end {end:?} {} {}", w.lost - lost, w.hot_free(), w.arch_free()));
        }
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// Good quarantined files of the main disk go only if the floor is reached, whatever refuses.
#[test]
fn the_main_disks_quarantine_is_no_vain_price_and_no_obstacle() {
    for files in [2, 5, 9] {
        for refusing in 0..=files {
            for need in [1_i64, 4_096, 4_097, 9_000, 20_000] {
                for actions in [1, 3, 64] {
                    let env = Env::new();
                    quarantine(&env.hot, files);
                    let start = Start {
                        hot_free: 25_000,
                        hot_floor: 25,
                        arch_free: 50_000,
                        actions,
                        ..SMALL
                    };
                    let mut w = World::over(env, &start, 0);
                    // The middle ones refuse.
                    w.state.lock().unwrap().pinned_files = (0..refusing)
                        .map(|i| (Tier::Hot, format!("000000-{:03}.mp4", (i + 1) % files)))
                        .collect();
                    other_files(&w, need);
                    let good = files - refusing;
                    let mut evicted = 0;
                    for _ in 0..60 {
                        evicted += w.tick().quarantine_evicted;
                    }
                    let can = u64::try_from(good).unwrap() * 4_096 >= u64::try_from(need).unwrap();
                    let what = format!(
                        "{files} files, {refusing} refuse, need {need}, {actions} actions: {evicted}"
                    );
                    if can {
                        assert!(w.hot_free() >= 25_000, "{what}");
                    }
                    w.state.lock().unwrap().pinned_files.clear();
                    for _ in 0..40 {
                        w.tick();
                    }
                    let all = u64::try_from(files).unwrap() * 4_096 >= u64::try_from(need).unwrap();
                    if all {
                        assert!(w.hot_free() >= 25_000, "after the repair: {what}");
                    } else {
                        assert_eq!(evicted, 0, "in vain: {what}");
                    }
                }
            }
        }
    }
}
