//! The adversary's round 2 on ticket #900: one camera that cannot be read, reads that fail, both kinds
//! of archive files stuck together, and the refusals mixed with restarts.

use std::os::unix::fs::PermissionsExt;

use super::super::fault::count;
use super::*;

const CAMS: [&str; 4] = ["cam-1", "cam-2", "cam-3", "cam-4"];

fn mode(w: &World, cam: &str, n: i64, mode: u32) {
    let file = w.env.hot_file(cam, n);
    if file.exists() {
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
    }
}

fn cam_of(n: i64) -> &'static str {
    CAMS[usize::try_from(n).unwrap() % CAMS.len()]
}

/// Segments round robin over the cameras: `0..archived` in the archive, then `hot` more.
fn cams_world(archived: i64, hot: i64, start: &Start, reserve: u64) -> World {
    let env = Env::new();
    for n in 0..archived + hot {
        let tier = if n < archived {
            Tier::Archive
        } else {
            Tier::Hot
        };
        env.add(cam_of(n), n, SEG, tier);
    }
    World::over_with(env, start, archived + hot, |mut cfg| {
        cfg.policy.emergency_reserve_bytes = reserve;
        cfg
    })
}

fn record(w: &mut World) -> i64 {
    let n = w.next;
    if w.hot_free() < SEG_U {
        w.lost += 1;
    } else {
        w.env.add(cam_of(n), n, SEG, Tier::Hot);
    }
    w.next += 1;
    n
}

/// The process restarts: everything the loop kept in memory is gone.
fn restart(w: &mut World, start: &Start, reserve: u64) {
    let mut cfg = w.env.cfg().with_max_actions_per_tick(start.actions);
    cfg.policy.hot_min_free = MinFreePercent::new(start.hot_floor).unwrap();
    cfg.policy.archive_min_free = MinFreePercent::new(start.arch_floor).unwrap();
    cfg.policy.emergency_reserve_bytes = reserve;
    let shared = w.state.clone();
    let (mut lp, _) = Storage::open_with(cfg, w.env.index.clone(), w.env.usage.clone(), |fs| {
        FaultFs::new(fs, shared)
    })
    .unwrap();
    lp.reconcile_startup().unwrap();
    w.lp = lp;
}

const WIDE: Start = Start {
    hot: 0,
    hot_cap: 200_000,
    hot_free: 21_000,
    hot_floor: 10,
    archive: 0,
    arch_cap: 430_000,
    arch_free: 300_000,
    arch_floor: 25,
    actions: 8,
};

fn missing(w: &World, from: i64, keep: impl Fn(&str) -> bool) -> Vec<i64> {
    (from..w.next)
        .filter(|n| keep(cam_of(*n)) && w.env.find(cam_of(*n), *n).is_none())
        .collect()
}

#[test]
fn one_unreadable_camera_of_four_costs_the_others_nothing() {
    for (actions, every) in [(1, 4), (3, 2), (8, 1), (64, 1)] {
        let start = Start { actions, ..WIDE };
        let mut w = cams_world(8, 60, &start, 5_000);
        for n in 8..68 {
            if cam_of(n) == "cam-2" {
                mode(&w, "cam-2", n, 0o000);
            }
        }
        for t in 0..160 * every {
            if t % every == 0 {
                let n = record(&mut w);
                if cam_of(n) == "cam-2" {
                    mode(&w, "cam-2", n, 0o000);
                }
            }
            w.tick();
        }
        let gone = missing(&w, 0, |c| c != "cam-2");
        assert_eq!(w.lost, 0);
        assert!(gone.is_empty(), "{actions}: {gone:?}");
    }
}

#[test]
fn quarantine_and_video_stuck_together() {
    for (actions, q, v) in [(1, 15, 15), (3, 40, 40), (8, 100, 100), (8, 300, 300)] {
        let env = Env::new();
        quarantine(&env.arch, q);
        let v = i64::from(v);
        for n in 0..v {
            env.add("cam-9", n, SEG, Tier::Archive);
        }
        for n in v..v + 60 {
            env.add("cam-1", n, SEG, Tier::Hot);
        }
        let start = Start {
            hot_cap: 400_000,
            hot_free: 40_000,
            arch_cap: 3_000_000,
            arch_free: 750_000,
            actions,
            ..WIDE
        };
        let mut w = World::over(env, &start, v + 60);
        w.state.lock().unwrap().pinned =
            vec![(Tier::Archive, "_quarantine"), (Tier::Archive, "cam-9")];
        let mut first = None;
        for t in 0..150 {
            if actions > 2 || t % 2 == 0 {
                w.record(SEG);
            }
            let r = w.tick();
            if r.moved + r.deleted > 0 {
                first.get_or_insert(t);
            }
        }
        assert_eq!(w.lost, 0);
        assert!(
            first.is_some_and(|t| t <= 22),
            "{actions} actions: {first:?}"
        );
    }
}

