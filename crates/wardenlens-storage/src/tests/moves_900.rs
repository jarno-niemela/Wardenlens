//! Ticket #900: a large archive deletion must not hold up the moves (ADR 0005 section 6, "Order in
//! one tick"). Every test runs the real loop on temporary directories over many ticks.

use std::collections::BTreeSet;

use wardenlens_core::storage::{MinFreePercent, SegmentIndex, Tier};
use wardenlens_core::time::Timestamp;

use super::fault::{Fault, FaultFs, Op, Shared};
use super::support::{Env, FakeUsage, T0, TestIndex, du, put};
use crate::{Storage, StorageLoop, TickReport};

const SEG: usize = 1000;
const SEG_U: u64 = 1000;

/// A clock at which no segment is aged.
fn young() -> Timestamp {
    Timestamp::from_unix_millis(T0)
}

struct World {
    env: Env,
    lp: StorageLoop<TestIndex, FaultFs, FakeUsage>,
    state: Shared,
    hot_cap: u64,
    arch_cap: u64,
    /// The next segment number; the numbers are the order in time.
    next: i64,
    /// Segments that did not fit on the main disk: the recording stopped.
    lost: u32,
}

/// What a world starts with. `free` is what is left on the disk once the video is there.
#[derive(Debug)]
struct Start {
    hot: usize,
    hot_cap: u64,
    hot_free: u64,
    hot_floor: u8,
    archive: usize,
    arch_cap: u64,
    arch_free: u64,
    arch_floor: u8,
    actions: usize,
}

impl World {
    /// The archive holds the oldest segments, the main disk the newer ones, of `SEG` bytes each.
    fn new(s: &Start) -> Self {
        let env = Env::new();
        let mut next = 0_i64;
        for (n, tier) in [(s.archive, Tier::Archive), (s.hot, Tier::Hot)] {
            for _ in 0..n {
                env.add("cam-1", next, SEG, tier);
                next += 1;
            }
        }
        Self::over(env, s, next)
    }

    fn over(env: Env, s: &Start, next: i64) -> Self {
        Self::over_with(env, s, next, |cfg| cfg)
    }

    fn over_with(
        env: Env,
        s: &Start,
        next: i64,
        change: impl FnOnce(crate::StorageConfig) -> crate::StorageConfig,
    ) -> Self {
        // Other files take the rest of each disk.
        for (root, cap, free) in [
            (&env.hot, s.hot_cap, s.hot_free),
            (&env.arch, s.arch_cap, s.arch_free),
        ] {
            let other = cap - free - du(root);
            std::fs::write(
                root.join("other"),
                vec![0_u8; usize::try_from(other).unwrap()],
            )
            .unwrap();
        }
        env.set_cap("hot", s.hot_cap);
        env.set_cap("arch", s.arch_cap);
        let mut cfg = env.cfg().with_max_actions_per_tick(s.actions);
        cfg.policy.hot_min_free = MinFreePercent::new(s.hot_floor).unwrap();
        cfg.policy.archive_min_free = MinFreePercent::new(s.arch_floor).unwrap();
        let state = Shared::default();
        let shared = state.clone();
        let (lp, _) = Storage::open_with(change(cfg), env.index.clone(), env.usage.clone(), |fs| {
            FaultFs::new(fs, shared)
        })
        .unwrap();
        Self {
            env,
            lp,
            state,
            hot_cap: s.hot_cap,
            arch_cap: s.arch_cap,
            next,
            lost: 0,
        }
    }

    fn hot_free(&self) -> u64 {
        self.hot_cap - du(&self.env.hot)
    }

    fn arch_free(&self) -> u64 {
        self.arch_cap - du(&self.env.arch)
    }

    fn record(&mut self, bytes: usize) {
        if self.hot_free() < bytes as u64 {
            self.lost += 1;
        } else {
            self.env.add("cam-1", self.next, bytes, Tier::Hot);
        }
        self.next += 1;
    }

    fn tick(&mut self) -> TickReport {
        self.lp.tick(young()).unwrap()
    }

    fn archived(&self) -> u64 {
        self.env.index.bytes_by_tier().unwrap().archive.segments
    }

    /// The numbers of the segments in the archive.
    fn archived_numbers(&self) -> BTreeSet<i64> {
        let rows = self.env.rows_of("cam-1").into_iter();
        rows.filter(|r| r.tier == Tier::Archive)
            .map(|r| (r.record.started_at_ms.as_i64() - T0) / 60_000)
            .collect()
    }

