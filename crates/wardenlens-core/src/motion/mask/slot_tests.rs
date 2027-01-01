//! The limits of a slot one by one, and slots against a naive version.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use std::collections::{BTreeMap, BTreeSet};

use super::super::ValidFrame;
use super::super::grid::{Cell, CellSet};
use super::super::scene::{Dice, block};
use super::super::track::{Blob, EndedTrack, TrackId, Tracker};
use super::constants::SLOT_FRAMES;
use super::scenes::*;
use super::slot::{Hits, MOST_TRACKS, Slot};

fn slot(clips: &[(usize, Clip)]) -> CellSet {
    hit_cells(&hits(&play(1, clips))[0])
}

/// The same clip at the start of the first `times` windows.
fn in_windows(times: usize, clip: &Clip) -> Vec<(usize, Clip)> {
    (0..times).map(|n| (n * 50, clip.clone())).collect()
}

const HERE: fn() -> CellSet = || block(10, 10, 2, 2);

#[test]
fn a_cell_is_hit_when_it_moves_in_4_windows() {
    let gust = vec![HERE(); 5];
    assert!(slot(&in_windows(3, &gust)).is_empty());
    assert_eq!(slot(&in_windows(4, &gust)), HERE());
    // Twice in one window counts once.
    let twice = play(1, &[(0, gust.clone()), (30, gust)])[..50].to_vec();
    assert!(slot(&in_windows(3, &twice)).is_empty());
}

#[test]
fn a_window_begins_every_50_frames() {
    // One track over a border counts in both windows.
    let over =
        |first: usize| -> Vec<_> { (0..2).map(|n| (first + n * 200, vec![HERE(); 4])).collect() };
    assert_eq!(slot(&over(47)), HERE());
    assert!(slot(&over(46)).is_empty());
    assert!(slot(&over(50)).is_empty());
}

#[test]
fn a_track_of_2_frames_hits_nothing() {
    assert!(slot(&in_windows(8, &vec![HERE(); 2])).is_empty());
    assert_eq!(slot(&in_windows(8, &vec![HERE(); 3])), HERE());
}

#[test]
fn the_largest_blob_on_a_cell_is_its_size() {
    let mut gust = vec![HERE(); 5];
    gust[2] = block(10, 10, 3, 3);
    gust[3] = CellSet::from_iter(HERE().iter().chain(block(14, 10, 5, 4).iter()));
    let slots = hits(&play(1, &in_windows(4, &gust)));
    // The other blob is a track of its own, and too short to hit anything.
    assert_eq!(hit_cells(&slots[0]), block(10, 10, 3, 3));
    assert!(
        slots[0]
            .as_flattened()
            .iter()
            .all(|&peak| peak == 0 || peak == 9)
    );
}

#[test]
fn cells_beside_a_crossing_are_not_hit() {
    let path = clip(64, |k| area(k / 2.0, 14.0, 2, 4));
    let mut clips = in_windows(8, &cloth(5.0, 20));
    assert_eq!(slot(&clips), block(5, 10, 4, 3));
    clips.push((410, path));
    // The path begins in row 14, so row 13 is crossed too, and row 12 is not.
    assert_eq!(slot(&clips), block(5, 10, 4, 3));
    let last = clips.len() - 1;
    clips[last].1 = clip(64, |k| area(k / 2.0, 13.0, 2, 4));
    // The person touches the cloth in passing: the whole track passes.
    clips[last].0 = 380;
    assert_eq!(slot(&clips), block(5, 10, 4, 2));
}

/// Walkers of 3 frames who appear `pause` frames later `columns` further on.
fn hops(pause: usize, columns: u8, frames: usize) -> Vec<(usize, Clip)> {
    let mut clips = Vec::new();
    for window in 0..6 {
        for hop in 0..2 {
            let first = window * 100 + hop * (frames - 1 + pause);
            let column = 5 + u8::try_from(hop).unwrap() * columns;
            clips.push((first, vec![block(column, 10, 2, 2); frames]));
        }
    }
    clips
}

