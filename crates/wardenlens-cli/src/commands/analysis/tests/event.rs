//! One recorded event and its verdict: small scenes from the files to the finding, and what is said when video is missing.
//!
//! The scenes are the regression of ADR 0017 section 10. They are drawn here and never were a camera's.

use std::path::Path;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;

use wardenlens_core::motion::{
    Activity, Blob, Finding, Mode, MotionMask, Report, TrackId, ValidFrame,
};
use wardenlens_decode::DecoderCommand;

use super::super::RunError;
use super::super::event::{EventTime, Unjudged, Watch, around, judge, survey};
use super::super::input::Segment;
use super::super::player::{Player, Window};
use super::super::reader::{Cause, Gop, Hole, Piece};
use super::measure::{nothing, place};
use super::run::{launcher, picture, pictures};
use super::{START, clips, recording, write};
use wardenlens_core::live::LiveFragment;

/// Frames in which nothing or one track moves, in infrared.
pub(super) fn report(frame: u64, blobs: &[Blob]) -> Report<'_> {
    let cells = blobs.first().map_or(nothing(), |blob| *blob.cells());
    Report {
        frame,
        mode: Mode::Infrared,
        is_plain: false,
        spread: 0,
        is_step_while_settling: false,
        is_repeat: false,
        ended: &[],
        activity: Activity::Valid(ValidFrame::for_test(cells, false, blobs, &[])),
    }
}

/// 25 hours of analysed frames: in 3 slots of each hour of `windy` the cloth at 100, 100 moves for 2 s of every 20 s.
pub(super) fn a_day(windy: &[u64], mut show: impl FnMut(&Report<'_>)) {
    let cloth = [Blob::for_test(place(10, 10), TrackId::for_test(1))];
    for frame in 0..25 * 18_000 {
        let is_windy = windy.contains(&(frame / 18_000)) && frame % 18_000 < 4500;
        let blobs: &[Blob] = if is_windy && frame % 100 < 10 {
            &cloth
        } else {
            &[]
        };
        show(&report(frame, blobs));
    }
}

/// The hours that are just enough to learn a place: 6 of them, the last one 24 hours after the first.
pub(super) const ENOUGH: [u64; 6] = [0, 1, 2, 3, 4, 24];

/// A stored mask that has learned the cloth.
pub(super) fn learned() -> &'static [u8] {
    static MASK: OnceLock<Vec<u8>> = OnceLock::new();
    MASK.get_or_init(|| {
        let mut mask = MotionMask::new();
        a_day(&ENOUGH, |report| {
            let _ = mask.observe(report);
        });
        // 2 by 2 cells and their border.
        assert_eq!(mask.area(Mode::Infrared).len(), 16);
        mask.to_bytes()
    })
}

/// A file of `seconds` with the picture that `show` gives for each frame, 5 per second.
pub(super) fn film<'a>(
    dir: &Path,
    name: &str,
    at: i64,
    seconds: u64,
    show: impl Fn(u64) -> &'a [u8],
) -> Segment {
    let gops = (0..seconds / 2).map(|n| {
        let frames = (n * 10..n * 10 + 10).map(&show);
        (n * 2000, 200, frames.collect())
    });
    Segment {
        path: write(dir, name, &recording(&gops.collect::<Vec<_>>())),
        start: START + at,
    }
}

/// An event from `start` to `end` seconds after START, which the engine closes 5 s later.
pub(super) fn event(start: i64, end: i64) -> EventTime {
    EventTime {
        start: START + start * 1000,
        close: START + end * 1000 + 5000,
    }
}

async fn result(
    decoder: DecoderCommand,
    files: &[Segment],
    event: EventTime,
) -> Result<Finding, Unjudged> {
    let mut player = Player::new(decoder, Arc::new(AtomicBool::new(false)));
    let result = judge(&mut player, learned(), None, "door", files, event).await;
    result.unwrap().map(|judged| judged.finding)
}

/// What the judge says of an event from second 12 to 14 of a scene.
async fn verdict<'a>(show: impl Fn(u64) -> &'a [u8]) -> Finding {
    let dir = tempfile::tempdir().unwrap();
    let file = film(dir.path(), "1", 0, 20, show);
    let decoder = pictures(dir.path(), "");
    result(decoder, &[file], event(12, 14)).await.unwrap()
}