    /// How many segments from number `first` on are gone, those that never fitted included.
    fn gone_since(&self, first: i64) -> usize {
        let rows = self.env.rows_of("cam-1");
        let left = rows
            .iter()
            .filter(|r| (r.record.started_at_ms.as_i64() - T0) / 60_000 >= first);
        usize::try_from(self.next - first).unwrap() - left.count()
    }

    /// Whether every archived segment is older than every one on the main disk, and nothing was
    /// lost between the oldest that is left and the newest.
    fn check_order(&self) {
        let rows = self.env.rows_of("cam-1");
        let n = |r: &wardenlens_core::storage::IndexedSegment| {
            (r.record.started_at_ms.as_i64() - T0) / 60_000
        };
        let archived: Vec<i64> = rows
            .iter()
            .filter(|r| r.tier == Tier::Archive)
            .map(n)
            .collect();
        let hot: Vec<i64> = rows.iter().filter(|r| r.tier == Tier::Hot).map(n).collect();
        if let (Some(a), Some(h)) = (archived.last(), hot.first()) {
            assert!(a < h, "archived {a} is newer than {h} on the main disk");
        }
        let all: BTreeSet<i64> = rows.iter().map(n).collect();
        let (first, last) = (*all.first().unwrap(), *all.last().unwrap());
        assert_eq!(
            i64::try_from(all.len()).unwrap(),
            last - first + 1,
            "a hole: newer video went before older video"
        );
    }
}

/// The scenario of the ticket, 1:200: the archive's floor goes from 25 to 90 %, so 277 of its 320
/// segments have to go, 4 actions a tick, one new segment a tick, and the main disk starts at its
/// floor with room for 12 more segments.
const RAISED: Start = Start {
    hot: 40,
    hot_cap: 200_000,
    hot_free: 12_000,
    hot_floor: 5,
    archive: 320,
    arch_cap: 430_000,
    arch_free: 110_000,
    arch_floor: 90,
    actions: 4,
};

#[test]
fn a_raised_archive_floor_never_holds_up_the_moves_and_still_reaches_its_goal() {
    let mut w = World::new(&RAISED);
    let (mut first_move, mut min_free, mut arch_free) = (None, u64::MAX, w.arch_free());
    for t in 0..170 {
        w.record(SEG);
        let r = w.tick();
        if r.moved > 0 {
            first_move.get_or_insert(t);
        }
        min_free = min_free.min(w.hot_free());
        assert!(
            w.arch_free() >= arch_free.min(387_000),
            "tick {t}: a move made the archive fuller below its floor"
        );
        arch_free = w.arch_free();
        w.check_order();
    }
    assert_eq!(w.lost, 0, "the main disk was full");
    assert!(
        first_move.unwrap() <= 3,
        "first move in tick {first_move:?}"
    );
    assert!(min_free >= 10_000, "the main disk fell to {min_free}");
    assert!(arch_free >= 387_000, "the archive never reached its floor");
}

#[test]
fn one_action_a_tick_is_enough_for_the_moves() {
    let mut w = World::new(&Start {
        actions: 1,
        ..RAISED
    });
    let mut min_free = u64::MAX;
    let before = w.archived();
    for t in 0..240 {
        // Each segment costs two actions (one deletion, one move): one in three ticks.
        if t % 3 == 0 {
            w.record(SEG);
        }
        w.tick();
        min_free = min_free.min(w.hot_free());
        w.check_order();
    }
    assert_eq!(w.lost, 0);
    assert!(min_free >= 9_000, "the main disk fell to {min_free}");
    assert!(
        w.arch_free() > 110_000,
        "the spare actions go to the archive"
    );
    assert!(w.archived() < before);
}

#[test]
fn a_segment_that_needs_more_deletions_than_a_tick_allows_is_moved_over_several_ticks() {
    let mut w = World::new(&Start {
        hot: 0,
        actions: 2,
        ..RAISED
    });
    let (mut moved, mut min_free) = (0, u64::MAX);
    let start = w.arch_free();
    for t in 0..150 {
        // Five deletions and a move: three ticks.
        if t % 5 == 0 {
            w.record(5 * SEG);
        }
        moved += w.tick().moved;
        min_free = min_free.min(w.hot_free());
        assert!(w.arch_free() >= start, "tick {t}: the archive got fuller");
        w.check_order();
    }
    assert_eq!(w.lost, 0);
    assert!(moved >= 27, "only {moved} moved");
    assert!(min_free >= 2_000, "the main disk fell to {min_free}");
}