#[test]
fn a_chain_reaches_over_15_frames() {
    // Two hops of 3 and 3 cells: together 6, so a chain passes.
    let three = |pause: usize| {
        let mut clips = hops(pause, 3, 3);
        for window in 0..6 {
            let first = window * 100 + 2 * (2 + pause);
            clips.push((first, vec![block(11, 10, 2, 2); 3]));
        }
        slot(&clips)
    };
    assert!(three(15).is_empty());
    assert_eq!(three(16).len(), 12);
    // Within 2 empty frames it could have been the same track, had it touched.
    assert!(three(1).is_empty());
}

#[test]
fn a_track_of_2_frames_carries_a_chain_but_a_single_frame_does_not() {
    // Two places 6 cells apart, and between them something shorter.
    let between = |frames: usize| {
        let mut clips = Vec::new();
        for window in 0..6 {
            clips.push((window * 100, vec![block(5, 10, 2, 2); 3]));
            clips.push((window * 100 + 10, vec![block(8, 10, 2, 2); frames]));
            clips.push((window * 100 + 20, vec![block(11, 10, 2, 2); 3]));
        }
        slot(&clips)
    };
    assert_eq!(between(1).len(), 8);
    assert!(
        between(2).is_empty(),
        "CHAIN_FRAMES 3 would learn both places"
    );
}

#[test]
fn a_chain_that_stays_in_place_is_hit() {
    // 3 cells apart: a chain, but it spans less than 4.
    assert_eq!(slot(&hops(10, 3, 3)).len(), 8);
}

/// Whether the two become one chain: each alone teaches its place, and
/// together they span over 4 cells.
fn is_chain(a: (usize, Clip), b: (usize, Clip)) -> bool {
    let four = |clips: &[(usize, Clip)]| {
        let again = (0..4).flat_map(|n| clips.iter().map(move |(at, c)| (n * 100 + at, c.clone())));
        slot(&again.collect::<Vec<_>>())
    };
    let alone = [
        four(std::slice::from_ref(&a)),
        four(std::slice::from_ref(&b)),
    ];
    assert!(alone.iter().all(|cells| !cells.is_empty()));
    let both = four(&[a, b]);
    assert!(both.is_empty() || both == alone.iter().flat_map(CellSet::iter).collect());
    both.is_empty()
}

fn still(column: u8, row: u8, frames: usize) -> Clip {
    vec![block(column, row, 2, 2); frames]
}

#[test]
fn a_track_that_begins_beside_one_that_is_still_seen_continues_it() {
    // The first one has moved 2 cells: compared is where it was, not where it is.
    let aside = |place: u8| {
        let mut clip = still(place, 10, 5);
        clip.extend(still(place + 1, 10, 15));
        clip
    };
    assert!(is_chain((0, aside(5)), (5, still(9, 10, 20))));
    assert!(
        is_chain((0, aside(5)), (19, still(9, 10, 20))),
        "its last frame"
    );
    let back = |place: u8| {
        let mut clip = aside(place);
        clip.extend(still(place, 10, 5));
        clip
    };
    assert!(is_chain((0, back(5)), (15, still(9, 10, 20))));
    assert!(
        !is_chain((0, back(5)), (3, still(9, 10, 20))),
        "4 cells away then"
    );
    assert!(
        !is_chain((0, back(5)), (22, still(9, 10, 20))),
        "and again later"
    );
}

#[test]
fn a_track_that_begins_while_another_goes_on_is_a_chain() {
    let clips: Vec<_> = (0..6)
        .flat_map(|n| {
            let place = |column| vec![block(column, 10, 2, 2); 20];
            [
                (n * 100, place(5)),
                (n * 100 + 10, place(8)),
                (n * 100 + 20, place(11)),
            ]
        })
        .collect();
    // 5 ends when 11 begins: 6 cells, too far. 8 overlaps both and joins them.
    assert!(slot(&clips).is_empty());
}

#[test]
fn a_track_that_begins_while_another_blinks_is_a_chain() {
    // Each goes on after 2 empty frames, in which the next one began.
    let blinking = |column| {
        let mut place = vec![block(column, 10, 2, 2); 22];
        (place[10], place[11]) = (QUIET, QUIET);
        place
    };
    let clips: Vec<_> = (0..6)
        .flat_map(|n| {
            [(0, 11), (10, 8), (20, 5)].map(|(at, column)| (n * 100 + at, blinking(column)))
        })
        .collect();
    assert!(slot(&clips).is_empty());
}

