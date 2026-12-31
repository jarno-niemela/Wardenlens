use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use super::super::input::Segment;
use super::super::reader::{Cause, Hole, Piece, play, stretches};
use super::{START, clip, clips, recording, write};
use crate::test_support::ThreadLog;

/// What became of the files, in short: `(is new, first arrival, last arrival, pictures)` or the hole, times after START.
#[derive(Debug, PartialEq, Eq)]
enum Told {
    Gop(bool, i64, i64, usize),
    Hole(i64, i64, Cause),
    Twice(i64),
}
use Told::{Gop, Hole as Lost, Twice};

fn pieces(segments: &[Segment]) -> Vec<Piece> {
    let mut pieces = Vec::new();
    play(segments, &AtomicBool::new(false), |piece| {
        pieces.push(piece);
        true
    });
    pieces
}

fn told(files: &[(PathBuf, i64)]) -> Vec<Told> {
    let segments: Vec<_> = files
        .iter()
        .map(|(path, at)| Segment {
            path: path.clone(),
            start: START + at,
        })
        .collect();
    let tell = |piece| match piece {
        Piece::Gop(gop) => Gop(
            gop.is_new,
            gop.pictures[0].0 - START,
            gop.pictures.last().unwrap().0 - START,
            gop.pictures.len(),
        ),
        Piece::Hole(Hole { from, to, why }) => Lost(from - START, to - START, why),
        Piece::Twice(ms) => Twice(ms),
    };
    pieces(&segments).into_iter().map(tell).collect()
}

/// `bytes` as the first of two files, 3 s apart, the second one good.
fn first_of_two(bytes: &[u8]) -> Vec<Told> {
    let dir = tempfile::tempdir().unwrap();
    let first = write(dir.path(), "1", bytes);
    let second = write(dir.path(), "2", &recording(&clips(1)));
    told(&[(first, 0), (second, 3000)])
}

#[test]
fn a_gop_becomes_one_fragment_per_picture_with_the_same_bytes() {
    let dir = tempfile::tempdir().unwrap();
    // The recorder starts a file at media time 0; another start must not move the clock.
    let mut gops = clips(2);
    for gop in &mut gops {
        gop.0 += 7000;
    }
    let path = write(dir.path(), "1", &recording(&gops));
    let segments = [Segment { path, start: START }];
    let mut number = 0;
    for piece in pieces(&segments) {
        let Piece::Gop(gop) = piece else {
            panic!("{piece:?}");
        };
        assert_eq!(gop.init, clip().0);
        for ((at, picture), own) in gop.pictures.iter().zip(clip().1) {
            assert_eq!(*at, START + i64::try_from(number).unwrap() * 100);
            assert_eq!((picture.tfdt, picture.duration), (number * 9000, 9000));
            assert_eq!(picture.is_sync, number % 30 == 0);
            assert!(picture.bytes.ends_with(own), "picture {number}");
            number += 1;
        }
    }
    assert_eq!(number, 60);
}

#[test]
fn files_that_follow_each_other_are_one_video() {
    // Up to a second from the last picture, or a second early, is no gap.
    for start in [2000, 2900, 3000, 3100, 3900] {
        let dir = tempfile::tempdir().unwrap();
        let file = recording(&clips(1));
        let files = [
            (write(dir.path(), "1", &file), 0),
            (write(dir.path(), "2", &file), start),
        ];
        let expected = vec![
            Gop(true, 0, 2900, 30),
            Gop(false, start.max(2900), start + 2900, 30),
        ];
        assert_eq!(told(&files), expected, "{start}");
    }
}

#[test]
fn a_gap_between_files_and_inside_one_is_told() {
    let good = recording(&clips(1));
    let dir = tempfile::tempdir().unwrap();
    let files = [
        (write(dir.path(), "1", &good), 0),
        (write(dir.path(), "2", &good), 3901),
    ];
    let expected = vec![
        Gop(true, 0, 2900, 30),
        Lost(3000, 3901, Cause::Gap),
        Gop(true, 3901, 6801, 30),
    ];
    assert_eq!(told(&files), expected);

    let mut gops = clips(2);
    gops[1].0 += 60_000;
    let expected = vec![
        Gop(true, 0, 2900, 30),
        Lost(3000, 63_000, Cause::Gap),
        Gop(true, 63_000, 65_900, 30),
    ];
    let one = [(write(dir.path(), "3", &recording(&gops)), 0)];
    assert_eq!(told(&one), expected);
}