#[test]
fn a_failing_move_costs_one_segments_room_until_it_succeeds() {
    // At its floor, and far below it, where its own deletions go on in the ticks without a move.
    for (arch_free, arch_floor) in [(107_500, 25), (110_000, 90)] {
        let mut w = World::new(&Start {
            arch_free,
            arch_floor,
            hot_free: 5_000,
            actions: 8,
            ..RAISED
        });
        w.state.lock().unwrap().fault = Some(Fault {
            sticky: true,
            ..Fault::once(Op::CreatePart, 1)
        });
        for t in 0..12 {
            w.record(SEG);
            let r = w.tick();
            assert_eq!(r.moved, 0);
            if arch_floor == 25 {
                assert!(w.archived() >= 319, "tick {t}: {} left", w.archived());
            }
        }
        assert_eq!(
            w.lost, 0,
            "without an archive the main disk's own video goes"
        );
        w.state.lock().unwrap().fault = None;
        let mut moved = 0;
        for _ in 0..6 {
            w.record(SEG);
            w.record(SEG);
            moved += w.tick().moved;
        }
        assert!(moved > 0, "the moves come back");
    }
}

#[test]
fn a_larger_segment_after_a_failed_move_costs_only_the_difference() {
    let env = Env::new();
    for n in 0..20 {
        env.add("cam-1", n, SEG, Tier::Archive);
    }
    for (n, kilo) in [(20, 1), (21, 3), (22, 2)] {
        env.add("cam-1", n, kilo * SEG, Tier::Hot);
    }
    let mut w = World::over(
        env,
        &Start {
            hot: 3,
            hot_cap: 100_000,
            hot_free: 1_000,
            hot_floor: 5,
            archive: 20,
            arch_cap: 100_000,
            arch_free: 10_000,
            arch_floor: 25,
            actions: 64,
        },
        23,
    );
    w.state.lock().unwrap().fault = Some(Fault {
        sticky: true,
        ..Fault::once(Op::CreatePart, 1)
    });
    let r = w.tick();
    assert_eq!(r.archive_failures, 3, "{r:?}");
    assert_eq!(w.archived(), 17, "the largest of the three, not their sum");
}

#[test]
fn an_archive_smaller_than_the_demand_loses_its_oldest_and_never_newer_video() {
    let mut w = World::new(&Start {
        hot: 60,
        hot_cap: 100_000,
        hot_free: 5_000,
        hot_floor: 25,
        archive: 5,
        arch_cap: 10_000,
        arch_free: 4_000,
        arch_floor: 25,
        actions: 64,
    });
    let r = w.tick();
    // 21 segments leave the main disk; the archive keeps the newest of them.
    assert_eq!(r.moved, 21, "{r:?}");
    assert_eq!(w.hot_free(), 26_000);
    assert_eq!(w.archived(), 6);
    assert_eq!(r.deleted, 20, "not one more than needed: {r:?}");
    w.check_order();
    for _ in 0..10 {
        w.record(SEG);
        w.tick();
        w.check_order();
    }
    assert!(w.hot_free() >= 25_000);
}

fn pinned_world(pinned: usize, free: usize, actions: usize) -> World {
    let env = Env::new();
    for n in 0..pinned {
        env.add("cam-9", i64::try_from(n).unwrap(), SEG, Tier::Archive);
    }
    let mut next = i64::try_from(pinned).unwrap();
    for (n, tier) in [(free, Tier::Archive), (20, Tier::Hot)] {
        for _ in 0..n {
            env.add("cam-1", next, SEG, tier);
            next += 1;
        }
    }
    let w = World::over(
        env,
        &Start {
            hot: 20,
            hot_cap: 100_000,
            hot_free: 10_000,
            hot_floor: 10,
            archive: pinned + free,
            arch_cap: 400_000,
            arch_free: 100_000,
            arch_floor: 25,
            actions,
        },
        next,
    );
    w.state.lock().unwrap().pinned = vec![(Tier::Archive, "cam-9")];
    w
}

