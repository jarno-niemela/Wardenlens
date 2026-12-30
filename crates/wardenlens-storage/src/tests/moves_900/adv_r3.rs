//! The adversary's round 3 on ticket #900: refusals that come and go around the retries.

use super::*;

fn world(pinned: std::ops::Range<i64>, hot: i64, start: &Start, reserve: u64) -> World {
    let env = Env::new();
    for n in 0..30 {
        env.add(
            if pinned.contains(&n) {
                "cam-9"
            } else {
                "cam-1"
            },
            n,
            SEG,
            Tier::Archive,
        );
    }
    for n in 30..30 + hot {
        env.add("cam-1", n, SEG, Tier::Hot);
    }
    let w = World::over_with(env, start, 30 + hot, |mut cfg| {
        cfg.policy.emergency_reserve_bytes = reserve;
        cfg
    });
    w.state.lock().unwrap().pinned = vec![(Tier::Archive, "cam-9")];
    w
}

/// A video file that refused, and quarantined files that can go: a retry must take the quarantine.
#[test]
fn a_retry_does_not_delete_video_before_quarantined_files() {
    let env = Env::new();
    for n in 0..30 {
        env.add(
            if n == 0 { "cam-9" } else { "cam-1" },
            n,
            SEG,
            Tier::Archive,
        );
    }
    let start = Start {
        hot_free: 50_000,
        arch_cap: 100_000,
        arch_free: 24_000,
        actions: 8,
        ..SMALL
    };
    let mut w = World::over(env, &start, 30);
    w.state.lock().unwrap().pinned = vec![(Tier::Archive, "cam-9")];
    for _ in 0..17 {
        w.tick();
    }
    w.state.lock().unwrap().pinned.clear();
    quarantine(&w.env.arch, 2);
    let r = w.tick();
    assert_eq!(r.deleted, 0, "video went before the quarantine: {r:?}");
}

#[test]
fn a_flapping_archive_with_refusals_on_both_disks() {
    let mut bad = Vec::new();
    for number in 0..8_u64 {
        let mut d = Dice(number.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x33);
        let actions = [1, 3, 8, 64][usize::try_from(number % 4).unwrap()];
        let every = [5, 3, 1, 1][usize::try_from(number % 4).unwrap()];
        let start = Start {
            hot_cap: 120_000,
            hot_free: 14_000,
            hot_floor: 10,
            arch_free: d.roll(30_000),
            actions,
            ..SMALL
        };
        let refusing = i64::try_from(d.roll(20)).unwrap();
        let mut w = world(0..refusing, 60, &start, 5_000);
        for n in 0..8 {
            let rel = Env::rel("cam-1", 30 + n * 2);
            w.state
                .lock()
                .unwrap()
                .pinned_files
                .insert((Tier::Hot, rel.rsplit('/').next().unwrap().to_owned()));
        }
        for t in 0..150 {
            if t % every == 0 {
                w.record(SEG);
            }
            let mut s = w.env.usage.arch_script.lock().unwrap();
            s.clear();
            for _ in 0..12 {
                s.push_back(d.roll(3) > 0);
            }
            drop(s);
            w.tick();
        }
        if w.lost > 0 {
            bad.push((number, actions, w.lost));
        }
        w.env.usage.arch_script.lock().unwrap().clear();
        w.state.lock().unwrap().pinned.clear();
        w.state.lock().unwrap().pinned_files.clear();
        for _ in 0..200 {
            w.tick();
        }
        if w.hot_free() < 12_000 || w.arch_free() < 25_000 {
            bad.push((number, actions, 1000));
        }
    }
    assert!(bad.is_empty(), "{bad:?}");
}

/// Once nothing refuses any more, the archive takes video again.
#[test]
fn an_archive_whose_refusals_are_over_is_not_given_up_for_ever() {
    let mut all = Vec::new();
    for actions in [8, 64] {
        for refusing in [6, 8, 12] {
            let start = Start {
                hot_free: 6_000,
                arch_free: 1_000,
                actions,
                ..SMALL
            };
            let mut w = world(0..refusing, 30, &start, 0);
            for t in 0..90 {
                if t % 2 == 0 && (actions > 1 || t % 4 == 0) {
                    w.record(SEG);
                }
                w.tick();
            }
            w.state.lock().unwrap().pinned.clear();
            let mut moved = 0;
            for t in 0..160 {
                if t % 10 == 0 {
                    w.record(SEG);
                }
                moved += w.tick().moved;
            }
            if moved == 0 {
                all.push((actions, refusing));
            }
        }
    }
    assert!(all.is_empty(), "never used again: {all:?}");
}
