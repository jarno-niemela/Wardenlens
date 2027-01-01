//! Ticket #906, round 2 of the adversary: quarantine and video that refuse together, files that are
//! repaired and broken in turn, and an archive that comes and goes.

use std::sync::{Arc, Mutex};

use super::super::fault::count;
use super::refusals::other_files;
use super::*;

fn name_of(n: i64) -> String {
    Env::rel("cam-1", n).rsplit('/').next().unwrap().to_owned()
}

fn quarantine_name(n: usize) -> String {
    format!("0000{:02}-{:03}.mp4", n / 60, n % 60)
}

fn quarantined(w: &World) -> usize {
    Env::quarantined(&w.env.hot).len()
}

fn leave_free(w: &World, free: i64) {
    other_files(w, i64::try_from(w.hot_free()).unwrap() - free);
}

fn hot_tries(w: &World) -> u32 {
    count(&w.state, Op::Unlink(Tier::Hot))
}

fn no_archive(env: &Env) {
    std::fs::remove_file(env.arch.join(crate::ARCHIVE_MARKER)).unwrap();
}

struct Heard(Arc<Mutex<Vec<(Tier, usize)>>>);

impl crate::Observer for Heard {
    fn quarantine_eviction(&self, tier: Tier, files: usize) {
        self.0.lock().unwrap().push((tier, files));
    }
}

/// Every quarantined file refuses and the main disk gives up its own video: also in a retry each
/// file is tried once.
#[test]
fn a_quarantined_file_that_refuses_is_tried_once_a_tick() {
    let mut twice = Vec::new();
    for floor in [2, 20, 60] {
        for (actions, files) in [(3, 2_u32), (8, 3), (64, 5), (64, 40)] {
            let env = Env::new();
            for n in 0..30 {
                env.add("cam-1", n, SEG, Tier::Hot);
            }
            quarantine(&env.hot, usize::try_from(files).unwrap());
            no_archive(&env);
            let start = Start {
                hot_cap: 400_000,
                hot_free: 8_500,
                hot_floor: floor,
                arch_free: 50_000,
                actions,
                ..SMALL
            };
            let mut w = World::over(env, &start, 30);
            w.state.lock().unwrap().pinned = vec![(Tier::Hot, "_quarantine")];
            for t in 0..60 {
                w.record(SEG);
                let before = hot_tries(&w);
                let r = w.tick();
                let tries = hot_tries(&w) - before - r.deleted;
                if tries > files {
                    twice.push((floor, actions, files, t, tries, r.deleted));
                }
            }
            assert_eq!(w.lost, 0);
        }
    }
    assert!(twice.is_empty(), "{twice:?}");
}

/// Good files that were never tried stand behind more refusing ones than ten ticks can try.
#[test]
fn a_good_quarantined_file_goes_although_more_refuse_before_it_than_ten_ticks_can_try() {
    let mut out = Vec::new();
    for actions in [1, 3, 8] {
        for refusing in [5, 9, 12, 20, 40] {
            let env = Env::new();
            for n in 0..30 {
                env.add("cam-1", n, SEG, Tier::Hot);
            }
            quarantine(&env.hot, refusing + 1);
            let start = Start {
                hot_cap: 400_000,
                hot_free: 7_000,
                hot_floor: 2,
                arch_cap: 400_000,
                arch_free: 300_000,
                actions,
                ..SMALL
            };
            let mut w = World::over(env, &start, 30);
            w.state.lock().unwrap().pinned_files = (0..refusing)
                .map(|n| (Tier::Hot, quarantine_name(n)))
                .collect();
            let mut gone = None;
            for t in 0..900 {
                leave_free(&w, 7_000);
                w.tick();
                if quarantined(&w) == refusing {
                    gone = Some(t);
                    break;
                }
            }
            out.push((actions, refusing, gone));
        }
    }
    // Ten ticks of first tries, then one retry in 17 with all actions.
    let late = |&(actions, refusing, gone): &(usize, usize, Option<usize>)| {
        gone.is_none_or(|t| t > 10 + 17 * refusing.div_ceil(actions))
    };
    assert!(!out.iter().any(late), "{out:?}");
}