#[test]
fn video_that_two_files_show_is_played_once_and_told() {
    let dir = tempfile::tempdir().unwrap();
    let files = [
        (write(dir.path(), "1", &recording(&clips(2))), 0),
        (write(dir.path(), "2", &recording(&clips(3))), 1000),
    ];
    let expected = vec![
        Gop(true, 0, 2900, 30),
        Gop(false, 3000, 5900, 30),
        Twice(3000),
        Twice(2000),
        // The rest of a GOP that began in what was played.
        Lost(6000, 7000, Cause::Overlap),
        Gop(true, 7000, 9900, 30),
    ];
    assert_eq!(told(&files), expected);
}

/// What lies before a file that cannot be played is told too, and not as the fault of that file.
#[test]
fn the_gap_before_a_file_that_cannot_be_played_is_told() {
    let dir = tempfile::tempdir().unwrap();
    let good = write(dir.path(), "good", &recording(&clips(1)));
    let text = write(dir.path(), "text", b"this is no video at all, only text");
    for (path, why) in [
        (dir.path().join("none"), Cause::MissingFile),
        (text, Cause::DamagedFile),
    ] {
        let expected = vec![
            Gop(true, 0, 2900, 30),
            Lost(3000, 60_000, Cause::Gap),
            Lost(60_000, 63_000, why),
            Gop(true, 63_000, 65_900, 30),
        ];
        let files = [
            (good.clone(), 0),
            (path.clone(), 60_000),
            (good.clone(), 63_000),
        ];
        assert_eq!(told(&files), expected);
        let last = [(good.clone(), 0), (path, 60_000)];
        assert_eq!(
            told(&last)[1..],
            [Lost(3000, 60_000, Cause::Gap), Lost(60_000, 60_000, why)]
        );
    }
}

/// The recorder writes a time without video as a long picture. It is a hole, and the rest of the GOP needs a keyframe.
#[test]
fn a_long_picture_is_a_gap() {
    let init = clip().0.len();
    let one = recording(&clips(1)).len();
    let long = |ms: u32, picture: usize| {
        let place = init + distance(&recording(&clips(1)), init, b"trun") + 16 + picture * 12;
        let mut file = recording(&clips(1));
        file[place..place + 4].copy_from_slice(&(ms * 90).to_be_bytes());
        assert_eq!(file.len(), one);
        file
    };
    let play = |file: &[u8], next: i64| {
        let dir = tempfile::tempdir().unwrap();
        let files = [
            (write(dir.path(), "1", file), 0),
            (write(dir.path(), "2", &recording(&clips(1))), next),
        ];
        told(&files)
    };
    // Exactly a second is no gap for the analysis.
    let expected = vec![Gop(true, 0, 3800, 30), Gop(false, 3900, 6800, 30)];
    assert_eq!(play(&long(1000, 9), 3900), expected);
    let expected = vec![
        Gop(true, 0, 900, 10),
        Lost(1100, 5900, Cause::Gap),
        Lost(5900, 7900, Cause::NoKeyframe),
        Gop(true, 7900, 10_800, 30),
    ];
    assert_eq!(play(&long(5000, 9), 7900), expected);
    // The last picture of a file.
    let expected = vec![
        Gop(true, 0, 2900, 30),
        Lost(3100, 7900, Cause::Gap),
        Gop(true, 7900, 10_800, 30),
    ];
    assert_eq!(play(&long(5000, 29), 7900), expected);
    // The gap ends where the next video begins, if that is a little earlier.
    let expected = vec![
        Gop(true, 0, 2900, 30),
        Lost(3100, 7500, Cause::Gap),
        Gop(true, 7500, 10_400, 30),
    ];
    assert_eq!(play(&long(5000, 29), 7500), expected);
    // Hours that cannot be true cost no video of the next file.
    let expected = vec![
        Gop(true, 0, 900, 10),
        Lost(1100, 3000, Cause::DamagedFile),
        Gop(true, 3000, 5900, 30),
    ];
    assert_eq!(play(&long(40_000_000, 9), 3000), expected);
}

