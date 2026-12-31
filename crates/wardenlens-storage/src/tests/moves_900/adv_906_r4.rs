//! Ticket #906, round 4 of the adversary: a camera's folder and the older quarantined files refuse
//! together, and a repaired quarantine beside a rolling buffer that has nothing to give up. The
//! emergency reserve is in force, as it always is in the program.

use super::*;

const RESERVE: u64 = 40_000;

fn file_name(n: usize) -> String {
    format!("0000{:02}-{:03}.mp4", n / 60, n % 60)
}

fn segment_name(n: i64) -> String {
    Env::rel("cam-1", n).rsplit('/').next().unwrap().to_owned()
}

/// One of `part` segments of the main disk refuses, and `refusing` quarantined files that are older
/// than 60 good ones. One segment is recorded in each of 240 ticks. Returns how many did not fit,
/// and when the first quarantined file went.
fn folder_refuses(actions: usize, refusing: usize, part: usize) -> (u32, Option<usize>) {
    let env = Env::new();
    for n in 0..150 {
        let tier = if n < 30 { Tier::Archive } else { Tier::Hot };
        env.add("cam-1", n, SEG, tier);
    }
    quarantine(&env.hot, refusing + 60);
    let start = Start {
        hot_cap: 900_000 + 4_096 * u64::try_from(refusing).unwrap(),
        hot_free: 50_000,
        hot_floor: 6,
        actions,
        ..SMALL
    };
    let mut w = World::over_with(env, &start, 150, |mut cfg| {
        cfg.policy.emergency_reserve_bytes = RESERVE;
        cfg
    });
    {
        let files = (0..refusing).map(|n| (Tier::Hot, file_name(n)));
        let video = (30..600)
            .step_by(part)
            .map(|n| (Tier::Hot, segment_name(n)));
        w.state.lock().unwrap().pinned_files = files.chain(video).collect();
    }
    let mut first = None;
    for t in 0..240 {
        w.record(SEG);
        if w.tick().quarantine_evicted > 0 {
            first.get_or_insert(t);
        }
    }
    (w.lost, first)
}

/// The 60 good quarantined files are enough for all that is recorded.
#[test]
fn good_quarantined_files_go_before_the_disk_is_full_although_all_video_refuses() {
    let (lost, first) = folder_refuses(3, 30, 1);
    assert_eq!(lost, 0, "the first good file went at tick {first:?}");
}

#[test]
fn with_half_of_the_video_good_nothing_is_lost_while_the_older_quarantine_refuses() {
    for (actions, refusing) in [(3, 30), (8, 64)] {
        let (lost, first) = folder_refuses(actions, refusing, 2);
        assert_eq!(lost, 0, "{actions} actions, first {first:?}");
    }
}

/// The quarantine was given up and is repaired, and nothing is recorded any more. The floor is in
/// reach only by its files.
#[test]
fn a_repaired_quarantine_restores_the_floor_although_nothing_is_recorded() {
    let stuck: Vec<_> = [2, 8, 64]
        .into_iter()
        .filter_map(|actions| {
            let env = Env::new();
            env.add("cam-1", 0, SEG, Tier::Hot);
            let files = 11 * actions + 5;
            quarantine(&env.hot, files);
            std::fs::remove_file(env.arch.join(crate::ARCHIVE_MARKER)).unwrap();
            let bytes = 4_096 * u64::try_from(files).unwrap();
            let start = Start {
                hot_cap: (38_500 + bytes / 2) * 10 / 4,
                hot_free: 8_500,
                hot_floor: 40,
                arch_free: 50_000,
                actions,
                ..SMALL
            };
            let mut w = World::over_with(env, &start, 1, |mut cfg| {
                cfg.policy.emergency_reserve_bytes = 8_000;
                cfg
            });
            w.state.lock().unwrap().pinned = vec![(Tier::Hot, "_quarantine")];
            for _ in 0..60 {
                w.tick();
            }
            w.state.lock().unwrap().pinned.clear();
            let floor = w.hot_cap * 4 / 10;
            let restored = (0..300).any(|_| {
                w.tick();
                w.hot_free() >= floor
            });
            let left = Env::quarantined(&w.env.hot).len();
            (!restored).then_some((actions, left, w.hot_free(), floor))
        })
        .collect();
    assert!(
        stuck.is_empty(),
        "(actions, files left, free, floor): {stuck:?}"
    );
}