#[test]
fn where_a_track_was_counts_and_not_where_it_is_one_frame_later() {
    // It steps back in the frame after the other one began, 3 cells away.
    let mut stepping = still(5, 10, 6);
    stepping.extend(still(4, 10, 10));
    assert!(is_chain((0, stepping), (5, still(8, 10, 10))));
}

#[test]
fn where_a_track_was_is_its_place_in_that_very_frame() {
    // Only then it is 3 cells away. It ends where it began: no direction.
    let mut stepping = still(4, 10, 5);
    stepping.extend(still(5, 10, 1));
    stepping.extend(still(4, 10, 10));
    assert!(is_chain((0, stepping), (5, still(8, 10, 10))));
}

#[test]
fn the_edge_of_the_first_frame_counts_and_not_a_later_one() {
    // It has gone on by 2 cells when the first one has ended.
    let mut going_on = still(11, 10, 3);
    going_on.extend(still(13, 10, 10));
    assert!(is_chain((0, entering(8)), (4, going_on)));
}

#[test]
fn tracks_that_began_together_and_joined_have_the_edges_of_both() {
    // The older one is out of reach (8 cells ahead), the other one is not (5).
    let parts = [block(14, 9, 1, 2), block(11, 10, 1, 2)];
    let mut joined: Clip = vec![parts.iter().flat_map(CellSet::iter).collect()];
    joined.extend(vec![block(11, 10, 4, 1); 10]);
    assert!(is_chain((0, entering(8)), (4, joined.clone())));
    // The same upwards: there too the one out of reach is the older one.
    let upwards = |clip: &Clip| -> Clip {
        let turn = |c: Cell| Cell::new(c.row(), 23 - c.column()).unwrap();
        clip.iter()
            .map(|cells| cells.iter().map(turn).collect())
            .collect()
    };
    assert!(is_chain((0, upwards(&entering(8))), (4, upwards(&joined))));
    // Began a frame later, it does not tell where the older one began.
    joined.insert(0, parts[0]);
    assert!(!is_chain((0, entering(8)), (4, joined)));
}

#[test]
fn a_track_is_expected_further_on_from_the_next_frame() {
    let along = |k: u8| block(5 + k, 10 + k, 2, 2);
    let fast: Clip = (0..3).map(along).collect();
    // 4 cells from its end across and down, and 3 from where it would be.
    assert!(is_chain((0, fast), (3, still(11, 16, 5))));
}

#[test]
fn two_frames_tell_no_speed() {
    // 4 cells from its end, and 3 from where it would be if they did.
    let clips: Vec<_> = (0..4)
        .flat_map(|n| {
            let short = vec![block(5, 10, 2, 2), block(6, 11, 2, 2)];
            [(n * 100, short), (n * 100 + 2, still(10, 15, 10))]
        })
        .collect();
    assert_eq!(slot(&clips), block(10, 15, 2, 2));
}

#[test]
fn a_track_that_stayed_is_not_added_to_a_chain_that_goes_on() {
    let clips: Vec<_> = (0..4)
        .flat_map(|n| {
            [
                (0, entering(40)),
                (4, still(11, 10, 5)),
                (12, still(13, 10, 40)),
            ]
            .map(|(at, clip)| (n * 100 + at, clip))
        })
        .collect();
    assert_eq!(slot(&clips).len(), 12, "all three places");
}

#[test]
fn tracks_that_begin_together_are_no_chain() {
    let place = |column| (0, still(column, 10, 20));
    let clips: Vec<_> = (0..6)
        .flat_map(|n| [place(5), place(8), place(11)].map(|(at, clip)| (n * 100 + at, clip)))
        .collect();
    assert_eq!(slot(&clips).len(), 12);
}