/// The time of one GOP is wrong: that GOP is lost, and nothing else.
#[test]
fn a_wrong_time_costs_one_gop() {
    let good = recording(&clips(4));
    let gop = |new: bool, at: i64| Gop(new, at, at + 2900, 30);
    for (wrong, hours) in [(0_usize, 5_u64), (1, 5), (2, 5), (3, 5), (2, 0), (3, 0)] {
        let mut file = good.clone();
        let mut at = 0;
        for _ in 0..=wrong {
            at += distance(&good, at, b"tfdt") + 4;
        }
        file[at + 4..at + 12].copy_from_slice(&(hours * 324_000_000).to_be_bytes());
        let dir = tempfile::tempdir().unwrap();
        let files = [
            (write(dir.path(), "1", &file), 0),
            (write(dir.path(), "2", &recording(&clips(1))), 12_000),
        ];
        let wrong = i64::try_from(wrong).unwrap();
        let expected: Vec<_> = (0..5)
            .map(|n| match n {
                _ if n == wrong => Lost(n * 3000, n * 3000 + 3000, Cause::DamagedFile),
                _ => gop(n == 0 || n == wrong + 1, n * 3000),
            })
            .collect();
        assert_eq!(told(&files), expected, "{wrong} {hours}");
        // The same in the last file, where no other one says how long it is.
        assert_eq!(told(&files[..1]), expected[..4], "{wrong} {hours}");
    }
}

/// A GOP after a gap is good, though the one after it says an earlier time.
#[test]
fn a_time_that_goes_back_does_not_cost_the_gop_before_it() {
    let mut gops = clips(3);
    gops[1].0 += 60_000;
    gops[2].0 = 0;
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "1", &recording(&gops));
    let expected = vec![
        Gop(true, 0, 2900, 30),
        Lost(3000, 63_000, Cause::Gap),
        Gop(true, 63_000, 65_900, 30),
        Lost(66_000, 69_000, Cause::DamagedFile),
    ];
    assert_eq!(told(&[(path, 0)]), expected);
}

/// The last picture of the GOP at `at` is hours long.
fn with_a_wrong_length(mut file: Vec<u8>, at: usize) -> Vec<u8> {
    let last = at + distance(&file, at, b"trun") + 16 + 29 * 12;
    file[last..last + 4].copy_from_slice(&u32::MAX.to_be_bytes());
    file
}

/// If its length is not true either, a GOP that cannot be played ends where the next one begins.
#[test]
fn a_wrong_length_costs_no_other_gop() {
    let one = recording(&clips(1)).len();
    let mut gops = clips(3);
    let table = patched(&recording(&gops), one, b"trun", 6, &[0x0b]);
    gops[1].0 += 360_000_000;
    for file in [table, recording(&gops)] {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "1", &with_a_wrong_length(file, one));
        let expected = vec![
            Gop(true, 0, 2900, 30),
            Lost(3000, 6000, Cause::DamagedFile),
            Gop(true, 6000, 8900, 30),
        ];
        assert_eq!(told(&[(path, 0)]), expected);
    }
    // The same of a GOP that begins in what was played.
    let dir = tempfile::tempdir().unwrap();
    let second = with_a_wrong_length(recording(&clips(2)), 0);
    let files = [
        (write(dir.path(), "1", &recording(&clips(1))), 0),
        (write(dir.path(), "2", &second), 1000),
    ];
    let expected = vec![
        Gop(true, 0, 2900, 30),
        Twice(2000),
        Lost(3000, 4000, Cause::Overlap),
        Gop(true, 4000, 6900, 30),
    ];
    assert_eq!(told(&files), expected);
}

