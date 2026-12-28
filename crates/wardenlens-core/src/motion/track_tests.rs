//! Tracks against their definition, and the limits one by one.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use std::collections::BTreeMap;

use super::constants::WIDE_CHANGE_CELLS;
use super::scene::{Dice, block, union};
use super::track::{EndedTrack, MOST_BLOBS, TrackId, Tracker};
use super::*;

/// The tracks of `frames`, each as its blobs with their frame number.
type Tracks = Vec<Vec<(u64, CellSet)>>;

/// Follows a tracker the way the mask and the rules will: collects blobs per
/// track, puts joined tracks together, and takes a track when it ends.
fn follow(tracker: &mut Tracker, frames: &[CellSet]) -> (Tracks, usize) {
    let mut open: BTreeMap<TrackId, Vec<(u64, CellSet)>> = BTreeMap::new();
    let (mut done, mut joins) = (Vec::new(), 0);
    let mut close = |open: &mut BTreeMap<TrackId, Vec<(u64, CellSet)>>, end: &EndedTrack| {
        let blobs = open.remove(&end.id).unwrap();
        assert_eq!(blobs.iter().map(|blob| blob.0).min(), Some(end.first));
        assert_eq!(blobs.iter().map(|blob| blob.0).max(), Some(end.last));
        done.push(blobs);
    };
    for (frame, cells) in (0..).zip(frames) {
        tracker.observe(frame, cells);
        for join in tracker.joined() {
            assert!(join.from > join.into);
            let blobs = open.remove(&join.from).unwrap();
            open.get_mut(&join.into).unwrap().extend(blobs);
            joins += 1;
        }
        for blob in tracker.blobs() {
            let own = open.entry(blob.track()).or_default();
            own.push((frame, *blob.cells()));
        }
        for end in tracker.ended() {
            assert_eq!(end.last + 3, frame, "ends after more than 2 empty frames");
            close(&mut open, end);
        }
    }
    tracker.end_all();
    for end in tracker.ended() {
        close(&mut open, end);
    }
    assert!(open.is_empty());
    (sorted(done), joins)
}

fn sorted(mut tracks: Tracks) -> Tracks {
    let key = |blob: &(u64, CellSet)| (blob.0, blob.1.iter().collect::<Vec<_>>());
    for track in &mut tracks {
        track.sort_by_key(key);
    }
    tracks.sort_by_key(|track| track.iter().map(key).collect::<Vec<_>>());
    tracks
}

/// The definition of ADR 0017 section 3, without any state: connect all blobs
/// that touch and lie 1 to 3 frames apart.
fn by_definition(frames: &[CellSet]) -> Tracks {
    let touch = |a: &CellSet, b: &CellSet| {
        a.iter().any(|p| {
            b.iter()
                .any(|q| p.column().abs_diff(q.column()) <= 1 && p.row().abs_diff(q.row()) <= 1)
        })
    };
    let mut parts: Tracks = Vec::new();
    for (frame, cells) in (0_u64..).zip(frames) {
        let mut blobs: Vec<CellSet> = Vec::new();
        for cell in cells.iter().filter(|_| cells.len() <= 115) {
            let one = CellSet::from_iter([cell]);
            let (near, far): (Vec<_>, Vec<_>) = blobs.iter().partition(|blob| touch(blob, &one));
            blobs = far;
            blobs.push(union(&[near, vec![one]].concat()));
        }
        for blob in blobs {
            let (near, far): (Tracks, Tracks) = parts.into_iter().partition(|part| {
                part.iter()
                    .any(|(at, other)| (1..=3).contains(&(frame - at)) && touch(other, &blob))
            });
            parts = far;
            parts.push([near.concat(), vec![(frame, blob)]].concat());
        }
    }
    sorted(parts)
}

fn tracks(frames: &[CellSet]) -> Tracks {
    follow(&mut Tracker::new(), frames).0
}

const NONE: fn() -> CellSet = CellSet::default;

#[test]
fn blobs_continue_a_track_when_they_touch() {
    for (column, count) in [(5, 1), (7, 1), (8, 2)] {
        let frames = [block(5, 5, 2, 2), block(column, 5, 2, 2)];
        assert_eq!(tracks(&frames).len(), count, "column {column}");
        // The same over a corner.
        let frames = [block(5, 5, 2, 2), block(column, column, 2, 2)];
        assert_eq!(tracks(&frames).len(), count, "corner {column}");
    }
}

#[test]
fn a_track_survives_2_empty_frames_but_not_3() {
    let here = block(5, 5, 2, 2);
    assert_eq!(tracks(&[here, NONE(), NONE(), here]).len(), 1);
    assert_eq!(tracks(&[here, NONE(), NONE(), NONE(), here]).len(), 2);
}