#[test]
fn files_that_cannot_be_deleted_are_skipped_until_a_rare_retry() {
    let mut w = pinned_world(70, 100, 8);
    let (mut failed, mut moved, mut min_free) = (0, 0, u64::MAX);
    for t in 0..80 {
        if t % 2 == 0 {
            w.record(SEG);
        }
        let r = w.tick();
        failed += r.delete_failed;
        if t >= 10 {
            moved += r.moved;
        }
        min_free = min_free.min(w.hot_free());
    }
    assert_eq!(w.lost, 0);
    assert!(moved >= 30, "only {moved} moved");
    // 70 first tries, then at most one tick's worth in 16.
    assert!((71..=70 + 5 * 8).contains(&failed), "{failed} failed tries");
    assert!(min_free > 0);
    // The retry finds them once they can go.
    w.state.lock().unwrap().pinned.clear();
    for _ in 0..60 {
        w.record(SEG);
        w.tick();
    }
    assert!(w.env.rows_of("cam-9").len() < 70, "never tried again");
}

#[test]
fn an_archive_that_deletes_nothing_does_not_fill_the_main_disk() {
    let mut w = pinned_world(60, 0, 2);
    for t in 0..70 {
        if t % 2 == 0 {
            w.record(SEG);
        }
        w.tick();
    }
    assert_eq!(w.lost, 0, "the main disk was full");
    assert_eq!(w.env.rows_of("cam-9").len(), 60);
    // When deletions work again, so do the moves.
    w.state.lock().unwrap().pinned.clear();
    let mut moved = 0;
    for t in 0..60 {
        if t % 2 == 0 {
            w.record(SEG);
        }
        moved += w.tick().moved;
    }
    assert_eq!(w.lost, 0);
    assert!(moved >= 15, "only {moved} moved");
}

/// `n` quarantined files on `root`, a whole block each (they count by allocated size).
fn quarantine(root: &std::path::Path, n: usize) {
    for i in 0..n {
        put(
            root,
            &format!(
                "_quarantine/cam-2/2020-01-01/0000{:02}-{:03}.mp4",
                i / 60,
                i % 60
            ),
            &vec![7_u8; 4096],
        );
    }
}

#[test]
fn quarantined_files_of_the_archive_wait_for_the_moves_and_go_before_video() {
    let env = Env::new();
    for n in 0..10 {
        env.add("cam-1", n, SEG, Tier::Archive);
    }
    for n in 10..50 {
        env.add("cam-1", n, SEG, Tier::Hot);
    }
    quarantine(&env.arch, 60);
    let mut w = World::over(
        env,
        &Start {
            hot: 40,
            hot_cap: 200_000,
            hot_free: 9_000,
            hot_floor: 5,
            archive: 10,
            arch_cap: 430_000,
            arch_free: 110_000,
            arch_floor: 70,
            actions: 4,
        },
        50,
    );
    let r = w.tick();
    // One file makes room for a move, and the move comes at once; none is held up by the rest.
    assert_eq!((r.moved, r.quarantine_evicted), (2, 2), "{r:?}");
    let mut moved = 0;
    for _ in 0..10 {
        w.record(SEG);
        let r = w.tick();
        moved += r.moved;
        assert_eq!(r.deleted, 0, "video went before the quarantine: {r:?}");
    }
    assert!(moved >= 8, "only {moved} moved");
    assert!(w.hot_free() >= 9_000);
}

#[test]
fn quarantined_files_that_cannot_be_deleted_do_not_use_up_the_ticks() {
    for tier in [Tier::Archive, Tier::Hot] {
        let env = Env::new();
        for n in 0..100 {
            env.add("cam-1", n, SEG, Tier::Archive);
        }
        for n in 100..140 {
            env.add("cam-1", n, SEG, Tier::Hot);
        }
        quarantine(
            if tier == Tier::Hot {
                &env.hot
            } else {
                &env.arch
            },
            30,
        );
        let mut w = World::over(
            env,
            &Start {
                hot: 40,
                hot_cap: 400_000,
                hot_free: 20_000,
                hot_floor: 5,
                archive: 100,
                arch_cap: 430_000,
                arch_free: 107_500,
                arch_floor: 25,
                actions: 4,
            },
            140,
        );
        w.state.lock().unwrap().pinned = vec![(tier, "_quarantine")];
        let mut late_moves = 0;
        for t in 0..60 {
            w.record(SEG);
            let r = w.tick();
            if t >= 10 {
                late_moves += r.moved;
            }
        }
        assert_eq!(w.lost, 0, "{tier:?}");
        assert!(late_moves >= 40, "{tier:?}: only {late_moves} moved");
        assert!(w.hot_free() + SEG_U * 20 >= 20_000);
    }
}