/// What follows a GOP that was left out needs a keyframe, though no time is missing.
#[test]
fn video_after_a_gop_that_was_left_out_needs_a_keyframe() {
    let dir = tempfile::tempdir().unwrap();
    let one = recording(&clips(1)).len();
    let second = patched(
        &recording(&clips(2)),
        one,
        b"trun",
        24,
        &0x0101_0000_u32.to_be_bytes(),
    );
    let files = [
        (write(dir.path(), "1", &recording(&clips(1))), 0),
        (write(dir.path(), "2", &second), 0),
    ];
    let expected = vec![
        Gop(true, 0, 2900, 30),
        Twice(3000),
        Lost(3000, 6000, Cause::NoKeyframe),
    ];
    assert_eq!(told(&files), expected);
}

/// No file of the recorder is so large. It is refused before its boxes are looked at.
#[test]
fn a_file_over_1_gib_is_a_hole() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "1", &recording(&clips(1)));
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    file.set_len(1024 * 1024 * 1024 + 1).unwrap();
    let expected = vec![Lost(0, 0, Cause::TooLargeFile)];
    assert_eq!(told(&[(path, 0)]), expected);
}

#[test]
fn a_file_that_was_cut_off_is_played_up_to_there() {
    let whole = recording(&clips(2));
    let one = recording(&clips(1)).len();
    // Into the moof, its header, the mdat, its header, and the last byte of it.
    for end in [one + 4, one + 8, one + 100, one + 700, whole.len() - 1] {
        let expected = vec![
            Gop(true, 0, 2900, 30),
            Lost(3000, 6000, Cause::CutOffFile),
            Gop(true, 6000, 8900, 30),
        ];
        let dir = tempfile::tempdir().unwrap();
        let first = write(dir.path(), "1", &whole[..end]);
        let second = write(dir.path(), "2", &recording(&clips(1)));
        assert_eq!(told(&[(first, 0), (second, 6000)]), expected, "{end}");
    }
}

/// The second GOP is 2 s late and takes the place of the third. Only one file has that, so nothing is shown twice.
#[test]
fn a_gop_in_the_place_of_the_next_one_is_damage() {
    let mut gops = clips(3);
    gops[1].0 += 2000;
    let dir = tempfile::tempdir().unwrap();
    let files = [
        (write(dir.path(), "1", &recording(&gops)), 0),
        (write(dir.path(), "2", &recording(&clips(1))), 9000),
    ];
    let expected = vec![
        Gop(true, 0, 2900, 30),
        Lost(3000, 5000, Cause::Gap),
        Gop(true, 5000, 7900, 30),
        Lost(8000, 9000, Cause::DamagedFile),
        Gop(true, 9000, 11_900, 30),
    ];
    let log = ThreadLog::start();
    assert_eq!(told(&files), expected);
    assert_eq!(log.matching(&["damaged_file"]).len(), 1);
}

/// A GOP that begins after a gap and ends more than a second after the next file begins has a wrong time. At a second it is
/// played, since files overlap a little.
#[test]
fn a_last_gop_that_a_wrong_time_pushes_into_the_next_file_is_damage() {
    for (late, is_played) in [(2000, true), (2001, false)] {
        let mut gops = clips(2);
        gops[1].0 += late;
        let dir = tempfile::tempdir().unwrap();
        let files = [
            (write(dir.path(), "1", &recording(&gops)), 0),
            (write(dir.path(), "2", &recording(&clips(1))), 7000),
        ];
        let log = ThreadLog::start();
        let pieces = told(&files);
        let expected = if is_played {
            vec![
                Gop(true, 0, 2900, 30),
                Lost(3000, 5000, Cause::Gap),
                Gop(true, 5000, 7900, 30),
                Gop(false, 7900, 9900, 30),
            ]
        } else {
            vec![
                Gop(true, 0, 2900, 30),
                Lost(3000, 6000, Cause::DamagedFile),
                Lost(6000, 7000, Cause::Gap),
                Gop(true, 7000, 9900, 30),
            ]
        };
        assert_eq!(pieces, expected, "{late}");
        let warnings = log.matching(&["damaged_file"]);
        assert_eq!(warnings.len(), usize::from(!is_played), "{late}");
    }
}