/// Mixtures on the main disk: any of its quarantine and of its video refuses at any time, files are
/// repaired and broken in turn, and the archive comes and goes.
#[test]
fn mixtures_of_refusals_lose_nothing_and_leave_nothing_behind() {
    let mut bad = Vec::new();
    for number in 0..12_u64 {
        let mut d = Dice(number.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x0906_0002);
        let which = usize::try_from(number % 4).unwrap();
        let (actions, every) = ([1, 3, 8, 64][which], [6, 3, 2, 1][which]);
        let env = Env::new();
        for n in 0..60 {
            let tier = if n < 25 { Tier::Archive } else { Tier::Hot };
            env.add("cam-1", n, SEG, tier);
        }
        let files = 1 + usize::try_from(d.roll(4)).unwrap();
        quarantine(&env.hot, files);
        if d.roll(2) == 0 {
            quarantine(&env.arch, 3);
        }
        let start = Start {
            hot_free: 8_000 + d.roll(6_000),
            hot_floor: 5 + u8::try_from(d.roll(15)).unwrap(),
            arch_free: 10_000 + d.roll(20_000),
            actions,
            ..SMALL
        };
        let reserve = d.roll(3) * 3_000;
        let mut w = World::over_with(env, &start, 60, |mut c| {
            c.policy.emergency_reserve_bytes = reserve;
            c
        });
        let heard = Arc::new(Mutex::new(Vec::new()));
        w.lp.set_observer(Box::new(Heard(Arc::clone(&heard))));
        let marker = w.env.arch.join(crate::ARCHIVE_MARKER);
        let saved = std::fs::read(&marker).unwrap();
        let mode = d.roll(3);
        let (mut low, mut evicted) = (0, 0);
        for t in 0..300 {
            let sick = t < 200;
            if t % every == 0 {
                w.record(SEG);
            }
            if sick && d.roll(4) == 0 {
                let mut s = w.state.lock().unwrap();
                s.pinned_files.clear();
                let (first, len) = (d.roll(60), d.roll(12));
                for n in first..first + len {
                    let n = i64::try_from(n).unwrap() + w.next - 60;
                    s.pinned_files.insert((Tier::Hot, name_of(n)));
                }
                for n in 0..files {
                    if d.roll(2) == 0 {
                        s.pinned_files.insert((Tier::Hot, quarantine_name(n)));
                    }
                }
                if d.roll(3) == 0 {
                    s.pinned = vec![(Tier::Archive, "_quarantine")];
                } else {
                    s.pinned.clear();
                }
            }
            if sick && mode > 0 && d.roll(if mode == 1 { 3 } else { 25 }) == 0 {
                if marker.exists() {
                    std::fs::remove_file(&marker).unwrap();
                } else {
                    std::fs::write(&marker, &saved).unwrap();
                }
            }
            if t % 25 == 7 && w.hot_free() > 3_000 {
                other_files(&w, if (t / 25) % 2 == 0 { 1_500 } else { -1_500 });
            }
            if t == 200 {
                let mut s = w.state.lock().unwrap();
                s.pinned_files.clear();
                s.pinned.clear();
                if !marker.exists() {
                    std::fs::write(&marker, &saved).unwrap();
                }
            }
            heard.lock().unwrap().clear();
            let r = w.tick();
            let told: usize = heard.lock().unwrap().iter().map(|(_, n)| n).sum();
            if told != usize::try_from(r.quarantine_evicted).unwrap()
                || heard.lock().unwrap().len() > 2
            {
                bad.push(format!("world {number} tick {t}: told {told}, {r:?}"));
            }
            evicted += r.quarantine_evicted;
            low += u32::from(w.hot_free() < reserve);
        }
        let floor = w.hot_free() >= 1_000 * u64::from(start.hot_floor);
        let line = format!(
            "world {number} actions {actions} mode {mode} lost {} gone {} evicted {evicted} low {low} floor {floor} {} arch {}",
            w.lost,
            w.gone_since(0),
            w.hot_free(),
            w.arch_free()
        );
        if w.lost > 0 || !floor || w.arch_free() < 24_000 {
            bad.push(line);
        }
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

/// A large quarantine of the main disk refuses as a whole. Until it is given up it can take every
/// action (ADR 0005: ten ticks), and later one tick in 17; then the disk gets free again.
#[test]
fn a_large_quarantine_that_refuses_keeps_the_main_disk_from_getting_free_for_ten_ticks_at_most() {
    let mut out = Vec::new();
    for archive in [false, true] {
        for (actions, files) in [(3, 50), (8, 100), (64, 100), (64, 700)] {
            let env = Env::new();
            for n in 0..40 {
                env.add("cam-1", n, SEG, Tier::Hot);
            }
            quarantine(&env.hot, files);
            if !archive {
                no_archive(&env);
            }
            let start = Start {
                hot_cap: 4_000_000,
                hot_free: 80_000,
                hot_floor: 2,
                arch_cap: 1_000_000,
                arch_free: 900_000,
                actions,
                ..SMALL
            };
            let mut w = World::over(env, &start, 40);
            w.state.lock().unwrap().pinned = vec![(Tier::Hot, "_quarantine")];
            let (mut min_free, mut idle) = (u64::MAX, 0);
            for _ in 0..40 {
                w.record(SEG);
                let r = w.tick();
                idle += u32::from(r.moved + r.deleted == 0 && w.hot_free() < 80_000);
                min_free = min_free.min(w.hot_free());
            }
            assert_eq!(quarantined(&w), files);
            out.push((archive, actions, files, idle, min_free));
        }
    }
    // With three and a retry that begins in the ticks of the test: 12.
    let slow = |&(_, _, _, idle, free): &(bool, usize, usize, u32, u64)| idle > 12 || free < 69_000;
    assert!(!out.iter().any(slow), "{out:?}");
}

/// Files that began to fail in different ticks fail for ever, but for the one that failed last. It
/// waits 17 ticks at most for each of the others (ADR 0005).
#[test]
fn a_repaired_segment_waits_at_most_17_ticks_for_each_that_failed_before_it() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |w: &World, n: i64, mode: u32| {
        let file = w.env.hot_file("cam-1", n);
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    let mut out = Vec::new();
    for actions in [1, 3, 8, 64] {
        for failing in [2_i64, 6, 12] {
            let env = Env::new();
            for n in 0..400 {
                env.add("cam-1", n, SEG, Tier::Hot);
            }
            let start = Start {
                hot_cap: 1_000_000,
                hot_free: 19_500,
                hot_floor: 2,
                arch_cap: 1_000_000,
                arch_free: 900_000,
                actions,
                ..SMALL
            };
            let mut w = World::over(env, &start, 400);
            // One in ten: the disk comes to them one after the other.
            for n in 0..failing {
                mode(&w, n * 10, 0);
            }
            let last = (failing - 1) * 10;
            let mut since = 0_i64;
            for t in 0..600 {
                leave_free(&w, 19_500);
                w.tick();
                if since == 0
                    && w.env
                        .find("cam-1", last + 1)
                        .is_none_or(|r| r.tier != Tier::Hot)
                {
                    mode(&w, last, 0o600);
                    since = t;
                }
                if since > 0
                    && w.env
                        .find("cam-1", last)
                        .is_none_or(|r| r.tier != Tier::Hot)
                {
                    out.push((actions, failing, t - since));
                    break;
                }
            }
        }
    }
    assert_eq!(out.len(), 12, "held back: {out:?}");
    assert!(out.iter().all(|(_, n, t)| *t <= 17 * n), "{out:?}");
}