/// Cloth that swings to and fro, as it did while the mask learned.
#[tokio::test]
async fn cloth_that_was_learned_is_usual_motion() {
    let (calm, near) = (picture(&[]), picture(&[(100, 100)]));
    let far = picture(&[(106, 100)]);
    let found = verdict(|tick| match tick {
        60..70 if tick % 2 == 0 => &near,
        60..70 => &far,
        _ => &calm,
    });
    assert_eq!(found.await, Finding::UsualMotion);
}

/// Somebody of 2 by 4 cells walks through the picture, and through the cloth, which moves.
#[tokio::test]
async fn somebody_who_crosses_the_picture_is_real() {
    let calm = picture(&[]);
    let walk: Vec<_> = (0..30)
        .map(|n| picture(&[(10 + n * 8, 90), (10 + n * 8, 110), (100 + n % 2 * 6, 100)]))
        .collect();
    let found = verdict(|tick| match tick {
        60..90 => &walk[usize::try_from(tick - 60).unwrap()],
        _ => &calm,
    });
    assert_eq!(found.await, Finding::MovedOutside);
}

/// An insect near the lens: a bar in one picture. The judge has no rule for streaks yet and takes one for doubt, so the event is
/// shown. #828 changes this line to a streak.
#[tokio::test]
async fn a_streak_is_shown() {
    let (calm, bar) = (picture(&[]), picture(&[(200, 40), (220, 40), (240, 40)]));
    let found = verdict(|tick| if tick == 62 { &bar } else { &calm });
    assert_eq!(found.await, Finding::SeenOutside);
}

/// A lamp that lights one side more than the other. The judge has no rule for that yet, so the event is shown. #828 changes
/// this line.
#[tokio::test]
async fn a_light_step_is_shown() {
    let (calm, mut lit) = (picture(&[]), picture(&[]));
    for row in lit[4..][..320 * 240].chunks_mut(320) {
        for (x, value) in row.iter_mut().enumerate() {
            *value += u8::try_from(x * 100 / 320).unwrap();
        }
    }
    let found = verdict(|tick| if tick < 62 { &calm } else { &lit });
    assert_eq!(found.await, Finding::LightChange);
}

/// Frames of 200 ms from second `from` to `to`, all calm, and what is said then.
fn watched(
    stretches: &[(i64, i64)],
    event: EventTime,
    holes: &[Hole],
) -> Result<Finding, Unjudged> {
    let mask = MotionMask::new();
    let (mut watch, mut frame) = (Watch::new(event), 0);
    for (from, to) in stretches {
        for at in (*from..=*to).step_by(200) {
            watch.observe(&report(frame, &[]), START + at, &mask);
            frame += 1;
        }
    }
    watch.finish(holes)
}

/// ADR 0017 section 10: 10 s before the event. After it, up to the last frame the judge looks at: 0.4 s after the close.
#[test]
fn an_event_needs_10_s_before_it_and_the_last_look() {
    let judged = Ok(Finding::NoEvidence);
    for (from, to, expected) in [
        (5000, 25_400, judged),
        (5200, 25_400, Err(Unjudged::NoVideo)),
        (5000, 25_200, Err(Unjudged::NoVideo)),
    ] {
        let found = watched(&[(from, to)], event(15, 20), &[]);
        assert_eq!(found, expected, "{from} {to}");
    }
}

/// Lost video, in seconds after START.
fn hole(from: i64, to: i64, why: Cause) -> Hole {
    Hole {
        from: START + from * 1000,
        to: START + to * 1000,
        why,
    }
}