/// How far after `from` the box is.
fn distance(file: &[u8], from: usize, name: &[u8]) -> usize {
    file[from..].windows(4).position(|w| w == name).unwrap()
}

/// `file` with `new` in place of the first `old` after `from`.
fn patched(file: &[u8], from: usize, old: &[u8], skip: usize, new: &[u8]) -> Vec<u8> {
    let mut file = file.to_vec();
    let at = file[from..].windows(old.len()).position(|w| w == old);
    let at = from + at.unwrap() + skip;
    file[at..at + new.len()].copy_from_slice(new);
    file
}

#[test]
fn a_file_that_cannot_be_played_is_a_hole_with_its_cause() {
    let good = recording(&clips(1));
    let (init, _) = clip();
    let cases: [(&str, Vec<u8>, Cause); 11] = [
        ("empty", vec![], Cause::DamagedFile),
        (
            "no mp4",
            b"this is no video at all, only text".to_vec(),
            Cause::DamagedFile,
        ),
        (
            "cut off in the init segment",
            init[..init.len() - 5].to_vec(),
            Cause::CutOffFile,
        ),
        (
            "cut off after the init segment",
            init.to_vec(),
            Cause::DamagedFile,
        ),
        (
            "cut off in the first gop",
            good[..good.len() - 5].to_vec(),
            Cause::CutOffFile,
        ),
        (
            "another codec",
            patched(&good, 0, b"avcC", 0, b"hvcC"),
            Cause::UnsupportedCodec,
        ),
        (
            "another clock",
            patched(&good, 0, b"mdhd", 16, &1000_u32.to_be_bytes()),
            Cause::UnsupportedTimescale,
        ),
        (
            "no durations",
            patched(&good, init.len(), b"trun", 6, &[6]),
            Cause::DamagedFile,
        ),
        (
            "pictures after the end",
            patched(&good, init.len(), b"trun", 20, &[0x7f]),
            Cause::DamagedFile,
        ),
        (
            "data elsewhere",
            patched(&good, init.len(), b"trun", 15, &[0]),
            Cause::DamagedFile,
        ),
        (
            "no keyframe",
            patched(
                &good,
                init.len(),
                b"trun",
                24,
                &0x0101_0000_u32.to_be_bytes(),
            ),
            Cause::NoKeyframe,
        ),
    ];
    for (name, bytes, why) in cases {
        let expected = vec![Lost(0, 3000, why), Gop(true, 3000, 5900, 30)];
        assert_eq!(first_of_two(&bytes), expected, "{name}");
    }
}

/// The second GOP of a file, so that it needs no keyframe: a table that the recorder does not write is never guessed at.
#[test]
fn a_gop_with_another_table_is_a_hole() {
    let (one, two) = (recording(&clips(1)).len(), recording(&clips(2)));
    let mdat = one + two[one..].windows(4).position(|w| w == b"mdat").unwrap() - 4;
    // 8 bytes at `at` in the mdat that the table does not name.
    let longer = |at: usize| {
        let mut file = two.clone();
        let size = u32::try_from(two.len() - mdat + 8).unwrap();
        file[mdat..mdat + 4].copy_from_slice(&size.to_be_bytes());
        file.splice(at..at, [0; 8]);
        file
    };
    let offset = u32::try_from(mdat - one + 16).unwrap().to_be_bytes();
    let moved = patched(&longer(mdat + 8), one, b"trun", 12, &offset);
    for (name, file) in [
        ("order of display", patched(&two, one, b"trun", 6, &[0x0b])),
        ("more at the end", longer(two.len())),
        ("more before the first picture", moved),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "1", &file);
        let expected = vec![Gop(true, 0, 2900, 30), Lost(3000, 6000, Cause::DamagedFile)];
        assert_eq!(told(&[(path, 0)]), expected, "{name}");
    }
}