#[test]
fn reads_that_fail_in_the_middle_of_a_file_do_not_stop_the_recording() {
    for actions in [1, 3, 8, 64] {
        let start = Start { actions, ..WIDE };
        let mut w = cams_world(8, 60, &start, 5_000);
        w.state.lock().unwrap().fault = Some(Fault {
            sticky: true,
            ..Fault::once(Op::Read, 1)
        });
        for t in 0..120 {
            if t % 3 == 0 {
                record(&mut w);
            }
            w.tick();
        }
        assert_eq!(w.lost, 0);
    }
}

#[test]
fn mixed_refusals_restarts_and_a_flapping_archive() {
    let mut bad = Vec::new();
    for number in 0..8_u64 {
        let mut d = Dice(number.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xBEEF);
        let actions = [1, 3, 8, 64][usize::try_from(number % 4).unwrap()];
        let every = [4, 2, 1, 1][usize::try_from(number % 4).unwrap()];
        let archived = i64::try_from(4 + d.roll(60)).unwrap();
        let start = Start {
            actions,
            hot_free: 22_000 + d.roll(10_000),
            arch_free: [5_000, 107_600, 200_000][usize::try_from(d.roll(3)).unwrap()],
            ..WIDE
        };
        let reserve = [5_000, 10_000, 1 << 31][usize::try_from(d.roll(3)).unwrap()];
        let mut w = cams_world(archived, 40, &start, reserve);
        quarantine(&w.env.arch, usize::try_from(d.roll(3) * 10).unwrap());
        let marker = w.env.arch.join(crate::ARCHIVE_MARKER);
        let mut blind: Option<&str> = None;
        let mut history = Vec::new();
        for t in 0..160 {
            if t % every == 0 {
                let n = record(&mut w);
                if blind == Some(cam_of(n)) {
                    mode(&w, cam_of(n), n, 0o000);
                }
            }
            if t % 10 == 0 {
                let kind = d.roll(9);
                let cam = CAMS[usize::try_from(d.roll(4)).unwrap()];
                history.push((t, kind, cam));
                let mut s = w.state.lock().unwrap();
                match kind {
                    0 => s.locked = CAMS.map(|c| (Tier::Archive, c)).to_vec(),
                    1 => s.locked = vec![(Tier::Archive, cam)],
                    2 => s.pinned = vec![(Tier::Archive, cam), (Tier::Archive, "_quarantine")],
                    3 => {
                        drop(s);
                        let nth = count(&w.state, Op::CreatePart) + 1;
                        w.state.lock().unwrap().fault = Some(Fault {
                            sticky: true,
                            ..Fault::once(Op::CreatePart, nth)
                        });
                    }
                    4 => {
                        drop(s);
                        blind = Some(cam);
                        (0..w.next)
                            .filter(|n| cam_of(*n) == cam)
                            .for_each(|n| mode(&w, cam, n, 0o000));
                    }
                    5 => {
                        drop(s);
                        if let Some(cam) = blind.take() {
                            (0..w.next)
                                .filter(|n| cam_of(*n) == cam)
                                .for_each(|n| mode(&w, cam, n, 0o600));
                        }
                    }
                    6 => {
                        drop(s);
                        if marker.exists() {
                            std::fs::remove_file(&marker).unwrap();
                        } else {
                            std::fs::write(&marker, b"").unwrap();
                        }
                    }
                    7 => {
                        drop(s);
                        restart(&mut w, &start, reserve);
                    }
                    _ => {
                        s.locked.clear();
                        s.pinned.clear();
                        s.fault = None;
                    }
                }
            }
            w.tick();
            if w.lost > 0 {
                bad.push(format!("world {number} actions {actions} reserve {reserve} tick {t} blind {blind:?}: {start:?} {history:?}"));
                break;
            }
        }
        if w.lost > 0 {
            continue;
        }
        // All causes are over: it settles, and from then on costs nothing but the archive's oldest.
        w.state.lock().unwrap().locked.clear();
        w.state.lock().unwrap().pinned.clear();
        w.state.lock().unwrap().fault = None;
        std::fs::write(&marker, b"").unwrap();
        (0..w.next).for_each(|n| mode(&w, cam_of(n), n, 0o600));
        for _ in 0..160 {
            w.tick();
        }
        assert!(w.hot_free() >= 20_000, "world {number}: {}", w.hot_free());
        let from = w.next;
        for t in 0..40 * every {
            if t % every == 0 {
                record(&mut w);
            }
            w.tick();
        }
        let gone = missing(&w, from, |_| true);
        assert!(
            gone.is_empty() || w.archived() < 45,
            "world {number}: {gone:?}"
        );
        assert!(w.hot_free() >= 18_000, "world {number}: {}", w.hot_free());
    }
    assert!(bad.is_empty(), "{} worlds:\n{}", bad.len(), bad.join("\n"));
}
