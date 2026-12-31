//! Quarantined files, evicted before video (ADR 0005 section 6, "Eviction order", item 1).
//!
//! They are not in the index. The executor deletes those of the hot volume before it runs the
//! plan, whenever that volume is below its floor; those of the archive are the first thing the plan
//! deletes there. Only names that match the section 3
//! quarantine pattern are ours; anything else under `_quarantine` is left alone.

use std::collections::HashSet;
use std::str::FromStr;

use wardenlens_core::camera::CameraId;
use wardenlens_core::storage::{Policy, Tier, VolumeSpace, hot_floor};
use wardenlens_fsutil::{DirEntry, FileKind, QUARANTINE_DIR};

use crate::fs::Fs;

/// Most directory entries one scan visits (SEC-2); a larger quarantine is evicted in several
/// ticks, oldest first.
pub const MAX_QUARANTINE_ENTRIES: usize = 100_000;

/// One quarantined file, ordered oldest first by the time in its name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Candidate {
    day: String,
    time: String,
    camera: String,
    suffix: u32,
    pub(crate) name: String,
}

impl Candidate {
    /// The directory components of this file below the root.
    pub(crate) fn dir(&self) -> [&str; 3] {
        [QUARANTINE_DIR, &self.camera, &self.day]
    }

    /// The segment key `(camera, started_at)` of this quarantined file, when its name parses as a
    /// canonical segment path (the recorder's seed must not collide with it).
    pub(crate) fn key(&self) -> Option<(String, wardenlens_core::time::UnixMs)> {
        let text = format!("{}/{}/{}.mp4", self.camera, self.day, self.time);
        let path = wardenlens_core::recording::RelPath::from_str(&text).ok()?;
        Some((self.camera.clone(), path.started_at()))
    }

    #[cfg(test)]
    pub(crate) fn for_test(second: u8) -> Self {
        Self {
            day: "2026-01-01".to_owned(),
            time: format!("0000{second:02}-000"),
            camera: "cam-1".to_owned(),
            suffix: 0,
            name: format!("0000{second:02}-000.mp4"),
        }
    }

    fn comps(&self) -> [&str; 4] {
        [QUARANTINE_DIR, &self.camera, &self.day, &self.name]
    }
}

/// Every quarantined file of a tier with its length, oldest first.
#[derive(Debug, Default, Clone)]
pub(crate) struct SizedQuarantine {
    pub(crate) files: Vec<(Candidate, u64)>,
    /// Bytes of the files that were left out: they cannot be deleted now.
    pub(crate) held_back: u64,
    /// A listing hit the entry bound or failed: some quarantined files were not seen.
    pub(crate) incomplete: bool,
}

impl SizedQuarantine {
    /// Leave out the files of `excluded` (they cannot be deleted, so they free nothing).
    pub(crate) fn without(mut self, excluded: &HashSet<Candidate>) -> Self {
        self.files.retain(|(c, len)| {
            let held = excluded.contains(c);
            if held {
                self.held_back = self.held_back.saturating_add(*len);
            }
            !held
        });
        self
    }
}

/// List and size the quarantine of `tier`. The length is that of the descriptor that was opened
/// (never a path lookup); `open_read` refuses anything that is not a regular file.
pub(crate) fn scan_sized<F: Fs>(fs: &F, tier: Tier) -> SizedQuarantine {
    let (cands, incomplete) = scan(fs, tier);
    let mut out = SizedQuarantine {
        incomplete,
        ..SizedQuarantine::default()
    };
    for c in cands {
        let Ok(o) = fs.open_read(tier, &c.comps()) else {
            continue;
        };
        if o.allocated == 0 {
            // Deleting it frees nothing (empty or fully sparse): not worth evicting as evidence.
            continue;
        }
        // What deleting the file frees: allocated bytes, not the apparent length (a sparse file
        // frees little).
        out.files.push((c, o.allocated));
    }
    out
}