#[test]
fn a_pause_is_no_end_when_the_track_goes_on() {
    // It moves aside, is not seen for 2 frames and comes back. Had it ended, the
    // other one would be where it was expected.
    let mut there_and_back = vec![5, 5, 6, 6, 7]
        .into_iter()
        .flat_map(|c| still(c, 10, 1))
        .collect::<Clip>();
    there_and_back.extend([QUIET, QUIET]);
    there_and_back.extend(still(6, 10, 1));
    there_and_back.extend(still(5, 10, 12));
    let other = vec![block(11, 10, 1, 2); 5];
    assert!(!is_chain(
        (0, there_and_back[..15].to_vec()),
        (5, other.clone())
    ));
    assert!(is_chain((0, there_and_back[..5].to_vec()), (5, other)));
}

/// Somebody who comes into view: the centre moves by half a cell.
fn entering(frames: usize) -> Clip {
    let mut clip = vec![block(5, 10, 1, 2); 3];
    clip.extend(vec![block(5, 10, 2, 2); frames - 3]);
    clip
}

#[test]
fn a_chain_reaches_5_cells_ahead_of_the_edge_where_the_track_left() {
    let next = |column, row| (4, still(column, row, 10));
    let mirrored = |clip: Clip| -> Clip {
        let mirror = |c: Cell| Cell::new(23 - c.column(), c.row()).unwrap();
        clip.iter()
            .map(|cells| cells.iter().map(mirror).collect())
            .collect()
    };
    let turned = |clip: Clip| -> Clip {
        let turn = |c: Cell| Cell::new(c.row(), c.column()).unwrap();
        clip.iter()
            .map(|cells| cells.iter().map(turn).collect())
            .collect()
    };
    let changes: [&dyn Fn(Clip) -> Clip; 4] =
        [&|c| c, &mirrored, &turned, &|c| turned(mirrored(c))];
    // Its last edge is column 6.
    for (column, row, expected) in [
        (11, 10, true),
        (12, 10, false),
        (11, 13, true),
        (11, 14, false),
    ] {
        for change in changes {
            let (at, clip) = next(column, row);
            let chain = is_chain((0, change(entering(8))), (at, change(clip)));
            assert_eq!(chain, expected, "{column} {row}");
        }
    }
    // Also after a pause, but not against the direction.
    assert!(is_chain((0, entering(8)), (22, still(11, 10, 10))));
    assert!(!is_chain((0, entering(8)), (23, still(11, 10, 10))));
    assert!(!is_chain((0, entering(8)), (4, still(0, 10, 10))));
}

#[test]
fn a_direction_needs_half_a_cell_of_way() {
    // The last frame has one cell in the next column: a third of a cell.
    let mut clip = vec![block(5, 10, 1, 2); 3];
    let more = [block(5, 10, 1, 2), block(6, 10, 1, 1)];
    clip.extend(vec![
        more.iter().flat_map(CellSet::iter).collect::<CellSet>();
        5
    ]);
    assert!(!is_chain((0, clip), (4, still(11, 10, 10))));
}

#[test]
fn a_track_that_stays_for_3_s_longer_than_the_next_one_did_not_move_on() {
    assert!(is_chain((0, entering(24)), (4, still(11, 10, 5))));
    assert!(!is_chain((0, entering(25)), (4, still(11, 10, 5))));
}

#[test]
fn a_chain_waits_for_the_second_frame_of_what_continues_it() {
    let blinking = |column| {
        let mut place = vec![block(column, 10, 2, 2); 6];
        (place[1], place[2]) = (QUIET, QUIET);
        place
    };
    // Each ends in its frame 5, and the next one begins 15 frames later.
    let clips: Vec<_> = (0..4)
        .flat_map(|n| [(0, 5), (20, 8), (40, 11)].map(|(at, c)| (n * 100 + at, blinking(c))))
        .collect();
    assert!(slot(&clips).is_empty());
}

#[test]
fn a_single_frame_does_not_begin_a_chain() {
    // With it, the track after it would span 4 cells.
    let mut shifting = vec![block(11, 10, 2, 2); 3];
    shifting.extend([block(12, 10, 2, 2); 3]);
    let clips: Vec<_> = (0..4)
        .flat_map(|n| {
            [
                (n * 100, vec![block(8, 10, 2, 2)]),
                (n * 100 + 1, shifting.clone()),
            ]
        })
        .collect();
    assert_eq!(slot(&clips), block(11, 10, 3, 2));
}