#[test]
fn a_segment_whose_move_failed_is_not_deleted_in_its_place_in_the_archive() {
    // The archive can hold 7 and must pass 21 on: the plan moves segment 5 and deletes it later.
    let mut w = World::new(&Start {
        hot: 60,
        hot_cap: 100_000,
        hot_free: 5_000,
        hot_floor: 25,
        archive: 5,
        arch_cap: 10_000,
        arch_free: 4_000,
        arch_floor: 25,
        actions: 64,
    });
    w.state.lock().unwrap().fault = Some(Fault::once(Op::CreatePart, 1));
    let r = w.tick();
    assert_eq!((r.archive_failures, r.moved), (1, 20), "{r:?}");
    assert_eq!(w.env.find("cam-1", 5).unwrap().tier, Tier::Hot);
    assert!(w.env.hot_file("cam-1", 5).exists());
}

#[test]
fn a_file_that_cannot_be_deleted_from_the_main_disk_is_replaced_by_the_next() {
    // No archive; the 30 oldest cannot be deleted.
    let env = Env::new();
    for n in 0..30 {
        env.add("cam-9", n, SEG, Tier::Hot);
    }
    for n in 30..60 {
        env.add("cam-1", n, SEG, Tier::Hot);
    }
    let mut w = World::over(
        env,
        &Start {
            hot: 60,
            hot_cap: 200_000,
            hot_free: 12_000,
            hot_floor: 5,
            archive: 0,
            arch_cap: 100_000,
            arch_free: 100_000,
            arch_floor: 25,
            actions: 8,
        },
        60,
    );
    std::fs::remove_file(w.env.arch.join(crate::ARCHIVE_MARKER)).unwrap();
    w.state.lock().unwrap().pinned = vec![(Tier::Hot, "cam-9")];
    let mut failed = 0;
    for _ in 0..40 {
        w.record(SEG);
        failed += w.tick().delete_failed;
    }
    assert_eq!(w.lost, 0);
    assert!(w.hot_free() >= 10_000);
    assert!((30..=30 + 2 * 8).contains(&failed), "{failed} failed tries");
}

#[test]
fn a_video_file_in_use_by_the_index_only_is_not_counted_as_undeletable() {
    // The index refuses: that says nothing about the files, and they go once it works again. Until
    // then a tick tries one deletion there, not more.
    let mut w = World::new(&Start { hot: 0, ..RAISED });
    w.env.index.faults.lock().unwrap().delete = true;
    let r = w.tick();
    assert_eq!((r.index_errors, r.deleted), (1, 0), "{r:?}");
    w.env.index.faults.lock().unwrap().delete = false;
    let r = w.tick();
    assert_eq!(r.deleted, 4, "{r:?}");
    assert!(w.env.find("cam-1", 0).is_none(), "the oldest first");
}

/// A small generator, so a failing world is found again by its number.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, below: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % below
    }
}