/// Any wrong byte in a header: no panic, and either all pictures are played or something is told as lost.
#[test]
fn no_wrong_byte_loses_a_picture_silently() {
    let good = recording(&clips(2));
    let one = recording(&clips(1)).len();
    let init = clip().0.len();
    let dir = tempfile::tempdir().unwrap();
    // The init segment, and the moof of each GOP: 100 bytes and 12 for each of the 30 pictures.
    let headers = (0..init + 480).chain(one..one + 480);
    for (at, byte) in headers.flat_map(|at| [0, 1, 0x7f, 0xff].map(|byte| (at, byte))) {
        let mut file = good.clone();
        file[at] = byte;
        let path = write(dir.path(), "1", &file);
        let told = told(&[(path, 0)]);
        let pictures = told.iter().map(|piece| match piece {
            Gop(_, _, _, pictures) => *pictures,
            Lost(..) | Twice(_) => 0,
        });
        let is_told = told.iter().any(|piece| matches!(piece, Lost(..)));
        assert!(
            is_told || pictures.sum::<usize>() == 60,
            "{at} {byte}: {told:?}"
        );
    }
}

/// The recorder ends a GOP at 16 MiB. A larger one than 32 MiB is not read into memory.
#[test]
fn a_gop_is_read_up_to_32_mib() {
    let limit = 32 * 1024 * 1024;
    // 5 pictures, since one has at most 8 MiB.
    let gop = |size: usize| {
        let sizes = [size / 5, size / 5, size / 5, size / 5, size - size / 5 * 4];
        let pictures = sizes.map(|size| {
            let mut picture = vec![1; size];
            let length = u32::try_from(size - 4).unwrap();
            picture[..4].copy_from_slice(&length.to_be_bytes());
            picture
        });
        recording(&[(0, 600, pictures.iter().map(Vec::as_slice).collect())])
    };
    let head = gop(100).len() - clip().0.len() - 100;
    assert_eq!(first_of_two(&gop(limit - head))[0], Gop(true, 0, 2400, 5));
    let larger = first_of_two(&gop(limit - head + 1));
    assert_eq!(larger[0], Lost(0, 3000, Cause::DamagedFile));
}

/// The end of a file that was cut off can be later than the start of the next one: what it showed is not shown again.
#[test]
fn a_file_that_was_cut_off_late_does_not_turn_the_time_back() {
    let dir = tempfile::tempdir().unwrap();
    let whole = recording(&clips(3));
    let first = write(dir.path(), "1", &whole[..whole.len() - 1]);
    let second = write(dir.path(), "2", &recording(&clips(3)));
    let expected = vec![
        Gop(true, 0, 2900, 30),
        Gop(false, 3000, 5900, 30),
        Lost(6000, 6000, Cause::CutOffFile),
        Twice(3000),
        Gop(true, 6000, 8900, 30),
        Gop(false, 9000, 11_900, 30),
    ];
    assert_eq!(told(&[(first, 0), (second, 3000)]), expected);
}

#[test]
fn a_file_that_cannot_be_opened_is_a_hole_with_its_cause() {
    let dir = tempfile::tempdir().unwrap();
    let good = write(dir.path(), "good", &recording(&clips(1)));
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&good, &link).unwrap();
    for (path, why) in [
        (dir.path().join("none"), Cause::MissingFile),
        (link, Cause::UnreadableFile),
        (dir.path().to_owned(), Cause::UnreadableFile),
    ] {
        // It is as long as the time to the next file, but no longer than a file can be.
        let near = told(&[(path.clone(), 0), (good.clone(), 5000)]);
        assert_eq!(near[0], Lost(0, 5000, why));
        let far = told(&[(path.clone(), 0), (good.clone(), 5_000_000)]);
        assert_eq!(far[0], Lost(0, 600_000, why));
        assert_eq!(far[1], Lost(600_000, 5_000_000, Cause::Gap));
        // Nobody knows how long the last file was.
        assert_eq!(told(&[(path, 0)]), vec![Lost(0, 0, why)]);
    }
}