#[test]
fn an_event_without_all_its_video_names_what_took_it() {
    use Cause::{DecoderFailed, Gap, MissingFile};
    // The event needs 5 to 25.4 s.
    let lost = |why| Err(Unjudged::Lost(why));
    let all = (0, 30_000);
    for (case, stretches, holes, expected) in [
        (
            "inside",
            vec![(0, 12_000), (14_000, 30_000)],
            vec![hole(12, 14, Gap)],
            lost(Gap),
        ),
        (
            "before",
            vec![(9000, 30_000)],
            vec![hole(0, 9, MissingFile)],
            lost(MissingFile),
        ),
        (
            "all",
            vec![],
            vec![hole(0, 40, DecoderFailed)],
            lost(DecoderFailed),
        ),
        // How long a last file would have been is not known.
        (
            "a last file",
            vec![(0, 11_800)],
            vec![hole(12, 12, MissingFile)],
            lost(MissingFile),
        ),
        // The end of the list, and a hole that has nothing to do with it.
        (
            "the end",
            vec![(3000, 11_800)],
            vec![hole(0, 3, Gap)],
            Err(Unjudged::NoVideo),
        ),
        (
            "the start",
            vec![(9000, 20_000)],
            vec![hole(20, 40, Gap)],
            Err(Unjudged::NoVideo),
        ),
        (
            "two",
            vec![(0, 11_800)],
            vec![
                hole(0, 0, Gap),
                hole(12, 14, MissingFile),
                hole(14, 40, Gap),
            ],
            lost(MissingFile),
        ),
        // The last frames of a decoder can be missing, up to a second.
        ("short", vec![(0, 4400)], vec![hole(5, 40, Gap)], lost(Gap)),
        (
            "short, and an older one",
            vec![(2000, 4400)],
            vec![hole(0, 2, MissingFile), hole(5, 40, Gap)],
            lost(Gap),
        ),
        (
            "shorter",
            vec![(0, 11_000)],
            vec![hole(12, 40, Gap)],
            lost(Gap),
        ),
        ("none", vec![all], vec![], Ok(Finding::NoEvidence)),
        (
            "elsewhere",
            vec![all],
            vec![hole(30, 40, Gap)],
            Ok(Finding::NoEvidence),
        ),
    ] {
        assert_eq!(
            watched(&stretches, event(15, 20), &holes),
            expected,
            "{case}"
        );
    }
}

/// A hole from before the 10 s of the event is its cause only if it is that of a last file, whose length is not known.
#[test]
fn a_hole_from_before_the_event_is_not_the_cause() {
    use Cause::{Gap, MissingFile};
    let none: &[(i64, i64)] = &[];
    for (stretches, holes, expected) in [
        (
            &[(0, 1800)][..],
            [hole(1, 2, Gap), hole(2, 2, MissingFile)],
            Unjudged::Lost(MissingFile),
        ),
        (
            none,
            [hole(0, 2, MissingFile), hole(2, 5, Gap)],
            Unjudged::NoVideo,
        ),
        (
            none,
            [hole(0, 0, MissingFile), hole(4, 6, Gap)],
            Unjudged::Lost(Gap),
        ),
    ] {
        let found = watched(stretches, event(15, 20), &holes);
        assert_eq!(found, Err(expected), "{holes:?}");
    }
}

/// A frame of a warm-up was played, but the judge can say nothing about it.
#[test]
fn an_event_with_a_warm_up_in_it_is_not_judged() {
    let mask = MotionMask::new();
    let mut watch = Watch::new(event(15, 20));
    for frame in 0..150 {
        let mut report = report(frame, &[]);
        if frame == 80 {
            report.activity = Activity::WarmingUp;
        }
        let at = START + i64::try_from(frame).unwrap() * 200;
        watch.observe(&report, at, &mask);
    }
    assert_eq!(watch.finish(&[]), Err(Unjudged::MissingFrames));
}

/// What a mask could filter depends on the mode, and only the frames of the event count: here those from 15 to 25.4 s.
#[test]
fn the_cells_are_those_of_the_mode_of_the_event() {
    let mask = MotionMask::from_bytes(learned()).unwrap();
    let judged = Ok(Finding::NoEvidence);
    let lost = Err(Unjudged::MissingFrames);
    // By day from one frame to another, where the mask has learned nothing, and a warm-up at a frame.
    for (day, warm_up, expected) in [
        (0..0, 200, (Some(16), judged)),
        (0..75, 200, (Some(16), judged)),
        (0..76, 200, (Some(0), judged)),
        (90..91, 200, (Some(0), judged)),
        (127..128, 200, (Some(0), judged)),
        (128..150, 200, (Some(16), judged)),
        (0..0, 127, (Some(16), lost)),
        (0..0, 128, (Some(16), judged)),
    ] {
        let mut watch = Watch::new(event(15, 20));
        for frame in 0..150 {
            let mut report = report(frame, &[]);
            if day.contains(&frame) {
                report.mode = Mode::Day;
            }
            if frame == warm_up {
                report.activity = Activity::WarmingUp;
            }
            let at = START + i64::try_from(frame).unwrap() * 200;
            watch.observe(&report, at, &mask);
        }
        let found = (watch.cells, watch.finish(&[]));
        assert_eq!(found, expected, "{day:?} {warm_up}");
    }
}