#[test]
fn a_track_is_reported_as_ended_once_in_its_third_empty_frame() {
    let mut tracker = Tracker::new();
    tracker.observe(7, &block(5, 5, 2, 2));
    tracker.observe(8, &block(6, 5, 2, 2));
    let id = tracker.blobs()[0].track();
    let mut ended = Vec::new();
    for frame in 9..14 {
        tracker.observe(frame, &NONE());
        ended.push(tracker.ended().to_vec());
    }
    let end = EndedTrack {
        id,
        first: 7,
        last: 8,
    };
    assert_eq!(ended, [vec![], vec![], vec![end], vec![], vec![]]);
}

#[test]
fn a_blob_that_touches_two_tracks_joins_them_into_the_older() {
    let mut tracker = Tracker::new();
    tracker.observe(0, &block(10, 5, 2, 2));
    let old = tracker.blobs()[0].track();
    tracker.observe(1, &union(&[block(10, 5, 2, 2), block(5, 5, 2, 2)]));
    let young = tracker.blobs().iter().map(Blob::track).max().unwrap();
    assert!(young > old);
    tracker.observe(2, &block(6, 5, 5, 2));
    let join = JoinedTracks {
        from: young,
        into: old,
    };
    assert_eq!(tracker.joined(), [join]);
    assert_eq!(tracker.blobs()[0].track(), old);
    // The blob of the younger one belongs to the older one from now on.
    tracker.observe(3, &block(3, 5, 2, 2));
    assert_eq!(tracker.joined(), []);
    assert_eq!(tracker.blobs()[0].track(), old);
}

#[test]
fn a_wide_change_adds_no_blobs_and_passes_time() {
    let (here, wide) = (block(5, 5, 2, 2), block(0, 0, 29, 4));
    assert_eq!(wide.len(), 116);
    assert_eq!(tracks(&[here, wide, wide, here]).len(), 1);
    assert_eq!(tracks(&[here, wide, wide, wide, here]).len(), 2);
}

#[test]
fn nothing_continues_a_track_after_all_were_ended() {
    let mut tracker = Tracker::new();
    tracker.observe(0, &block(5, 5, 2, 2));
    let old = tracker.blobs()[0].track();
    tracker.end_all();
    tracker.observe(2, &block(5, 5, 2, 2));
    assert!(tracker.blobs()[0].track() > old);
}

#[test]
fn tracks_are_those_of_the_definition() {
    let mut dice = Dice::new(5);
    let mut roll = |sides: u32| u8::try_from(dice.roll(sides)).unwrap();
    let (mut joins, mut several) = (0, 0);
    for case in 0..60 {
        let frames: Vec<CellSet> = (0..14)
            .map(|_| {
                let blobs: Vec<CellSet> = (0..roll(5))
                    .map(|_| block(roll(16), roll(12), 1 + roll(3), 1 + roll(3)))
                    .collect();
                union(&blobs)
            })
            .collect();
        let (found, joined) = follow(&mut Tracker::new(), &frames);
        assert_eq!(found, by_definition(&frames), "case {case}");
        joins += joined;
        several += usize::from(found.len() > 1);
    }
    assert!(joins > 50 && several > 40, "{joins} joins, {several} cases");
}

#[test]
fn the_memory_for_tracks_never_grows() {
    assert_eq!(u32::try_from(MOST_BLOBS), Ok(WIDE_CHANGE_CELLS));
    // As many lone cells as a frame can have, at 4 places that never touch in
    // consecutive frames; then all of it joined by one line after another.
    let lone = |shift: u8| -> CellSet {
        (0..24_u8)
            .step_by(2)
            .flat_map(|row| (0..32_u8).step_by(2).map(move |column| (column, row)))
            .skip(usize::from(shift))
            .take(115)
            .filter_map(|(column, row)| Cell::new(column, row))
            .collect()
    };
    let mut tracker = Tracker::new();
    let before = tracker.capacities();
    let mut most_ended = 0;
    for frame in 0..60 {
        let cells = match frame % 10 {
            0 => lone(0),
            1 => lone(77),
            2 => block(0, 1, 32, 3),
            3 => block(0, 5, 32, 3),
            _ => NONE(),
        };
        tracker.observe(frame, &cells);
        most_ended = most_ended.max(tracker.ended().len());
        assert_eq!(tracker.capacities(), before, "frame {frame}");
    }
    assert!(most_ended > 50, "{most_ended}");
    tracker.observe(60, &lone(0));
    assert_eq!(tracker.blobs().len(), 115);
    tracker.end_all();
    assert_eq!(tracker.ended().len(), 115);
    assert_eq!(tracker.capacities(), before);
}