/// What the hot volume needs, in free bytes, judged once a tick by the same figures as in the
/// planner and the status (free space plus the indexed video).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Goals {
    floor: u64,
    /// The floor plus headroom.
    target: u64,
    /// The emergency reserve in force, at most the floor.
    reserve: u64,
}

impl Goals {
    pub(crate) fn new(
        space: &VolumeSpace,
        policy: &Policy,
        hot_video: u64,
        reserve: u64,
    ) -> Option<Self> {
        let (floor, target) = tier_floor(Tier::Hot, space, policy, hot_video)?;
        Some(Self {
            floor,
            target,
            reserve,
        })
    }
}

/// What the quarantine of the main disk is asked for.
#[derive(Debug)]
pub(crate) enum Goal {
    /// What the volume needs, with its free bytes (as probed, or as counted when the space of
    /// deleted files comes back late) and the bytes of its indexed video, which can move.
    Floor {
        goals: Goals,
        free: u64,
        hot_video: u64,
    },
    /// So many bytes, in place of the video that a plan gives up.
    Bytes(u64),
}

/// Which quarantined files of the main disk go, one after the other: quarantine before video, as an
/// order (section 6). In place of video the files that never refused go first, up to its bytes. For
/// the floor it is judged before each file:
///
/// 1. Without the files that refused before the floor can be reached: all go in their order, those
///    that refused last, until the floor holds (with headroom when that can be reached too).
///    Nothing goes in vain here, so a retry tries them although the others are enough.
/// 2. Only with them it can be reached: they go first. When they refuse again, nothing else went in
///    vain. Below the emergency reserve 3 comes before this.
/// 3. It cannot be reached because files refuse: only what the emergency reserve needs goes, first
///    the files that never refused.
/// 4. It cannot be reached at all: nothing goes (P2).
///
/// The listing is walked once, whatever refuses (SEC-2).
#[derive(Debug)]
pub(crate) struct HotEviction {
    goal: Goal,
    sure: Files,
    /// They refused before.
    doubtful: Files,
    /// Bytes of the files that are held back or refused in this tick.
    refused: u64,
}

/// Files that are left, in their order, and their bytes.
#[derive(Debug)]
struct Files {
    left: std::vec::IntoIter<(Candidate, u64)>,
    bytes: u64,
}

impl Files {
    fn new(files: Vec<(Candidate, u64)>) -> Self {
        Self {
            bytes: sum(&files),
            left: files.into_iter(),
        }
    }

    fn next(&mut self) -> Option<(Candidate, u64)> {
        let next = self.left.next();
        let bytes = next.as_ref().map_or(0, |(_, bytes)| *bytes);
        self.bytes = self.bytes.saturating_sub(bytes);
        next
    }
}

impl HotEviction {
    /// For the files of `sized` in their order; `refused` tells which refused before.
    pub(crate) fn new(
        sized: SizedQuarantine,
        refused: impl Fn(&Candidate) -> bool,
        goal: Goal,
    ) -> Self {
        let (doubtful, sure) = sized.files.into_iter().partition(|(c, _)| refused(c));
        Self {
            goal,
            sure: Files::new(sure),
            doubtful: Files::new(doubtful),
            refused: sized.held_back,
        }
    }

    /// The next file to delete, and its bytes. What came of it is told with
    /// [`freed`](Self::freed) or [`refused`](Self::refused).
    pub(crate) fn next(&mut self) -> Option<(Candidate, u64)> {
        let enough = match self.goal {
            Goal::Bytes(left) => left == 0,
            Goal::Floor {
                goals,
                free,
                hot_video,
            } => {
                let without = free.saturating_add(hot_video);
                let without = without.saturating_add(self.sure.bytes);
                let with = without.saturating_add(self.doubtful.bytes);
                let goal = if without >= goals.target {
                    goals.target
                } else if without >= goals.floor {
                    goals.floor
                } else if with >= goals.floor && free >= goals.reserve {
                    // The free space alone is below the floor too.
                    return self.doubtful.next();
                } else if with.saturating_add(self.refused) >= goals.floor {
                    goals.reserve
                } else {
                    return None;
                };
                free >= goal
            }
        };
        if enough {
            return None;
        }
        self.sure.next().or_else(|| self.doubtful.next())
    }