/// The service shows it for good, so frames that are missing after that change nothing.
#[test]
fn what_is_real_stays_so_when_frames_are_missed_later() {
    let mask = MotionMask::new();
    let away = [Blob::for_test(place(20, 5), TrackId::for_test(1))];
    let mut watch = Watch::new(event(15, 20));
    for frame in 0..150 {
        let is_moving = (80..90).contains(&frame);
        let mut report = report(frame, if is_moving { &away } else { &[] });
        if frame == 100 {
            report.activity = Activity::WarmingUp;
        }
        let at = START + i64::try_from(frame).unwrap() * 200;
        watch.observe(&report, at, &mask);
    }
    assert_eq!(watch.finish(&[]), Ok(Finding::MovedOutside));
}

/// The times are those of the event: what moves before the look-back or after the last look does not count.
#[test]
fn only_what_moves_during_the_event_counts() {
    let mask = MotionMask::new();
    let away = [Blob::for_test(place(20, 5), TrackId::for_test(1))];
    // The look-back of 3 s begins at 12 s, the event closes at 25 s, and the last frame is that at 25.4 s.
    for (from, to, expected) in [
        (11_400, 11_800, Finding::NoEvidence),
        (12_000, 12_400, Finding::MovedOutside),
        (25_000, 25_400, Finding::MovedOutside),
        // Two of these three frames, which is too little.
        (25_200, 25_600, Finding::NoEvidence),
        (25_600, 26_000, Finding::NoEvidence),
    ] {
        let mut watch = Watch::new(event(15, 20));
        for frame in 0..150 {
            let at = i64::try_from(frame).unwrap() * 200;
            let blobs: &[Blob] = if (from..=to).contains(&at) {
                &away
            } else {
                &[]
            };
            watch.observe(&report(frame, blobs), START + at, &mask);
        }
        assert_eq!(watch.finish(&[]), Ok(expected), "{from}");
    }
}

#[test]
fn only_the_files_around_an_event_are_read() {
    let files: Vec<_> = [0, 60, 120, 180, 240]
        .map(|start| Segment {
            path: start.to_string().into(),
            start,
        })
        .into();
    for (from, until, expected) in [
        (130, 170, 2..4), // the next one says where a missing one ends
        (120, 180, 2..5),
        (119, 179, 1..4),
        (-20, -10, 0..1),
        (-20, 300, 0..5),
        (250, 300, 4..5),
        (900, 999, 4..5),
    ] {
        let window = Window { from, until };
        assert_eq!(around(&files, window), &files[expected], "{from} {until}");
    }
    let window = Window { from: 0, until: 1 };
    assert_eq!(around(&[], window), &[]);
}

/// The clock went back, so two files show the same time. Then nobody knows in which of them the event was. The files are 0 to 80 s, one
/// that begins at 40 s, and one more with a break in it.
#[tokio::test]
async fn what_two_files_show_is_not_judged() {
    let dir = tempfile::tempdir().unwrap();
    let calm = picture(&[]);
    let first = film(dir.path(), "first", 0, 80, |_| &calm);
    let second = film(dir.path(), "second", 40_000, 60, |_| &calm);
    let frames = || vec![calm.as_slice(); 10];
    let gops = (0..22).chain(28..50).map(|n| (n * 2000, 200, frames()));
    let broken = Segment {
        path: write(dir.path(), "broken", &recording(&gops.collect::<Vec<_>>())),
        start: START,
    };
    let judged = Ok(Finding::NoEvidence);
    let overlap = Err(Unjudged::Lost(Cause::Overlap));
    // The event needs from 10 s before its start to 0.4 s after its close.
    for (file, start, close, expected) in [
        // Up to a second is only a border of files.
        (&first, 30_000, 40_600, judged),
        (&first, 30_000, 40_601, overlap),
        (&first, 45_000, 52_000, overlap),
        // The second file begins before all that is played.
        (&first, 72_000, 79_000, overlap),
        (&first, 88_999, 94_000, overlap),
        // Both show it, although the first one had a break where the second one began.
        (&broken, 62_000, 69_000, overlap),
    ] {
        let event = EventTime {
            start: START + start,
            close: START + close,
        };
        let files = [file.clone(), second.clone()];
        let found = result(pictures(dir.path(), ""), &files, event).await;
        assert_eq!(found, expected, "{start} {close}");
    }
}

