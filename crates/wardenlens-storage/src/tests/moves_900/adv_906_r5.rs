//! Ticket #906, round 5 of the adversary: everything older than some moment refuses, quarantined
//! files and video as one block, with good video behind it, and a part of the video refuses beside
//! a quarantine that hides good files. There is no archive.

use super::*;

fn file_name(n: usize) -> String {
    format!("0000{:02}-{:03}.mp4", n / 60, n % 60)
}

fn segment_name(n: i64) -> String {
    Env::rel("cam-1", n).rsplit('/').next().unwrap().to_owned()
}

/// `files` quarantined files and the oldest `video` of the segments refuse, the next 100 and all
/// that is recorded are good. The disk is at its floor and has room for `room` ticks of `per`
/// segments. Returns the tick of the first deletion of video, and how many segments did not fit.
fn old_block(
    (actions, files, video): (usize, usize, i64),
    per: u64,
    room: u64,
) -> (Option<usize>, u32) {
    let env = Env::new();
    for n in 0..video + 100 {
        env.add("cam-1", n, SEG, Tier::Hot);
    }
    quarantine(&env.hot, files);
    std::fs::remove_file(env.arch.join(crate::ARCHIVE_MARKER)).unwrap();
    let free = room * per * 1_000 + 500;
    let cap = du(&env.hot) + free + 50_000;
    let start = Start {
        hot_cap: cap,
        hot_free: free,
        hot_floor: u8::try_from((free * 100).div_ceil(cap)).unwrap(),
        actions,
        arch_free: 50_000,
        ..SMALL
    };
    let mut w = World::over_with(env, &start, video + 100, |mut cfg| {
        cfg.policy.emergency_reserve_bytes = free / 4;
        cfg
    });
    {
        let mut state = w.state.lock().unwrap();
        state.pinned = vec![(Tier::Hot, "_quarantine")];
        state.pinned_files = (0..video).map(|n| (Tier::Hot, segment_name(n))).collect();
    }
    let mut first = None;
    for t in 0..60 {
        for _ in 0..per {
            w.record(SEG);
        }
        if w.tick().deleted > 0 {
            first.get_or_insert(t);
        }
    }
    (first, w.lost)
}

/// The default number of actions, with a quarantine of ten ticks of tries.
#[test]
fn good_video_behind_an_old_block_that_refuses_is_reached_in_twenty_ticks() {
    let (first, lost) = old_block((64, 640, 200), 4, 20);
    assert_eq!(lost, 0);
    assert!(first.is_some_and(|t| t < 20), "{first:?}");
}

/// Every fourth segment refuses, and 60 good quarantined files are behind the ones that refuse.
#[test]
fn good_files_behind_a_quarantine_that_refuses_are_all_used_in_the_end() {
    for (actions, refusing) in [(8, 80), (64, 640)] {
        let env = Env::new();
        for n in 0..150 {
            env.add("cam-1", n, SEG, Tier::Hot);
        }
        quarantine(&env.hot, refusing + 60);
        std::fs::remove_file(env.arch.join(crate::ARCHIVE_MARKER)).unwrap();
        let start = Start {
            hot_cap: 900_000 + 4_096 * u64::try_from(refusing).unwrap(),
            hot_free: 50_000,
            hot_floor: 6,
            arch_free: 50_000,
            actions,
            ..SMALL
        };
        let mut w = World::over_with(env, &start, 150, |mut cfg| {
            cfg.policy.emergency_reserve_bytes = 40_000;
            cfg
        });
        {
            let files = (0..refusing).map(|n| (Tier::Hot, file_name(n)));
            let video = (0..1_000).step_by(4).map(|n| (Tier::Hot, segment_name(n)));
            w.state.lock().unwrap().pinned_files = files.chain(video).collect();
        }
        for _ in 0..600 {
            w.record(SEG);
            w.tick();
        }
        assert_eq!(w.lost, 0, "{actions} actions");
        let left = Env::quarantined(&w.env.hot).len();
        assert_eq!(left, refusing, "{actions} actions: good files are left");
    }
}