#[test]
fn many_drops_do_not_crowd_the_slot() {
    // 10 new drops in every frame, none where one was in the 3 frames before.
    let rain = clip(1500, |k| {
        let row = if k % 4.0 < 2.0 { 0 } else { 4 } + if k % 2.0 < 1.0 { 0 } else { 2 };
        (0..10).filter_map(|n| Cell::new(n * 2, row)).collect()
    });
    let wind = play(1, &in_windows(4, &vec![block(10, 15, 2, 2); 5]));
    let learned = hit_cells(&hits(&both(&rain, &wind))[0]);
    assert_eq!(learned, block(10, 15, 2, 2));
}

#[test]
fn what_goes_on_at_the_end_of_a_slot_is_judged_too() {
    // Too large, but it stays where it is.
    let sway = vec![block(5, 5, 5, 5); 3000];
    let slots = hits(&play(2, &[(0, sway)]));
    assert!(slots.iter().all(|slot| hit_cells(slot).is_empty()));
    let calm = hits(&play(2, &[(0, vec![block(5, 5, 6, 4); 3000])]));
    assert!(calm.iter().all(|slot| hit_cells(slot).len() == 24));
}

#[test]
fn what_a_track_did_before_the_slot_still_counts() {
    let mut person = clip(10, |k| area(k / 2.0, 10.0, 2, 4));
    person.extend(vec![area(5.0, 10.0, 2, 4); 1500]);
    let slots = hits(&play(2, &[(1480, person)]));
    assert!(hit_cells(&slots[1]).is_empty());
    let only_there = hits(&play(2, &[(1490, vec![area(5.0, 10.0, 2, 4); 1500])]));
    assert_eq!(hit_cells(&only_there[1]), block(5, 10, 2, 4));
}

/// On the safe side: the definition would look only at where the older track
/// began.
#[test]
fn a_chain_stays_when_its_track_joins_an_older_one() {
    let clips: Vec<_> = (0..4)
        .flat_map(|n| {
            let place = |column, frames| vec![block(column, 10, 2, 2); frames];
            let bridge = vec![block(8, 10, 5, 2); 3];
            [
                (0, place(5, 5)),
                (0, place(11, 15)),
                (8, place(8, 7)),
                (15, bridge),
            ]
            .map(|(at, clip)| (n * 100 + at, clip))
        })
        .collect();
    assert!(slot(&clips).is_empty());
    let without_the_link: Vec<_> = clips.into_iter().filter(|(at, _)| at % 100 != 8).collect();
    assert!(!slot(&without_the_link).is_empty());
}

#[test]
fn what_two_tracks_crossed_before_they_joined_is_crossed() {
    // The large one is there first; together they are too large.
    let mut small = vec![QUIET];
    small.extend([block(5, 10, 2, 2); 4]);
    small.extend([block(7, 10, 2, 2); 4]);
    small.push(block(7, 8, 9, 4));
    let mut clips = vec![(0, vec![block(10, 8, 6, 4); 10]), (0, small)];
    clips.extend((1..5).map(|n| (n * 100, vec![block(4, 10, 2, 2); 5])));
    assert!(slot(&clips).is_empty());
    clips.remove(1);
    assert_eq!(slot(&clips), block(4, 10, 2, 2));
}

#[test]
fn two_tracks_that_join_bring_what_each_has_moved() {
    let place = |column, width, frames| vec![block(column, 10, width, 2); frames];
    let clips: Vec<_> = (0..4)
        .flat_map(|n| {
            [
                (0, place(10, 2, 6)),
                (1, place(13, 2, 5)),
                (6, place(10, 3, 2)),
            ]
            .map(|(at, clip)| (n * 100 + at, clip))
        })
        .collect();
    assert_eq!(slot(&clips), block(10, 10, 5, 2));
}

#[test]
fn a_gust_is_not_lost_when_what_continues_it_passes() {
    // The second one goes on for 5 s and grows to 3 times its size.
    let mut growing = vec![block(13, 10, 2, 2); 13];
    growing.extend(vec![block(13, 7, 2, 7); 12]);
    let clips: Vec<_> = (0..4)
        .flat_map(|n| [(n * 100, vec![HERE(); 5]), (n * 100 + 15, growing.clone())])
        .collect();
    assert_eq!(slot(&clips), HERE());
}