/// The second file is there, but its rest is lost, and the event can have been in that. And one that has small steps between its GOPs
/// shows all of its time.
#[tokio::test]
async fn a_second_file_counts_with_all_its_time() {
    let dir = tempfile::tempdir().unwrap();
    let calm = picture(&[]);
    let first = film(dir.path(), "first", 0, 80, |_| &calm);
    let gops = |count: u64, every: u64, step: u32, pictures: usize| {
        let gops = (0..count).map(|n| (n * every, step, vec![calm.as_slice(); pictures]));
        recording(&gops.collect::<Vec<_>>())
    };
    let mut cut = gops(5, 2000, 200, 10);
    cut.truncate(cut.len() - 10);
    let small = gops(60, 1000, 196, 5);
    for (name, bytes) in [("cut", cut), ("small", small)] {
        let second = Segment {
            path: write(dir.path(), name, &bytes),
            start: START + 40_000,
        };
        let files = [first.clone(), second];
        let found = result(pictures(dir.path(), ""), &files, event(60, 62)).await;
        assert_eq!(found, Err(Unjudged::Lost(Cause::Overlap)), "{name}");
    }
}

/// The longest stretch counts, not the sum, and it goes on where a third file takes over.
#[test]
fn the_longest_stretch_that_two_files_show_is_found() {
    let dir = tempfile::tempdir().unwrap();
    let calm = picture(&[]);
    let film = |at: i64, seconds| {
        film(dir.path(), &format!("{at} {seconds}"), at, seconds, |_| {
            &calm
        })
    };
    let survey = |files: &[Segment], is_stopped: bool| {
        let window = Window {
            from: START,
            until: START + 100_000,
        };
        let needs = (window.from, window.until);
        let (played, twice) = survey(files, window, needs, &AtomicBool::new(is_stopped));
        (played.len(), twice)
    };
    let borders = [
        film(0, 10),
        film(9400, 10),
        film(18_500, 10),
        film(28_000, 10),
    ];
    assert_eq!(survey(&borders, false), (4, 900));
    let third = [
        film(0, 40),
        film(10_000, 4),
        film(14_000, 6),
        film(30_000, 8),
    ];
    assert_eq!(survey(&third, false), (4, 10_000));
    let three = [film(0, 40), film(10_000, 20), film(12_000, 4)];
    assert_eq!(survey(&three, false), (3, 20_000));
    assert_eq!(survey(&[film(0, 10), film(10_000, 10)], false), (2, 0));
    // A stopped run opens no more files.
    assert_eq!(survey(&three, true), (0, 0));
}

/// The same border from the other side: the last second of the first file is the first that the event needs.
#[tokio::test]
async fn an_event_after_the_overlap_is_judged() {
    let dir = tempfile::tempdir().unwrap();
    let calm = picture(&[]);
    let first = film(dir.path(), "first", 0, 80, |_| &calm);
    let second = film(dir.path(), "second", 40_000, 60, |_| &calm);
    let files = [first, second];
    let found = result(pictures(dir.path(), ""), &files, event(89, 89)).await;
    assert_eq!(found, Ok(Finding::NoEvidence));
}

/// A short file began since, but only the long one before it has the time of the event.
#[tokio::test]
async fn a_file_that_began_long_before_is_played() {
    let dir = tempfile::tempdir().unwrap();
    let calm = picture(&[]);
    let long = film(dir.path(), "long", 0, 80, |_| &calm);
    let short = film(dir.path(), "short", 40_000, 4, |_| &calm);
    let files = [long, short];
    let found = result(pictures(dir.path(), ""), &files, event(72, 74)).await;
    assert_eq!(found, Ok(Finding::NoEvidence));
}