    /// The last file went, and the disk now has `now` free bytes. Space may come back late, so what
    /// was deleted counts, seen or not.
    pub(crate) fn freed(&mut self, bytes: u64, now: u64) {
        match &mut self.goal {
            Goal::Bytes(left) => *left = left.saturating_sub(bytes),
            Goal::Floor { free, .. } => *free = free.saturating_add(bytes).max(now),
        }
    }

    /// The last file refused.
    pub(crate) const fn refused(&mut self, bytes: u64) {
        self.refused = self.refused.saturating_add(bytes);
    }
}

fn sum(files: &[(Candidate, u64)]) -> u64 {
    files
        .iter()
        .fold(0, |sum, (_, len)| sum.saturating_add(*len))
}

/// `capacity * percent / 100`, rounded down, checked (a floor is never a wrapped number).
pub(crate) fn percent_of(capacity: u64, percent: u64) -> Option<u64> {
    let scaled = u128::from(capacity).checked_mul(u128::from(percent))?;
    u64::try_from(scaled.checked_div(100)?).ok()
}

/// The floor and target, in free bytes, of `tier`'s volume. The hot tier uses the one hot-floor
/// rule (`hot_floor`: the reserve counts only when `free + hot video` can reach it); the archive
/// the plain percentage. `None` when the arithmetic does not fit.
pub(crate) fn tier_floor(
    tier: Tier,
    space: &VolumeSpace,
    policy: &Policy,
    hot_video: u64,
) -> Option<(u64, u64)> {
    if tier == Tier::Hot {
        let f = hot_floor(space.capacity_bytes, space.free_bytes, hot_video, policy);
        return Some((f.floor_bytes, f.target_bytes));
    }
    let pct = u64::from(policy.archive_min_free.get());
    Some((
        percent_of(space.capacity_bytes, pct)?,
        percent_of(space.capacity_bytes, pct.saturating_add(1))?,
    ))
}

/// Whether `space` is below its floor; `hot_video` is the hot tier's indexed bytes (as the
/// planner and the status see them).
pub(crate) fn below_floor(
    tier: Tier,
    space: &VolumeSpace,
    policy: &Policy,
    hot_video: u64,
) -> bool {
    tier_floor(tier, space, policy, hot_video).is_some_and(|(floor, _)| space.free_bytes < floor)
}

fn digits(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|b| b.is_ascii_digit())
}

fn is_day(s: &str) -> bool {
    let mut it = s.split('-');
    matches!(
        (it.next(), it.next(), it.next(), it.next()),
        (Some(y), Some(m), Some(d), None) if digits(y, 4) && digits(m, 2) && digits(d, 2)
    )
}

/// `HHMMSS-mmm.mp4` or `HHMMSS-mmm.mp4.<n>`: the time part and the suffix.
fn parse_name(name: &str) -> Option<(String, u32)> {
    let (time, rest) = name.split_at_checked(10)?;
    let (h, ms) = time.split_at_checked(6)?;
    let ms = ms.strip_prefix('-')?;
    if !digits(h, 6) || !digits(ms, 3) {
        return None;
    }
    let suffix = match rest.strip_prefix(".mp4")? {
        "" => 0,
        n => {
            let n = n.strip_prefix('.')?;
            if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            n.parse::<u32>().ok()?
        }
    };
    Some((time.to_owned(), suffix))
}

