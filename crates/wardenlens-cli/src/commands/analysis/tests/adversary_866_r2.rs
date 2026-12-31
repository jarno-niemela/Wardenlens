//! Attacks on the accounting and the movements of `analysis measure` (#866, round 2).

use std::fmt::Write as _;
use std::sync::atomic::AtomicBool;

use serde_json::Value;
use wardenlens_core::motion::{
    Activity, Blob, CellSet, Mode, MotionMask, Report, TrackId, ValidFrame,
};

use super::super::input::Segment;
use super::super::measure::Measures;
use super::super::reader::{Piece, play};
use super::{START, clip, recording, write};

/// One wrong bit in the time of one GOP, any of the 64, in a file of 40 s, the last GOP too: that GOP may be lost and the next
/// one with it, but not the rest of the file, and nothing is shown twice.
#[test]
fn a_wrong_bit_in_a_time_costs_two_gops_at_most() {
    let own = clip().1;
    let gops: Vec<_> = (0..20)
        .map(|n| (n * 2000, 100, own.iter().copied().take(20).collect()))
        .collect();
    let good = recording(&gops);
    let place = |n: usize| {
        let all = good.windows(4).enumerate().filter(|(_, w)| w == b"tfdt");
        all.map(|(at, _)| at + 8).nth(n).unwrap()
    };
    let dir = tempfile::tempdir().unwrap();
    let mut wrong = Vec::new();
    for which in [0, 3, 10, 18, 19] {
        for bit in 0..64 {
            let mut bytes = good.clone();
            bytes[place(which) + 7 - bit / 8] ^= 1 << (bit % 8);
            let first = write(dir.path(), "1", &bytes);
            let second = write(dir.path(), "2", &good);
            let segments = [(first, START), (second, START + 40_000)]
                .map(|(path, start)| Segment { path, start });
            let (mut played, mut twice) = (0, 0);
            play(&segments, &AtomicBool::new(false), |piece| {
                match piece {
                    Piece::Gop(gop) => played += gop.pictures.len() * 100,
                    Piece::Twice(_) => twice += 1,
                    Piece::Hole(_) => {}
                }
                true
            });
            if played < 76_000 || twice > 0 {
                wrong.push((which, bit, 80_000 - played, twice));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "(gop, bit, ms lost, times twice): {wrong:?}"
    );
}

fn below(state: &mut u64, n: u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    (*state >> 20) % n
}

/// Runs of 0 or 1 of random lengths.
fn runs(state: &mut u64, count: usize, off: u64, on: u64) -> Vec<bool> {
    let (mut all, mut is_on) = (Vec::new(), false);
    while all.len() < count {
        let most = if is_on { on } else { off };
        let length = usize::try_from(1 + below(state, most)).unwrap();
        all.extend(std::iter::repeat_n(is_on, length));
        is_on = !is_on;
    }
    all.truncate(count);
    all
}

fn measured(moves: &[bool], unknown: &[bool]) -> Value {
    let (mut mask, mut measures) = (MotionMask::new(), Measures::default());
    let cells: CellSet = super::measure::place(10, 10);
    let none = super::measure::nothing();
    let blob = [Blob::for_test(cells, TrackId::for_test(1))];
    for (n, (&moves, &unknown)) in (0_u32..).zip(moves.iter().zip(unknown)) {
        let activity = match (unknown, moves) {
            (true, _) => Activity::WarmingUp,
            (_, true) => Activity::Valid(ValidFrame::for_test(cells, false, &blob, &[])),
            _ => Activity::Valid(ValidFrame::for_test(none, false, &[], &[])),
        };
        let report = Report {
            frame: n.into(),
            mode: Mode::Day,
            is_plain: false,
            spread: 0,
            is_step_while_settling: false,
            is_repeat: false,
            ended: &[],
            activity,
        };
        let end = mask.observe(&report);
        measures.observe((&report, START + i64::from(n) * 200), false, &mask, end);
    }
    measures.json()["movement_without_a_pause"].clone()
}

/// First and last frame of each movement: pauses of up to 25 frames (5 s) belong to it.
fn truth(moves: &[bool]) -> Vec<(usize, usize)> {
    let mut all: Vec<(usize, usize)> = Vec::new();
    for (n, _) in moves.iter().enumerate().filter(|(_, m)| **m) {
        match all.last_mut() {
            Some((_, last)) if n - *last <= 25 => *last = n,
            _ => all.push((n, n)),
        }
    }
    all
}

/// Against what really moved: what is told is never longer, and if it is shorter there is a sign for it.
#[test]
fn a_movement_that_is_told_too_short_has_a_sign() {
    let state = &mut 866;
    let (mut exact, mut shorter) = (0, 0);
    for case in 0..28 {
        let moves = runs(state, 1500, 60, 200);
        let unknown = if case % 4 == 0 {
            vec![false; 1500]
        } else {
            runs(state, 1500, 400, 40)
        };
        let told = measured(&moves, &unknown);
        let number = |name: &str| usize::try_from(told[name].as_u64().unwrap()).unwrap();
        let longest =
            |all: &[(usize, usize)]| all.iter().map(|(a, b)| (b - a) / 5).max().unwrap_or(0);
        let all = truth(&moves);
        let seen: Vec<_> = all
            .iter()
            .copied()
            .filter(|&(a, b)| (a..=b).any(|n| moves[n] && !unknown[n]))
            .collect();
        let name = format!("case {case}: {told} {seen:?}");
        assert!(number("longest_s") <= longest(&all), "{name}");
        assert!(number("longest_bridged_s") >= number("longest_s"), "{name}");
        if case % 4 == 0 {
            assert_eq!(number("longest_s"), longest(&all), "{name}");
            assert_eq!(number("longest_bridged_s"), longest(&all), "{name}");
            // Only the last movement can be cut, by the end of the recording.
            let is_open = all.last().is_some_and(|&(_, last)| 1500 - last <= 25);
            assert_eq!(
                number("cut_by_unknown_frames"),
                usize::from(is_open),
                "{name}"
            );
            let count: u64 = told["lengths"]
                .as_object()
                .unwrap()
                .values()
                .map(|n| n.as_u64().unwrap())
                .sum();
            assert_eq!(usize::try_from(count).unwrap(), all.len(), "{name}");
            exact += 1;
        } else if number("longest_s") < longest(&seen) {
            assert!(number("cut_by_unknown_frames") > 0, "{name}");
            shorter += 1;
        }
    }
    assert!(exact == 7 && shorter > 5, "{exact} {shorter}");
}

/// Movement that goes on up to a decoder failure or a missing file is cut, also if nothing can be played after it.
#[tokio::test]
async fn a_movement_that_lost_video_ends_for_good_is_cut() {
    use super::run::{picture, pictures, pictures_with, run};
    let (calm, near, far) = (picture(&[]), picture(&[(100, 100)]), picture(&[(106, 100)]));
    // Calm for 10.4 s, longer than a warm-up and a hold time, then movement to the end at 12 s.
    let show = |n: u64| match n {
        0..52 => calm.as_slice(),
        _ if n.is_multiple_of(2) => &near,
        _ => &far,
    };
    let gops: Vec<_> = (0..6)
        .map(|g| (g * 2000, 200, (0..10).map(|n| show(g * 10 + n)).collect()))
        .collect();
    let mut cut = Vec::new();
    for (fails, second) in [(false, true), (false, false), (true, false)] {
        let dir = tempfile::tempdir().unwrap();
        let file = write(dir.path(), "1", &recording(&gops));
        let mut list = format!("a {START} {}\n", file.display());
        if !fails {
            let next = if second {
                write(dir.path(), "2", &recording(&gops[..1]))
            } else {
                dir.path().join("none")
            };
            writeln!(
                list,
                "a {} {}\na {} {}",
                START + 12_000,
                dir.path().join("none").display(),
                START + 24_000,
                next.display()
            )
            .unwrap();
        }
        let decoder = if fails {
            pictures_with(dir.path(), "", "exit 3 if ++$n == 58;")
        } else {
            pictures(dir.path(), "")
        };
        let report = run(&list, decoder).await.unwrap();
        let camera = &report["cameras"][0];
        let movement = &camera["learning"]["movement_without_a_pause"];
        cut.push((
            movement["cut_by_unknown_frames"].as_u64().unwrap(),
            movement["lengths"].to_string(),
            camera["not_played"]["count"].to_string(),
        ));
    }
    assert!(cut.iter().all(|(cut, ..)| *cut > 0), "{cut:?}");
}