/// A decoder can only start at a keyframe, and the pictures of a GOP belong together.
#[test]
fn a_window_begins_with_a_keyframe_and_has_whole_gops() {
    let gop = |from: i64, is_sync: bool| {
        let picture = LiveFragment::new(0, 0, 0, is_sync, Vec::new().into());
        Piece::Gop(Gop {
            is_new: false,
            init: Vec::new(),
            pictures: vec![(from, picture)],
            step: 0,
            ms: 10,
            end: from + 10,
        })
    };
    let hole = |from: i64, to: i64| {
        let why = Cause::Gap;
        Piece::Hole(Hole { from, to, why })
    };
    let pieces = [
        hole(0, 5),
        gop(5, true),
        gop(15, true),
        gop(25, false),
        gop(35, true),
        gop(45, false),
        Piece::Twice(3),
        hole(55, 60),
        gop(60, true),
        gop(61, true),
        gop(1, true),
    ];
    let mut played = Vec::new();
    let mut cut = Window {
        from: 25,
        until: 60,
    }
    .cut(|piece| {
        played.push(match piece {
            Piece::Gop(gop) => gop.end - gop.ms,
            Piece::Hole(hole) => -hole.to,
            Piece::Twice(_) => unreachable!(),
        });
        true
    });
    let goes_on: Vec<_> = pieces.into_iter().map(&mut cut).collect();
    drop(cut);
    // Not the GOP that ends where the window begins. The holes before it say what is missing.
    assert_eq!(played, [-5, 35, 45, -60, 60, 1]);
    assert_eq!(goes_on.iter().position(|goes_on| !goes_on), Some(9));
    // Who takes the pieces can end it too.
    assert!(!Window { from: 0, until: 60 }.cut(|_| false)(gop(5, true)));
}

/// Of a long file only what is around the event is decoded.
#[tokio::test]
async fn only_the_gops_of_a_window_are_played() {
    let dir = tempfile::tempdir().unwrap();
    let calm = picture(&[]);
    let file = film(dir.path(), "1", 0, 12, |_| &calm);
    let stop = Arc::new(AtomicBool::new(false));
    let mut player = Player::new(pictures(dir.path(), ""), stop);
    let window = Window {
        from: START + 3000,
        until: START + 5000,
    };
    let mut shown = Vec::new();
    let play = player.play("door", vec![file], Some(window), |frame| {
        shown.push(frame.at - START);
    });
    Box::pin(play).await.unwrap();
    // GOPs of 2 s.
    assert_eq!(shown, (2000..6000).step_by(200).collect::<Vec<_>>());
}

/// A missing file, one that is cut off, and a decoder that fails: from the files to the cause.
#[tokio::test]
async fn an_event_in_lost_video_is_not_judged() {
    let dir = tempfile::tempdir().unwrap();
    let calm = picture(&[]);
    let good = film(dir.path(), "good", 0, 6, |_| &calm);
    let missing = Segment {
        path: dir.path().join("none"),
        start: START + 6000,
    };
    let mut cut = recording(&clips(10));
    cut.truncate(cut.len() - 10);
    let cut = Segment {
        path: write(dir.path(), "cut", &cut),
        start: START,
    };
    let lost = |why| Err(Unjudged::Lost(why));
    let decoder = pictures(dir.path(), "");
    let files = [good, missing];
    let found = result(decoder, &files, event(15, 16)).await;
    assert_eq!(found, lost(Cause::MissingFile));
    let failing = launcher(dir.path(), "exit 3");
    let found = result(failing, &[cut], event(15, 16)).await;
    assert_eq!(found, lost(Cause::DecoderFailed));
}

#[tokio::test]
async fn a_stopped_run_and_a_damaged_mask_give_no_verdict() {
    let dir = tempfile::tempdir().unwrap();
    let decoder = launcher(dir.path(), "exit 3");
    let mut player = Player::new(decoder.clone(), Arc::new(AtomicBool::new(true)));
    let stopped = judge(&mut player, learned(), None, "door", &[], event(15, 16)).await;
    assert_eq!(stopped.unwrap(), Err(Unjudged::Stopped));
    let mut player = Player::new(decoder, Arc::new(AtomicBool::new(false)));
    let mask = &learned()[1..];
    let damaged = judge(&mut player, mask, None, "door", &[], event(15, 16)).await;
    assert!(matches!(damaged, Err(RunError::Mask(_))), "{damaged:?}");
    let nothing = judge(&mut player, learned(), None, "door", &[], event(15, 16)).await;
    assert_eq!(nothing.unwrap(), Err(Unjudged::NoVideo));
}

/// The service runs its work on several threads.
#[test]
fn the_service_can_call_it() {
    fn assert_send<T: Send>(_: &T) {}
    let decoder = DecoderCommand::new("/launcher", "/decoder").unwrap();
    let mut player = Player::new(decoder, Arc::new(AtomicBool::new(false)));
    assert_send(&judge(&mut player, &[], None, "door", &[], event(15, 16)));
}