#[test]
fn another_parameter_set_starts_a_new_video() {
    let dir = tempfile::tempdir().unwrap();
    let good = recording(&clips(1));
    // The level in the avcC.
    let other = patched(&good, 0, b"avcC", 7, &[0x1f]);
    let files = [
        (write(dir.path(), "1", &good), 0),
        (write(dir.path(), "2", &other), 3000),
        (write(dir.path(), "3", &other), 6000),
    ];
    let expected = vec![
        Gop(true, 0, 2900, 30),
        Gop(true, 3000, 5900, 30),
        Gop(false, 6000, 8900, 30),
    ];
    assert_eq!(told(&files), expected);
}

#[test]
fn it_ends_when_it_is_told_to() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "1", &recording(&clips(3)));
    let segments = [START, START + 9000].map(|start| Segment {
        path: path.clone(),
        start,
    });
    let count = |stop: bool, most: usize| {
        let mut count = 0;
        play(&segments, &AtomicBool::new(stop), |_| {
            count += 1;
            count < most
        });
        count
    };
    assert_eq!(count(false, 100), 6);
    assert_eq!(count(false, 2), 2);
    assert_eq!(count(true, 100), 0);
}

/// The input is only read: the same bytes, times and names afterwards.
#[test]
fn a_read_only_directory_is_enough_and_stays_as_it_is() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "1", &recording(&clips(1)));
    let mode = |path: &std::path::Path, mode| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    mode(&path, 0o400);
    mode(dir.path(), 0o500);
    let state = || {
        let meta = std::fs::metadata(&path).unwrap();
        let names = std::fs::read_dir(dir.path()).unwrap().count();
        let bytes = std::fs::read(&path).unwrap();
        (bytes, meta.mtime_nsec(), meta.ctime_nsec(), names)
    };
    let before = state();
    let told = told(&[(path.clone(), 0)]);
    let after = state();
    mode(dir.path(), 0o700);
    assert_eq!(told, vec![Gop(true, 0, 2900, 30)]);
    assert_eq!(before, after);
}

/// Small steps are part of a stretch. Times that go back in one file are no second file, and no file is longer than 600 s, whatever its last GOP says.
#[test]
fn the_stretches_of_a_file_are_in_order_and_apart() {
    let dir = tempfile::tempdir().unwrap();
    let picture = clip().1[0];
    let gop = |at: u64, pictures: usize| (at, 200, vec![picture; pictures]);
    let gops = [
        gop(0, 10),
        gop(1000, 1),
        gop(4000, 10),
        gop(2500, 1),
        gop(6000, 10),
        gop(9000, 5),
        gop(11_001, 5),
        gop(599_000, 10),
    ];
    let stretches = |path: PathBuf, next: Option<i64>| {
        let next = next.map(|next| START + next);
        let found = stretches(&Segment { path, start: START }, next).into_iter();
        let after = found.map(|(from, to)| (from - START, to - START));
        after.collect::<Vec<_>>()
    };
    let expected = [
        (0, 2700),
        (4000, 10_000),
        (11_001, 12_001),
        (599_000, 600_000),
    ];
    let bytes = recording(&gops);
    let file = write(dir.path(), "file", &bytes);
    assert_eq!(stretches(file, Some(20_000)), expected);
    // What a lost file had is not known, but it ended before the next one began.
    let none = dir.path().join("none");
    for (next, until) in [
        (Some(20_000), 20_000),
        (Some(700_000), 600_000),
        (None, 600_000),
    ] {
        assert_eq!(stretches(none.clone(), next), [(0, until)]);
    }
    let cut = |count: usize| {
        let bytes = recording(&gops[..count]);
        write(dir.path(), "cut", &bytes[..bytes.len() - 10])
    };
    // After a second of calm the lost rest begins. It cannot end before it.
    assert_eq!(stretches(cut(3), Some(20_000)), [(0, 20_000)]);
    assert_eq!(stretches(cut(3), Some(1000)), [(0, 2000)]);
}