/// Scan `<root>/_quarantine/<camera>/<day>/<file>` (depth 3), oldest first. A missing directory
/// (`ENOENT`) is an empty quarantine. Any other listing failure, or the entry bound, marks the
/// scan incomplete (returned as `true`): what was seen is still returned.
pub(crate) fn scan<F: Fs>(fs: &F, tier: Tier) -> (Vec<Candidate>, bool) {
    let mut out = Vec::new();
    let mut st = ScanState {
        budget: MAX_QUARANTINE_ENTRIES,
        incomplete: false,
    };
    let cameras = list(fs, tier, &[QUARANTINE_DIR], &mut st);
    for cam in cameras
        .iter()
        .filter(|e| matches!(e.kind, FileKind::Directory | FileKind::Other))
    {
        if CameraId::from_str(&cam.name).is_err() {
            continue;
        }
        let days = list(fs, tier, &[QUARANTINE_DIR, &cam.name], &mut st);
        for day in days
            .iter()
            .filter(|e| matches!(e.kind, FileKind::Directory | FileKind::Other) && is_day(&e.name))
        {
            let files = list(fs, tier, &[QUARANTINE_DIR, &cam.name, &day.name], &mut st);
            // `DT_UNKNOWN` (kind `Other`) is not a verdict: the sizing step opens the file and
            // `fstat`s the descriptor, which refuses anything that is not regular.
            for f in files
                .iter()
                .filter(|e| matches!(e.kind, FileKind::Regular | FileKind::Other))
            {
                if let Some((time, suffix)) = parse_name(&f.name) {
                    out.push(Candidate {
                        day: day.name.clone(),
                        time,
                        camera: cam.name.clone(),
                        suffix,
                        name: f.name.clone(),
                    });
                }
            }
        }
    }
    out.sort();
    (out, st.incomplete)
}

struct ScanState {
    budget: usize,
    incomplete: bool,
}

fn list<F: Fs>(fs: &F, tier: Tier, dir: &[&str], st: &mut ScanState) -> Vec<DirEntry> {
    if st.budget == 0 {
        st.incomplete = true;
        return Vec::new();
    }
    match fs.list_dir(tier, dir, st.budget) {
        Ok(v) => {
            st.budget = st
                .budget
                .saturating_sub(v.entries.len().saturating_add(v.dropped));
            v.entries
        }
        Err(e) => {
            // A missing directory is an empty quarantine; anything else (the bound, EIO, ...)
            // means some files were not seen.
            if !e.is_not_found() {
                st.incomplete = true;
            }
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wardenlens_core::storage::MinFreePercent;

    #[test]
    fn names_follow_the_quarantine_pattern_only() {
        assert_eq!(parse_name("000102-003.mp4"), Some(("000102-003".into(), 0)));
        assert_eq!(
            parse_name("000102-003.mp4.12"),
            Some(("000102-003".into(), 12))
        );
        for bad in [
            "000102-003.mp4.",
            "000102-003.mp4.x",
            "000102-003.mp4.part",
            "00010-0003.mp4",
            "000102-003.mov",
            "x.mp4",
            "",
            "000102-003.mp4.99999999999",
            "ééééééééé.mp4",
        ] {
            assert_eq!(parse_name(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn floor_arithmetic_is_checked() {
        let v = VolumeSpace {
            capacity_bytes: u64::MAX,
            free_bytes: 0,
        };
        let policy = |pct| Policy {
            hot_min_free: MinFreePercent::new(pct).unwrap(),
            archive_min_free: MinFreePercent::new(pct).unwrap(),
            emergency_reserve_bytes: 0,
            ..Policy::default()
        };
        for tier in [Tier::Hot, Tier::Archive] {
            assert!(below_floor(tier, &v, &policy(90), 0));
        }
        let zero = VolumeSpace {
            capacity_bytes: 0,
            free_bytes: 0,
        };
        for tier in [Tier::Hot, Tier::Archive] {
            assert!(
                !below_floor(tier, &zero, &policy(25), 0),
                "capacity 0 is unusable, not below a floor"
            );
        }
    }

    #[test]
    fn what_cannot_be_deleted_does_not_count_as_space_the_quarantine_can_give() {
        let (bad, good) = (Candidate::for_test(1), Candidate::for_test(2));
        let sized = SizedQuarantine {
            files: vec![(bad.clone(), 40), (good.clone(), 7)],
            held_back: 0,
            incomplete: false,
        };
        let sized = sized.without(&HashSet::from([bad]));
        assert_eq!((sized.files, sized.held_back), (vec![(good, 7)], 40));
    }
}