#[test]
fn where_a_track_was_in_the_slot_before_is_not_crossed_any_more() {
    let mut person = clip(10, |k| area(k / 2.0, 10.0, 2, 4));
    person.extend(vec![area(5.0, 10.0, 2, 4); 1500]);
    let mut clips = vec![(1480, person)];
    clips.extend((0..4).map(|n| (1600 + n * 100, vec![block(0, 10, 2, 2); 5])));
    assert_eq!(hit_cells(&hits(&play(2, &clips))[1]), block(0, 10, 2, 2));
}

#[test]
fn a_chain_over_a_slot_end_still_counts() {
    let place = |column| vec![block(column, 10, 2, 2); 5];
    let mut clips = vec![(1480, place(5)), (1491, place(8))];
    // From here on something moves at 11 with short pauses.
    clips.extend((0..80).map(|n| (1501 + n * 10, place(11))));
    let slots = hits(&play(2, &clips));
    assert!(hit_cells(&slots[1]).is_empty());
    clips.remove(0);
    let slots = hits(&play(2, &clips));
    assert_eq!(hit_cells(&slots[1]), block(11, 10, 2, 2));
}

#[test]
fn each_slot_starts_without_cells() {
    let mut frames = play(1, &in_windows(4, &vec![HERE(); 5]));
    frames.extend(play(1, &in_windows(3, &vec![HERE(); 5])));
    let slots = hits(&frames);
    assert_eq!(hit_cells(&slots[0]), HERE());
    assert!(hit_cells(&slots[1]).is_empty());
}

/// Single cells, each a track of its own, for `frames` frames.
fn crowd(slot: &mut Slot, count: usize, first: u64) {
    let cells = Cell::all().filter(|cell| cell.column() % 2 == 0 && cell.row() % 2 == 0);
    let blobs: Vec<Blob> = (0..)
        .zip(cells.take(count))
        .map(|(id, cell)| Blob::for_test([cell].into_iter().collect(), TrackId::for_test(id)))
        .collect();
    let frame = ValidFrame::for_test(CellSet::EMPTY, false, &blobs, &[]);
    for number in 0..200 {
        let window = u16::try_from(number / 50).unwrap();
        slot.observe(first + number, &frame, window, &QUIET);
    }
    let ended: Vec<_> = (0..blobs.len())
        .map(|id| EndedTrack {
            id: TrackId::for_test(u64::try_from(id).unwrap()),
            first,
            last: first + 199,
        })
        .collect();
    slot.end_tracks(&ended, first + 202);
}

#[test]
fn too_many_tracks_spoil_their_slot_only() {
    let mut slot = Slot::new();
    let room = slot.bytes();
    crowd(&mut slot, MOST_TRACKS, 0);
    assert_eq!(hit_cells(&slot.finish().hits).len(), 128);
    slot.end_tracks(&[], 1000);
    crowd(&mut slot, MOST_TRACKS + 1, 1000);
    assert!(hit_cells(&slot.finish().hits).is_empty());
    slot.end_tracks(&[], 2000);
    crowd(&mut slot, 3, 2000);
    assert_eq!(hit_cells(&slot.finish().hits).len(), 3);
    assert_eq!(slot.bytes(), room);
}