/// Random disks, floors, segment sizes and actions per tick; in every second world the archive also
/// goes away and fails now and then. Rules that must hold in every tick: the archive deletes its
/// oldest first; what is archived is older
/// than what is not, the archive never gets fuller below its floor, and with a sound archive
/// nothing goes before something older. At the end both floors hold.
#[test]
fn random_histories_keep_the_order_and_the_floors() {
    let (mut passed_through, mut ordered) = (0, 0);
    for number in 0..20_u64 {
        let mut d = Dice(number.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let sound = number % 2 == 0;
        let env = Env::new();
        let size = |d: &mut Dice| usize::try_from(200 + d.roll(1800)).unwrap();
        let (archived, on_hot) = (d.roll(25), 5 + d.roll(25));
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
            hot_cap: 200_000,
            hot_free: 4_000 + d.roll(20_000),
            hot_floor: 5,
            archive: 0,
            arch_cap: 100_000,
            arch_free: d.roll(40_000),
            arch_floor: u8::try_from(d.roll(40)).unwrap(),
            actions: [1, 3, 8, 64][usize::try_from(d.roll(4)).unwrap()],
        };
        let floor = 1000 * u64::from(start.arch_floor);
        let mut w = World::over(env, &start, i64::try_from(archived + on_hot).unwrap());
        let marker = w.env.arch.join(crate::ARCHIVE_MARKER);
        // The archive cannot take a segment without going below its floor: other files fill it, and
        // the main disk has to delete newer video.
        let mut cramped = false;
        for t in 0..40 {
            if d.roll(3) == 0 {
                w.record(size(&mut d));
            }
            if !sound {
                let _ = std::fs::write(&marker, b"");
                w.state.lock().unwrap().fault = None;
                match d.roll(6) {
                    0 => std::fs::remove_file(&marker).unwrap(),
                    1 => {
                        let nth = super::fault::count(&w.state, Op::CreatePart) + 1;
                        w.state.lock().unwrap().fault = Some(Fault {
                            sticky: d.roll(2) == 0,
                            ..Fault::once(Op::CreatePart, nth)
                        });
                    }
                    _ => {}
                }
            }
            let before = w.arch_free();
            let video = w.env.index.bytes_by_tier().unwrap().archive.bytes;
            cramped |= before + video < floor + 2_000;
            let archived = w.archived_numbers();
            let r = w.tick();
            let kept = w.archived_numbers();
            let gone = archived.difference(&kept).max();
            assert!(
                gone.is_none_or(|g| archived.intersection(&kept).all(|k| g < k)),
                "world {number} tick {t}: {gone:?} was deleted before older archived video"
            );
            if sound {
                assert!(
                    w.arch_free() >= floor.min(before),
                    "world {number} tick {t}: {r:?}"
                );
                if r.moved > 0 && r.archive_full {
                    passed_through += 1;
                }
                if w.lost == 0 && !cramped {
                    w.check_order();
                }
            }
        }
        ordered += u32::from(sound && w.lost == 0 && !cramped);
        let _ = std::fs::write(&marker, b"");
        w.state.lock().unwrap().fault = None;
        let mut quiet = 0;
        for _ in 0..150 {
            let r = w.tick();
            quiet = if r.moved + r.deleted == 0 {
                quiet + 1
            } else {
                0
            };
            if quiet == 3 {
                break;
            }
        }
        assert_eq!(quiet, 3, "world {number} never comes to rest");
        assert!(w.hot_free() >= 10_000, "world {number}: {}", w.hot_free());
        let video: u64 = w.env.index.bytes_by_tier().unwrap().archive.bytes;
        assert!(
            w.arch_free() >= floor || w.arch_free() + video < floor,
            "world {number}: {} of {floor}",
            w.arch_free()
        );
    }
    assert!(ordered >= 5, "only {ordered} worlds checked the order");
    assert!(
        passed_through > 0,
        "no world moved more than its archive keeps"
    );
}

/// Segments `0..archived` in the archive, one more per entry of `hot` (its size) on the main disk.
fn small_world(archived: i64, hot: &[usize], start: &Start) -> World {
    let env = Env::new();
    for n in 0..archived {
        env.add("cam-1", n, SEG, Tier::Archive);
    }
    let mut next = archived;
    for bytes in hot {
        env.add("cam-1", next, *bytes, Tier::Hot);
        next += 1;
    }
    World::over(env, start, next)
}

/// 100 kB each, floors 5 % (main disk) and 25 % (archive).
const SMALL: Start = Start {
    hot: 0,
    hot_cap: 100_000,
    hot_free: 4_500,
    hot_floor: 5,
    archive: 0,
    arch_cap: 100_000,
    arch_free: 25_000,
    arch_floor: 25,
    actions: 64,
};

#[test]
fn a_failed_move_leaves_no_hole_in_the_archive() {
    // The archive is far below its floor. The first of two moves fails, so the second one uses its
    // room, and the archive's own deletions go on with the oldest that is left, wherever the
    // tick's actions run out.
    for actions in 1..12 {
        let mut w = small_world(
            20,
            &[SEG; 5],
            &Start {
                arch_free: 10_000,
                actions,
                ..SMALL
            },
        );
        w.state.lock().unwrap().fault = Some(Fault::once(Op::CreatePart, 1));
        let r = w.tick();
        let left: Vec<bool> = (0..20).map(|n| w.env.find("cam-1", n).is_some()).collect();
        assert!(
            left.is_sorted(),
            "{actions} actions: a hole in {left:?} {r:?}"
        );
    }
}

#[test]
fn after_a_failed_move_the_archive_still_reaches_its_goal_in_the_same_tick() {
    // The failed move is small: what it does not use is less than one segment of the archive.
    let start = Start {
        hot_free: 4_850,
        arch_free: 10_000,
        ..SMALL
    };
    let mut w = small_world(20, &[100, 1_100, SEG], &start);
    w.state.lock().unwrap().fault = Some(Fault::once(Op::CreatePart, 1));
    let r = w.tick();
    assert_eq!(
        (r.archive_failures, r.moved, r.deleted),
        (1, 1, 18),
        "{r:?}"
    );
    assert_eq!(w.arch_free(), 26_900);
}

