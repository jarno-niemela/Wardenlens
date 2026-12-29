//! The rule of `account.rs` over random lists of files and decoders.

use std::sync::atomic::AtomicBool;

use wardenlens_core::live::LiveFragment;

use super::super::account::{Account, Ending};
use super::super::feed::{Session, Taken};
use super::super::input::Segment;
use super::super::reader::{Cause, Gop, Hole, Piece, play};
use super::{START, clip, recording, write};

/// The same numbers in every run.
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) % n
    }

    fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }

    fn time(&mut self, from: i64, to: i64) -> i64 {
        from + i64::try_from(self.below(u64::try_from(to - from).unwrap())).unwrap()
    }
}

/// Files, and what is true about them.
struct Lab {
    segments: Vec<Segment>,
    /// The end of the last file.
    end: i64,
    /// The length of all GOPs that nothing is wrong with.
    good: i64,
    _dir: tempfile::TempDir,
}

type Gops = Vec<(u64, u32, Vec<&'static [u8]>)>;

/// Up to 4 GOPs of up to 3 s, with gaps.
fn some_gops(dice: &mut Dice) -> Gops {
    let own = clip().1;
    let (mut gops, mut at) = (Vec::new(), 0);
    for _ in 0..=dice.below(4) {
        let count = 1 + usize::try_from(dice.below(30)).unwrap();
        let pictures: Vec<_> = own.iter().copied().take(count).collect();
        gops.push((at, 100, pictures));
        at = end_of(gops.last().unwrap());
        if dice.one_in(3) {
            at += dice.below(5000);
        }
    }
    gops
}

fn end_of(gop: &(u64, u32, Vec<&[u8]>)) -> u64 {
    gop.0 + u64::try_from(gop.2.len()).unwrap() * 100
}

/// What is wrong with a file.
#[derive(Default)]
struct Fault {
    is_missing: bool,
    /// The GOPs that cannot be played.
    lost: Vec<usize>,
    /// The GOP whose last picture is hours long. It is taken for one of 200 ms, or up to the next video.
    long: Option<usize>,
}

/// Does one of five faults to the file, or none.
fn spoil(dice: &mut Dice, gops: &Gops, bytes: &mut Vec<u8>) -> Fault {
    let find = |bytes: &[u8], from: usize, name: &[u8]| {
        from + bytes[from..].windows(4).position(|w| w == name).unwrap()
    };
    let which = usize::try_from(dice.below(u64::try_from(gops.len()).unwrap())).unwrap();
    let tfdt = (0..=which).fold(0, |at, _| find(bytes, at, b"tfdt") + 4);
    let trun = find(bytes, tfdt, b"trun");
    let mut fault = Fault::default();
    match dice.below(10) {
        0 => (fault.is_missing, fault.lost) = (true, (0..gops.len()).collect()),
        1 => (*bytes, fault.lost) = (b"no video at all".to_vec(), (0..gops.len()).collect()),
        2 => {
            bytes.pop();
            fault.lost.push(gops.len() - 1);
        }
        // A table that the recorder does not write.
        3 => {
            bytes[trun + 6] = 0x0b;
            fault.lost.push(which);
        }
        // A time that is days off. A single GOP is where its file is, whatever its time says.
        4 if gops.len() > 1 => {
            bytes[tfdt + 6] = 1;
            fault.lost.push(which);
        }
        5 => {
            bytes[trun + 16 + (gops[which].2.len() - 1) * 12] = 0xf0;
            fault.long = Some(which);
        }
        _ => {}
    }
    fault
}

/// Up to 6 files with gaps between them, small steps, and faults of all kinds. The last one is good: how long a last file
/// is that cannot be read, nobody knows.
fn lab(dice: &mut Dice, overlaps: bool) -> Lab {
    let dir = tempfile::tempdir().unwrap();
    let ms = |ms: u64| i64::try_from(ms).unwrap();
    let (mut segments, mut good) = (Vec::new(), 0);
    let (mut start, mut end) = (START, START);
    let count = 1 + dice.below(6);
    for n in 0..count {
        let gops = some_gops(dice);
        let mut bytes = recording(&gops);
        let fault = if n + 1 == count {
            Fault::default()
        } else {
            spoil(dice, &gops, &mut bytes)
        };
        let path = write(dir.path(), &n.to_string(), &bytes);
        if fault.is_missing {
            std::fs::remove_file(&path).unwrap();
        }
        segments.push(Segment { path, start });
        end = start + ms(end_of(gops.last().unwrap()));
        let from = if overlaps { start + 1 } else { end };
        let next = if dice.one_in(2) {
            end
        } else {
            dice.time(from, end + 20_000)
        };
        for (n, gop) in gops.iter().enumerate() {
            if !fault.lost.contains(&n) {
                good += ms(end_of(gop) - gop.0);
            }
            if fault.long == Some(n) {
                let following = gops.get(n + 1).map_or(i64::MAX, |gop| ms(gop.0));
                good += (following.min(next - start) - ms(end_of(gop))).clamp(0, 100);
            }
        }
        start = next;
    }
    Lab {
        segments,
        end,
        good,
        _dir: dir,
    }
}

/// Plays the pieces to decoders that do what the dice say, as `Player::play` and the feed do.
fn account(lab: &Lab, dice: &mut Dice, failures: bool, stop_after: usize) -> (Account, i64) {
    let mut pieces = Vec::new();
    play(&lab.segments, &AtomicBool::new(false), |piece| {
        pieces.push(piece);
        true
    });
    let mut pieces = pieces.into_iter().peekable();
    let (mut account, mut fed, mut sessions) = (Account::new(START), 0, 0);
    while let Some(piece) = pieces.next() {
        let Some(gop) = account.pass(piece) else {
            continue;
        };
        let mut taken = Taken::default();
        taken.add(&gop);
        let has_failed = failures && dice.one_in(2);
        while !(has_failed && dice.one_in(3))
            && let Some(Piece::Gop(gop)) =
                pieces.next_if(|next| matches!(next, Piece::Gop(gop) if !gop.is_new))
        {
            taken.add(&gop);
        }
        fed += taken.ms;
        // Of what it got, a good decoder may keep a frame or two.
        let most = u64::try_from(taken.ms).unwrap().div_ceil(200);
        let frames = if has_failed {
            dice.below(most + 1)
        } else {
            most.saturating_sub(dice.below(3))
        };
        let session = Session {
            next: None,
            failure: None,
            taken,
            frames,
            waits: 0,
        };
        sessions += 1;
        let is_stopped = sessions == stop_after;
        let ending = match (is_stopped, has_failed) {
            (true, _) => Ending::Stopped,
            (_, true) => Ending::Failed,
            _ => Ending::Done,
        };
        account.session(&session, ending);
        if is_stopped {
            break;
        }
    }
    (account, fed)
}

fn assert_adds_up(account: &Account, case: &str) -> i64 {
    let (all, parts) = account.time();
    let sum: i64 = parts.iter().map(|(_, ms)| ms).sum();
    assert_eq!(all, sum, "{case}: {account:?}");
    // A file that begins early shows the end of the one before it again, also if a decoder had lost that.
    let early = -parts[3].1;
    assert_eq!(parts[3].0, "files_early");
    let mut before = START;
    for hole in &account.holes {
        assert!(
            before - early.min(1000) <= hole.from && hole.from <= hole.to,
            "{case}: {account:?}"
        );
        before = before.max(hole.to);
    }
    all
}

/// Every millisecond from the start of the first file to the end of the last one is analysed or in one hole.
#[test]
fn all_time_is_analysed_or_in_one_hole() {
    let dice = &mut Dice(866);
    for n in 0..600 {
        let lab = lab(dice, n % 2 == 0);
        let (account, _) = account(&lab, dice, n % 3 == 0, usize::MAX);
        let all = assert_adds_up(&account, &format!("list {n}"));
        // A last file that begins in video that was played before can end before it.
        if n % 2 == 1 {
            assert_eq!(all, lab.end - START, "list {n}: {account:?}");
        } else {
            assert!(all >= lab.end - START, "list {n}: {account:?}");
        }
    }
}

/// A fault costs what it is in, and no good video.
#[test]
fn no_good_video_is_left_out() {
    let dice = &mut Dice(1);
    for n in 0..600 {
        let lab = lab(dice, false);
        let (account, fed) = account(&lab, dice, false, usize::MAX);
        assert_eq!(fed, lab.good, "list {n}: {account:?}");
        assert_eq!(account.json()["shown_twice"]["count"], 0, "list {n}");
    }
}

/// After a stop the account ends with the last frame, and no decoder has failed by it.
#[test]
fn a_run_that_was_stopped_is_accounted_for_up_to_there() {
    let dice = &mut Dice(2);
    for n in 0..200 {
        let lab = lab(dice, true);
        let (account, _) = account(&lab, dice, false, 1);
        assert_adds_up(&account, &format!("list {n}"));
        let failed = |hole: &Hole| hole.why == Cause::DecoderFailed;
        assert!(!account.holes.iter().any(failed), "{n}: {account:?}");
    }
}

fn gop(at: i64, is_sync: bool) -> Piece {
    let picture = LiveFragment::new(0, 0, 180_000, is_sync, Vec::new().into());
    Piece::Gop(Gop {
        is_new: false,
        init: Vec::new(),
        pictures: vec![(at, picture)],
        step: 0,
        ms: 2000,
        end: at + 2000,
    })
}

/// After a failure the next decoder starts at a keyframe. The video before it is lost, and is told as one hole.
#[test]
fn a_new_decoder_starts_at_a_keyframe() {
    let mut account = Account::new(START);
    let session = |at: i64, frames| {
        let mut taken = Taken::default();
        let Piece::Gop(gop) = gop(at, true) else {
            unreachable!()
        };
        taken.add(&gop);
        Session {
            next: None,
            failure: None,
            taken,
            frames,
            waits: 1,
        }
    };
    assert!(account.pass(gop(START, true)).is_some());
    account.session(&session(START, 5), Ending::Failed);
    assert!(account.pass(gop(START + 2000, false)).is_none());
    assert!(account.pass(gop(START + 4000, true)).is_some());
    account.session(&session(START + 4000, 10), Ending::Done);
    // Without a failure the recorder may go on with any picture, and after another hole too.
    assert!(account.pass(gop(START + 6000, false)).is_some());
    account.session(&session(START + 6000, 9), Ending::Failed);
    let gap = Hole {
        from: START + 8000,
        to: START + 9000,
        why: Cause::Gap,
    };
    assert!(account.pass(Piece::Hole(gap)).is_none());
    assert!(account.pass(gop(START + 9000, false)).is_some());
    account.session(&session(START + 9000, 11), Ending::Done);
    let failed = |from, to| Hole {
        from: START + from,
        to: START + to,
        why: Cause::DecoderFailed,
    };
    assert_eq!(account.holes, [failed(1000, 4000), failed(7800, 8000), gap]);
    let told = account.json();
    assert_eq!(told["waits_for_the_decoder"], 4);
    // The last decoder gave a frame more than its video has.
    assert_eq!(told["time_ms"]["decoder_over"], -200);
    assert_eq!(told["time_ms"]["decoder_short"], 0);
    assert_eq!(assert_adds_up(&account, "keyframe"), 11_000);
}

/// The recording ends before a new decoder finds a keyframe.
#[test]
fn what_no_new_decoder_could_start_with_is_lost_too() {
    let mut account = Account::new(START);
    let taken = Taken {
        ms: 2000,
        late: 0,
        early: 0,
        end: START + 2000,
    };
    let session = Session {
        next: None,
        failure: None,
        taken,
        frames: 10,
        waits: 0,
    };
    account.session(&session, Ending::Failed);
    let Piece::Gop(mut last) = gop(START + 2300, false) else {
        unreachable!()
    };
    last.step = 300;
    assert!(account.pass(Piece::Gop(last)).is_none());
    assert_eq!(assert_adds_up(&account, "last"), 4300);
    let time = &account.json()["time_ms"];
    assert_eq!(
        (&time["not_played"], &time["files_late"]),
        (&2000.into(), &300.into())
    );
}

/// Up to a second at the end of a decoder is a frame that it kept. More is lost, and so is a video without any frame.
#[test]
fn what_a_decoder_keeps_is_told_from_a_second_on() {
    for (ms, frames, ends, lost) in [
        (3000, 15, 0, 0),
        (3000, 10, 1000, 0),
        (3200, 10, 0, 1200),
        (400, 0, 0, 400),
    ] {
        let taken = Taken {
            ms,
            late: 0,
            early: 0,
            end: START + ms,
        };
        let session = Session {
            next: None,
            failure: None,
            taken,
            frames,
            waits: 0,
        };
        let mut account = Account::new(START);
        account.session(&session, Ending::Done);
        let time = &account.json()["time_ms"];
        assert_eq!(time["decoder_short"], ends, "{ms} {frames}");
        assert_eq!(time["decoder_over"], 0, "{ms} {frames}");
        assert_eq!(time["not_played"], lost, "{ms} {frames}");
    }
}

/// One decoder keeps 800 ms and four give 200 ms too much: both sums are told.
#[test]
fn a_short_decoder_does_not_hide_one_that_gives_too_much() {
    let mut account = Account::new(START);
    for (n, frames) in (1..).zip([6, 11, 11, 11, 11]) {
        let taken = Taken {
            ms: 2000,
            late: 0,
            early: 0,
            end: START + n * 2000,
        };
        let session = Session {
            next: None,
            failure: None,
            taken,
            frames,
            waits: 0,
        };
        account.session(&session, Ending::Done);
    }
    let time = &account.json()["time_ms"];
    assert_eq!(
        (&time["decoder_short"], &time["decoder_over"]),
        (&800.into(), &(-800).into())
    );
    assert_adds_up(&account, "both");
}