/// Section 4 written down once more: all tracks of one slot are kept whole.
#[expect(
    clippy::too_many_lines,
    reason = "the definition is easier to compare in one piece"
)]
fn naive(frames: &[CellSet]) -> BTreeSet<Cell> {
    type Track = BTreeMap<usize, Vec<CellSet>>;
    let mut tracker = Tracker::new();
    let mut tracks: BTreeMap<TrackId, Track> = BTreeMap::new();
    for (at, cells) in frames.iter().enumerate() {
        tracker.observe(u64::try_from(at).unwrap(), cells);
        for join in tracker.joined() {
            for (at, blobs) in tracks.remove(&join.from).unwrap() {
                tracks
                    .get_mut(&join.into)
                    .unwrap()
                    .entry(at)
                    .or_default()
                    .extend(blobs);
            }
        }
        for blob in tracker.blobs() {
            let track = tracks.entry(blob.track()).or_default();
            track.entry(at).or_default().push(*blob.cells());
        }
    }
    let tracks: Vec<Track> = tracks.into_values().collect();
    let size = |blobs: &[CellSet]| f64::from(blobs.iter().map(CellSet::len).sum::<u32>());
    let centre = |blobs: &[CellSet]| {
        let cells = || blobs.iter().flat_map(CellSet::iter);
        let sum = |axis: fn(Cell) -> u8| cells().map(|c| f64::from(axis(c))).sum::<f64>();
        [
            sum(Cell::column) / size(blobs),
            sum(Cell::row) / size(blobs),
        ]
    };
    let way = |centres: &[[f64; 2]]| {
        let span = |axis: usize| {
            let values = || centres.iter().map(|c| c[axis]);
            values().fold(f64::MIN, f64::max) - values().fold(f64::MAX, f64::min)
        };
        span(0).max(span(1))
    };
    let far = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).abs().max((a[1] - b[1]).abs());
    let centres = |track: &Track| track.values().map(|b| centre(b)).collect::<Vec<_>>();

    let mut passing: Vec<bool> = tracks
        .iter()
        .map(|track| {
            let sizes: Vec<f64> = track.values().map(|blobs| size(blobs)).collect();
            let third = sizes.len() / 3;
            let median = |part: &[f64]| {
                let mut part = part.to_vec();
                part.sort_by(f64::total_cmp);
                part.get(part.len() / 2).copied().unwrap_or(0.0)
            };
            let (a, b) = (
                median(&sizes[..third]),
                median(&sizes[sizes.len() - third..]),
            );
            let way = way(&centres(track));
            let times = if way >= 2.0 { 1.7 } else { 3.0 };
            let swells = sizes.len() >= 9 && a.max(b) >= 6.0 && a.max(b) >= times * a.min(b) - 1e-9;
            way >= 4.0 || swells || track.values().flatten().any(|blob| blob.len() > 24)
        })
        .collect();

    let follows = |a: &Track, b: &Track| {
        let (start, end) = (*a.keys().next().unwrap(), *a.keys().last().unwrap());
        let begin = *b.keys().next().unwrap();
        if a.len() < 2 || b.len() < 2 || begin <= start || begin > end + 15 {
            return false;
        }
        let (from, last, to) = (centre(&a[&start]), centre(&a[&end]), centre(&b[&begin]));
        let edges = |blobs: &[CellSet]| {
            let ends = |axis: fn(Cell) -> u8| {
                let places = || {
                    blobs
                        .iter()
                        .flat_map(CellSet::iter)
                        .map(|c| i32::from(axis(c)))
                };
                (places().min().unwrap(), places().max().unwrap())
            };
            [ends(Cell::column), ends(Cell::row)]
        };
        let is_towards = || {
            let (own, other) = (edges(&a[&end]), edges(&b[&begin]));
            end <= b.keys().last().unwrap() + 15
                && [0, 1].into_iter().any(|axis| {
                    let moved = last[axis] - from[axis];
                    let distance = if moved > 0.0 {
                        other[axis].0 - own[axis].1
                    } else {
                        own[axis].0 - other[axis].1
                    };
                    moved.abs() >= 0.499
                        && (0..=5).contains(&distance)
                        && (last[1 - axis] - to[1 - axis]).abs() <= 3.0
                })
        };
        if begin <= end {
            let was = a.range(..=begin).next_back().unwrap().1;
            return far(centre(was), to) <= 3.0 || is_towards();
        }
        let float = |n: usize| f64::from(u32::try_from(n).unwrap());
        let ahead = float(begin - end) / float(end - start);
        let expected = [0, 1].map(|axis| last[axis] + (last[axis] - from[axis]) * ahead);
        far(last, to) <= 3.0 || (a.len() >= 3 && far(expected, to) <= 3.0) || is_towards()
    };
    let mut chains: Vec<usize> = (0..tracks.len()).collect();
    for (x, a) in tracks.iter().enumerate() {
        for (y, b) in tracks.iter().enumerate() {
            if follows(a, b) {
                let (old, new) = (chains[y], chains[x]);
                chains
                    .iter_mut()
                    .filter(|c| **c == old)
                    .for_each(|c| *c = new);
            }
        }
    }
    for chain in chains.iter().copied().collect::<BTreeSet<_>>() {
        let members = || (0..tracks.len()).filter(|x| chains[*x] == chain);
        let all: Vec<_> = members().flat_map(|x| centres(&tracks[x])).collect();
        if way(&all) >= 4.0 {
            members().for_each(|x| passing[x] = true);
        }
    }

    let cells = |track: &Track| {
        track
            .values()
            .flatten()
            .flat_map(CellSet::iter)
            .collect::<CellSet>()
    };
    let crossed: CellSet = tracks
        .iter()
        .zip(&passing)
        .filter(|(_, passes)| **passes)
        .flat_map(|(track, _)| cells(track).iter().collect::<Vec<_>>())
        .collect();
    let mut windows: BTreeMap<Cell, BTreeSet<usize>> = BTreeMap::new();
    for (track, _) in tracks
        .iter()
        .zip(&passing)
        .filter(|(t, p)| !**p && t.len() >= 3)
    {
        for (at, blobs) in track {
            for cell in blobs.iter().flat_map(CellSet::iter) {
                windows.entry(cell).or_default().insert(at / 50);
            }
        }
    }
    let hit = windows
        .into_iter()
        .filter(|(_, windows)| windows.len() >= 4);
    hit.map(|(cell, _)| cell)
        .filter(|c| !crossed.grown().contains(*c))
        .collect()
}