#[test]
fn moves_that_fail_do_not_make_an_archive_at_its_floor_delete_for_its_headroom() {
    let mut w = small_world(20, &[SEG; 5], &SMALL);
    w.state.lock().unwrap().fault = Some(Fault {
        sticky: true,
        ..Fault::once(Op::CreatePart, 1)
    });
    let r = w.tick();
    assert_eq!((r.archive_failures, r.deleted), (2, 1), "{r:?}");
}

#[test]
fn a_move_that_failed_is_not_tried_again_by_the_next_plan_of_the_tick() {
    // Segment 1 of the archive cannot be deleted. The first move fails, the second succeeds, and
    // then the archive's own deletions meet segment 1: that makes a new plan. The first move is
    // still due, but not in this tick, and so nothing is deleted for it either.
    let env = Env::new();
    env.add("cam-1", 0, 2 * SEG, Tier::Archive);
    env.add("cam-9", 1, SEG, Tier::Archive);
    for n in 2..20 {
        env.add("cam-1", n, SEG, Tier::Archive);
    }
    env.add("cam-1", 20, 2 * SEG, Tier::Hot);
    env.add("cam-1", 21, SEG, Tier::Hot);
    env.add("cam-1", 22, SEG, Tier::Hot);
    let start = Start {
        hot_free: 3_500,
        arch_free: 24_500,
        ..SMALL
    };
    let mut w = World::over(env, &start, 23);
    {
        let mut s = w.state.lock().unwrap();
        s.pinned = vec![(Tier::Archive, "cam-9")];
        s.fault = Some(Fault::once(Op::CreatePart, 1));
    }
    let r = w.tick();
    assert_eq!(
        (r.archive_failures, r.moved, r.delete_failed),
        (1, 1, 1),
        "{r:?}"
    );
    assert_eq!(w.env.find("cam-1", 20).unwrap().tier, Tier::Hot);
    // One for the moves, one for the archive's own floor.
    assert_eq!((r.deleted, w.arch_free()), (2, 26_500), "{r:?}");
}

#[test]
fn no_move_runs_when_the_room_for_it_could_not_be_made() {
    // Below its floor, so each move needs room; the index refuses every deletion.
    let start = Start {
        arch_free: 10_000,
        ..SMALL
    };
    let mut w = small_world(20, &[SEG; 5], &start);
    w.env.index.faults.lock().unwrap().delete = true;
    let r = w.tick();
    assert_eq!((r.moved, r.deleted), (0, 0), "{r:?}");
    assert!(r.index_errors > 0 && r.skipped > 0, "{r:?}");
}

#[test]
fn what_the_archive_deleted_for_its_own_floor_is_no_room_for_moves() {
    let mut w = World::new(&Start {
        actions: 1,
        ..RAISED
    });
    assert_eq!(w.tick().deleted, 1);
    for _ in 0..3 {
        w.record(SEG);
    }
    let r = w.tick();
    assert_eq!((r.moved, r.deleted), (0, 1), "{r:?}");
}

#[test]
fn a_deletion_planned_for_a_move_but_done_for_the_floor_is_no_room_for_moves() {
    let start = Start {
        arch_free: 10_000,
        actions: 5,
        ..SMALL
    };
    let mut w = small_world(20, &[SEG; 5], &start);
    w.state.lock().unwrap().fault = Some(Fault::once(Op::CreatePart, 1));
    // The first move fails, so the second needs no deletion; what was planned for it goes for the
    // archive's floor.
    let r = w.tick();
    assert_eq!((r.archive_failures, r.moved, r.deleted), (1, 1, 3), "{r:?}");
    w.record(SEG);
    w.record(SEG);
    let r = w.tick();
    assert_eq!((r.moved, r.deleted), (2, 3), "{r:?}");
}