/// Things that appear, drift, grow, blink and meet in one corner of the picture.
fn busy_slot(seed: u32, things: u32, size: u8) -> Clip {
    let mut dice = Dice::new(seed);
    let mut clips = Vec::new();
    for _ in 0..things {
        let (column, row) = (between(&mut dice, 0.0, 24.0), between(&mut dice, 0.0, 18.0));
        let drift = [0.0, 0.0, 0.1, 0.3, 0.6][usize::try_from(dice.roll(5)).unwrap()];
        let grows = f64::from(dice.roll(3)) * 0.05;
        let blink = 2 + dice.roll(9);
        let width = i32::from(1 + u8::try_from(dice.roll(u32::from(size))).unwrap());
        let thing = clip(usize::try_from(2 + dice.roll(30)).unwrap(), |k| {
            if (k % f64::from(blink)) >= 7.0 {
                return QUIET;
            }
            let more = i32::from(k * grows >= 1.0) + i32::from(k * grows >= 2.0);
            area(column + drift * k, row, width + more, 2 + more)
        });
        let times = 1 + usize::try_from(dice.roll(6)).unwrap();
        let first = usize::try_from(dice.roll(200)).unwrap();
        for n in 0..times {
            let first = first + n * (60 + usize::try_from(dice.roll(150)).unwrap());
            if first + thing.len() < usize::from(SLOT_FRAMES) {
                clips.push((first, thing.clone()));
            }
        }
    }
    play(1, &clips)
}

fn as_set(hits: &Hits) -> BTreeSet<Cell> {
    hit_cells(hits).iter().collect()
}

/// With one difference, on the safe side: a chain is found when a track has 2
/// frames, and it stays when that track later joins an older one.
#[test]
fn a_slot_is_what_the_naive_version_says() {
    let (mut hit, mut empty, mut fewer) = (0, 0, 0);
    for seed in 0..20 {
        let frames = busy_slot(seed, 4 + seed % 30, 3);
        let expected = naive(&frames);
        let own = as_set(&hits(&frames)[0]);
        assert!(
            own.is_subset(&expected),
            "seed {seed}: {own:?} {expected:?}"
        );
        fewer += u32::from(own != expected);
        if expected.is_empty() {
            empty += 1;
        } else {
            hit += 1;
        }
    }
    assert!(hit >= 8 && empty >= 1, "{hit} {empty}");
    assert!(fewer <= 2, "{fewer} differ");
}

#[test]
fn a_camera_needs_about_0_7_megabytes() {
    use super::history::CellHistory;

    let bytes = Slot::new().bytes() + 2 * 768 * size_of::<CellHistory>();
    assert!((600_000..750_000).contains(&bytes), "{bytes}");
}