#[test]
fn a_segment_whose_copy_was_already_in_the_archive_uses_up_no_room() {
    let env = Env::new();
    for n in 0..20 {
        env.add("cam-1", n, SEG, Tier::Archive);
    }
    // Its file is in the archive already; only the row is behind.
    env.row("cam-1", 20, SEG, Tier::Hot);
    put(
        &env.arch,
        &Env::rel("cam-1", 20),
        &super::support::pattern(SEG),
    );
    env.add("cam-1", 21, SEG, Tier::Hot);
    env.add("cam-1", 22, SEG, Tier::Hot);
    let mut w = World::over(env, &SMALL, 23);
    let r = w.tick();
    // One deletion for the move, one for the headroom.
    assert_eq!((r.rolled_forward, r.moved, r.deleted), (1, 1, 2), "{r:?}");
}

#[test]
fn while_the_returned_pass_is_unfinished_the_main_disk_still_goes_first() {
    let env = Env::new();
    for n in 0..20 {
        env.add("cam-1", n, SEG, Tier::Archive);
    }
    for n in 20..25 {
        env.add("cam-1", n, SEG, Tier::Hot);
    }
    let start = Start {
        arch_free: 10_000,
        actions: 3,
        ..SMALL
    };
    // The pass may look at one entry only: it never finishes.
    let mut w = World::over_with(env, &start, 25, |cfg| cfg.with_walk_max_entries(1));
    w.lp.set_initial_archive_state(false);
    let r = w.tick();
    assert!(r.archive_returned && r.moved == 0, "{r:?}");
    let on_hot = |w: &World| w.env.index.bytes_by_tier().unwrap().hot.segments;
    let before = on_hot(&w);
    let r = w.tick();
    assert_eq!((r.deleted, before - on_hot(&w)), (3, 2), "{r:?}");
    assert!(w.hot_free() >= 5_000);
}

struct Told(std::sync::Arc<std::sync::Mutex<Vec<(Tier, usize)>>>);
impl crate::Observer for Told {
    fn quarantine_eviction(&self, tier: Tier, files: usize) {
        self.0.lock().unwrap().push((tier, files));
    }
}

/// 12 quarantined files in an archive below its floor.
fn quarantine_world(start: &Start) -> World {
    let env = Env::new();
    for n in 0..5 {
        env.add("cam-1", n, SEG, Tier::Hot);
    }
    quarantine(&env.arch, 12);
    World::over(env, start, 5)
}

#[test]
fn the_archives_quarantine_is_announced_once_a_tick() {
    let start = Start {
        arch_free: 10_000,
        hot_free: 50_000,
        actions: 3,
        ..SMALL
    };
    let mut w = quarantine_world(&start);
    let told = Told(std::sync::Arc::default());
    let seen = told.0.clone();
    w.lp.set_observer(Box::new(told));
    assert_eq!(w.tick().quarantine_evicted, 3);
    assert_eq!(*seen.lock().unwrap(), [(Tier::Archive, 3)]);
}

#[test]
fn nothing_is_announced_when_no_action_is_left_for_it() {
    // The first move fits; the second needs a file of the quarantine gone.
    let start = Start {
        arch_free: 26_000,
        actions: 1,
        ..SMALL
    };
    let mut w = quarantine_world(&start);
    let told = Told(std::sync::Arc::default());
    let seen = told.0.clone();
    w.lp.set_observer(Box::new(told));
    let r = w.tick();
    assert_eq!((r.moved, r.truncated), (1, true), "{r:?}");
    assert_eq!(*seen.lock().unwrap(), []);
}

#[test]
fn no_quarantined_file_is_deleted_from_an_archive_that_went_away() {
    let start = Start {
        arch_free: 10_000,
        hot_free: 3_500,
        ..SMALL
    };
    let mut w = quarantine_world(&start);
    // There for the plan; gone after the first action; back after the second (the hot volume's
    // own deletion); gone again after the third, when no new plan is made any more.
    let script = [true, false, true].into_iter().chain([false; 40]);
    w.env.usage.arch_script.lock().unwrap().extend(script);
    let r = w.tick();
    assert_eq!(r.replans, crate::MAX_REPLANS, "{r:?}");
    assert_eq!(r.quarantine_evicted, 2, "{r:?}");
    assert_eq!(Env::quarantined(&w.env.arch).len(), 10);
    assert!(r.skipped > 0);
}

mod adv;
mod adv_906;
mod adv_906_r2;
mod adv_906_r3;
mod adv_906_r4;
mod adv_906_r5;
mod adv_r2;
mod adv_r3;
mod leftovers;
mod leftovers_r2;
mod leftovers_r3;
mod leftovers_r4;
mod leftovers_r5;
mod refusals;
mod retries;
mod rounds;
