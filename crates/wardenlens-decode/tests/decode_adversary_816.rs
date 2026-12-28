//! Attacks on the supervisor: retimed video through a real ffmpeg, join bursts, tiny writes and two decoders at once.

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::print_stderr,
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "test code: helpers outside #[test] fns on synthetic data; panics are failures"
)]

mod common;

use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use bytes::Bytes;
use common::{Fake, FakeVideo, Step, next_frame, session, start, video};
use wardenlens_core::live::LiveEndReason;
use wardenlens_core::time::{MonoMs, MonotonicClock};
use wardenlens_decode::{DECODER_ARGS, DecodeEnd, DecoderEvent, Frame, supervise};

/// How long ffmpeg may be busy with a fragment before the next one comes.
const IDLE: std::time::Duration = std::time::Duration::from_millis(50);

const CLIP: &[u8] = include_bytes!("fixtures/moving.mp4");

fn ffmpeg() -> Option<Fake> {
    let found = Command::new("ffmpeg").arg("-version").output();
    if !found.is_ok_and(|o| o.status.success()) {
        assert!(
            std::env::var_os("WARDENLENS_REQUIRE_DECODER").is_none_or(|v| v != "1"),
            "WARDENLENS_REQUIRE_DECODER=1, but ffmpeg cannot be run"
        );
        eprintln!("SKIPPED: ffmpeg cannot be run");
        return None;
    }
    let path = std::env::var("PATH").unwrap();
    let args: Vec<_> = DECODER_ARGS.iter().map(|a| format!("'{a}'")).collect();
    Some(Fake::new(&format!(
        "PATH='{path}' exec ffmpeg {}",
        args.join(" ")
    )))
}

/// The init segment and the 30 fragments of the clip, one picture each.
fn clip() -> (Bytes, Vec<Vec<u8>>) {
    let first = CLIP.windows(4).position(|w| w == b"moof").unwrap() - 4;
    let (init, mut rest) = CLIP.split_at(first);
    let size = |b: &[u8]| usize::try_from(u32::from_be_bytes(b[..4].try_into().unwrap())).unwrap();
    let mut fragments = Vec::new();
    while rest.get(4..8) == Some(b"moof") {
        let moof = size(rest);
        let both = moof + size(&rest[moof..]);
        fragments.push(rest[..both].to_vec());
        rest = &rest[both..];
    }
    assert_eq!(fragments.len(), 30);
    (Bytes::copy_from_slice(init), fragments)
}

/// Sets the 64-bit `tfdt` of a fragment.
fn at(mut bytes: Vec<u8>, tfdt: u64) -> Bytes {
    let i = bytes.windows(4).position(|w| w == b"tfdt").unwrap();
    assert_eq!(bytes[i + 4], 1, "tfdt version");
    bytes[i + 8..i + 16].copy_from_slice(&tfdt.to_be_bytes());
    Bytes::from(bytes)
}

/// Milliseconds that go on by `step` at each look.
struct Ticking {
    now: AtomicU64,
    step: u64,
}

impl MonotonicClock for Ticking {
    fn now(&self) -> MonoMs {
        MonoMs::from_millis(self.now.fetch_add(self.step, Ordering::SeqCst))
    }
}

/// Decodes the clip with its pictures at `times` (ticks) at live pace: a fragment comes when the frames are out up to `held` pictures before it, or
/// when ffmpeg gives none without more video. The service's clock goes on by `step` ms per fragment. The pictures in `damaged` hold nothing that can be
/// decoded.
async fn decode(
    fake: &Fake,
    times: &[u64],
    step: u64,
    held: usize,
    damaged: std::ops::Range<usize>,
) -> (Vec<Frame>, DecodeEnd) {
    let (init, fragments) = clip();
    let (count, seen) = tokio::sync::watch::channel(0);
    let mut steps = Vec::new();
    for (i, (bytes, &tfdt)) in fragments.into_iter().zip(times).enumerate() {
        if i > held {
            let mut last = i - held - 1;
            if !damaged.is_empty() {
                last = last.min(damaged.start - 1);
            }
            let due = (times[last] - times[0]) / 18_000;
            steps.push(Step::AfterFrames(due as usize, IDLE, seen.clone()));
        }
        let bytes = if damaged.contains(&i) {
            spoil(bytes)
        } else {
            bytes
        };
        steps.push(Step::Fragment {
            tfdt,
            duration: times.get(i + 1).map_or(3600, |n| (n - tfdt) as u32),
            bytes: at(bytes, tfdt),
        });
    }
    steps.push(Step::End(LiveEndReason::Shutdown));
    play(fake, &init, steps, step, count).await
}

/// Runs one session with a clock that goes on by `step` ms per fragment, and tells `count` how many frames came.
async fn play(
    fake: &Fake,
    init: &Bytes,
    steps: Vec<Step>,
    step: u64,
    count: tokio::sync::watch::Sender<usize>,
) -> (Vec<Frame>, DecodeEnd) {
    let init = init.clone();
    let clock = Ticking {
        now: AtomicU64::new(1000),
        step,
    };
    let (mut decoder, work) = supervise(fake.command(), clock, move || {
        let video = FakeVideo::new(init.clone(), steps.clone());
        async move { Ok(video) }
    });
    tokio::spawn(work);
    let mut frames = Vec::new();
    loop {
        match common::next(&mut decoder).await {
            DecoderEvent::Frame(frame) => frames.push(frame),
            DecoderEvent::Ended(ended) => return (frames, ended.cause),
            other => panic!("unknown event {other:?}"),
        }
        assert!(frames.len() < 200, "frames without end");
        count.send_replace(frames.len());
    }
}

/// Zeroes every NAL unit of a fragment, so that its boxes are right and its picture is lost.
fn spoil(mut bytes: Vec<u8>) -> Vec<u8> {
    let mut from = bytes.windows(4).position(|w| w == b"mdat").unwrap() + 4;
    while from + 4 < bytes.len() {
        let size = u32::from_be_bytes(bytes[from..from + 4].try_into().unwrap()) as usize;
        bytes[from + 4..from + 4 + size].fill(0);
        from += 4 + size;
    }
    bytes
}

/// Uneven pictures at 8 to 25 per second, from a media time as after days of running: nothing is a gap and every frame is labelled.
#[tokio::test]
async fn ordinary_streams_are_never_marked() {
    let Some(fake) = ffmpeg() else { return };
    for fps in [8_u64, 10, 12, 15, 20, 25] {
        for zero in [0_u64, 9_000_012_345, 1 << 40] {
            let gap = 90_000 / fps;
            let times: Vec<_> = (0..30)
                .map(|i| zero + i * gap + (i * 7919 % 5) * gap / 6)
                .collect();
            let (frames, end) = decode(&fake, &times, 1000 / fps, fps as usize, 0..0).await;
            assert!(matches!(end, DecodeEnd::InputEnded(_)), "{fps}: {end:?}");
            let want = (times[29] - zero) / 18_000;
            assert!(
                (frames.len() as u64).abs_diff(want + 1) <= 1,
                "{fps} from {zero}: {} frames, not {want}",
                frames.len()
            );
            assert!(frames.iter().all(|f| !f.after_gap), "{fps} from {zero}");
        }
    }
}

/// ffmpeg gives five frames at once then, up to 1.8 s late, and that is its normal way.
#[tokio::test]
async fn one_picture_per_second_is_not_marked_for_ever() {
    let Some(fake) = ffmpeg() else { return };
    let times: Vec<_> = (0..30).map(|i| i * 90_000).collect();
    let (frames, _) = decode(&fake, &times, 1000, 2, 0..0).await;
    assert!(frames.len() > 140, "{}", frames.len());
    let marked: Vec<_> = (0..frames.len()).filter(|&k| frames[k].after_gap).collect();
    // At the start ffmpeg waits for four pictures, which are 4 s here.
    assert!(marked.iter().all(|&k| k < 30), "{marked:?}");
}

/// A decoder that says nothing for 3 s of video and then gives all frames at once, while both clocks run together.
#[tokio::test]
async fn frames_that_were_withheld_are_marked() {
    // The init segment and 3 fragments, one frame; 17 fragments more, 16 frames.
    let fake = Fake::new(
        "head -c 7 > /dev/null; head -c 115200 /dev/zero; head -c 17 > /dev/null; head -c 1843200 /dev/zero; exec cat 3>&1 > /dev/null",
    );
    let (count, seen) = tokio::sync::watch::channel(0);
    let mut steps: Vec<_> = (0..20)
        .map(|i| Step::Fragment {
            tfdt: i * 18_000,
            duration: 18_000,
            bytes: Bytes::from_static(b"x"),
        })
        .collect();
    steps.insert(3, Step::AfterFrames(1, common::GUARD, seen));
    steps.push(Step::End(LiveEndReason::Shutdown));
    let init = Bytes::from_static(b"init");
    let (frames, end) = play(&fake, &init, steps, 200, count).await;
    assert!(matches!(end, DecodeEnd::InputEnded(_)), "{end:?}");
    assert_eq!(frames.len(), 17);
    let marked: Vec<_> = (0..17).filter(|&k| frames[k].after_gap).collect();
    // Frame 0 had a delay of 0.4 s. The others start at 3.6 s, and at 0.8 s it is near enough.
    assert_eq!(marked, (1..15).collect::<Vec<_>>());
}

/// Video that arrives on time but cannot be decoded for 3 s: no clock makes a step, and ffmpeg fills the hole with one picture, late.
#[tokio::test]
async fn repeats_over_damaged_video_are_marked() {
    let Some(fake) = ffmpeg() else { return };
    // Pictures 10 to 19 are lost, from one keyframe to the next. They take 3 s; no picture is over 0.3 s from the one before.
    let times: Vec<_> = (0..30_u64)
        .map(|i| i * 18_000 + i.saturating_sub(10).min(10) * 9000)
        .collect();
    let (frames, _) = decode(&fake, &times, 250, 4, 10..20).await;
    assert!(frames.len() >= 30, "{}", frames.len());
    let repeat = |k: &usize| *k > 0 && frames[*k].luma() == frames[*k - 1].luma();
    let repeats: Vec<_> = (0..frames.len()).filter(repeat).collect();
    assert!(repeats.len() >= 13, "the hole is not filled: {repeats:?}");
    let calm: Vec<_> = repeats.iter().filter(|&&k| !frames[k].after_gap).collect();
    let marked: Vec<_> = (0..frames.len()).filter(|&k| frames[k].after_gap).collect();
    eprintln!("not marked: {calm:?} of {repeats:?}, marked {marked:?}");
    // The last ones, when the delay is nearly back.
    assert!(calm.len() <= 5, "{calm:?} of {repeats:?}");
    // What came out before the damage is not touched.
    assert!(frames[..5].iter().all(|f| !f.after_gap));
}

/// Gaps of many lengths at every phase of the 200 ms grid. A run of equal pictures over 1 s must say so on each repeat; pictures
/// after the gap must not.
#[tokio::test]
async fn no_long_run_of_repeats_looks_calm_at_any_phase() {
    let Some(fake) = ffmpeg() else { return };
    let mut runs = 0;
    for gap in [90_001_u64, 95_000, 117_003, 180_000, 301_234] {
        for phase in [0_u64, 1, 4500, 8999, 9000, 9001, 13_500, 17_999] {
            // Keyframe at picture 10, as after a loss.
            let times: Vec<_> = (0..30_u64)
                .map(|i| i * 9000 + if i >= 9 { phase } else { 0 } + if i >= 10 { gap } else { 0 })
                .collect();
            let (frames, _) = decode(&fake, &times, 100, 10, 0..0).await;
            let mut from = 0;
            for k in 1..=frames.len() {
                if k < frames.len() && frames[k].luma() == frames[from].luma() {
                    continue;
                }
                if k - from >= 7 {
                    runs += 1;
                    assert!(
                        frames[from + 1..k].iter().all(|f| f.after_gap),
                        "gap {gap} phase {phase}: calm repeats in {from}..{k}"
                    );
                }
                from = k;
            }
            let marked: Vec<_> = (0..frames.len()).filter(|&k| frames[k].after_gap).collect();
            assert!(!marked.is_empty(), "gap {gap} phase {phase}");
            // Frames before the gap may be marked too: ffmpeg is up to 1 s behind, so they come out after the picture beyond it was fed. After the
            // gap nothing is.
            let last = times[10].div_ceil(18_000);
            assert!(
                marked.iter().all(|&k| k as u64 <= last),
                "gap {gap} phase {phase}: {marked:?}, not up to {last}"
            );
        }
    }
    assert!(runs > 20, "{runs}");
}

/// The last picture before a loss lasts until the next one. If the video ends there, ffmpeg repeats it for all that time at once, and no later
/// fragment says that there was a gap. Up to a second of repeats may look calm, not more.
#[tokio::test]
async fn repeats_of_a_long_last_picture_are_marked_after_a_second() {
    let Some(fake) = ffmpeg() else { return };
    let (init, fragments) = clip();
    let mut steps: Vec<_> = (0_u64..10)
        .zip(fragments)
        .map(|(i, bytes)| Step::Fragment {
            tfdt: i * 9000,
            duration: 9000,
            bytes: Bytes::from(bytes),
        })
        .collect();
    if let Some(Step::Fragment {
        duration, bytes, ..
    }) = steps.last_mut()
    {
        let mut long = bytes.to_vec();
        let i = long
            .windows(4)
            .position(|w| w == 9000_u32.to_be_bytes())
            .unwrap();
        long[i..i + 4].copy_from_slice(&450_000_u32.to_be_bytes());
        (*duration, *bytes) = (450_000, Bytes::from(long));
    }
    steps.push(Step::End(LiveEndReason::SourceLost));
    let clock = Ticking {
        now: AtomicU64::new(1000),
        step: 100,
    };
    let (mut decoder, work) = supervise(fake.command(), clock, move || {
        let video = FakeVideo::new(init.clone(), steps.clone());
        async move { Ok(video) }
    });
    tokio::spawn(work);
    let (frames, ended) = session(&mut decoder).await;
    assert!(matches!(ended.cause, DecodeEnd::InputEnded(_)), "{ended:?}");
    assert!(frames.len() >= 25, "ffmpeg does not repeat the picture");
    let calm = frames
        .windows(2)
        .filter(|w| w[0].luma() == w[1].luma() && !w[1].after_gap)
        .count();
    assert!(calm <= 5, "{calm} of {} frames", frames.len());
}

/// The hub gives a joiner the seconds before now at once. Taking them takes a few milliseconds, which is still "stood still".
#[tokio::test]
async fn a_join_burst_is_marked_with_a_clock_that_ticks() {
    let count = 40;
    let fake = Fake::new(&format!(
        "head -c {} > /dev/null; head -c {} /dev/zero; exec cat 3>&1 > /dev/null",
        4 + count * 10,
        115_200 * 15
    ));
    let mut steps = video(count, 10);
    steps.push(Step::End(LiveEndReason::Shutdown));
    let clock = Ticking {
        now: AtomicU64::new(1000),
        step: 1,
    };
    let (mut decoder, work) = supervise(fake.command(), clock, move || {
        let video = FakeVideo::new("init", steps.clone());
        async move { Ok(video) }
    });
    tokio::spawn(work);
    let (frames, _) = session(&mut decoder).await;
    let marked = frames.iter().filter(|f| f.after_gap).count();
    assert!(
        marked > 0,
        "3 s of pictures taken within 40 ms look like live ones"
    );
}

/// One decoder floods, crashes and restarts beside a good one, which loses nothing.
#[tokio::test]
async fn a_bad_decoder_does_not_disturb_another() {
    let bad = Fake::new("exec cat /dev/zero >&2");
    let good = Fake::new(
        "head -c 4 > /dev/null; for c in 1 2 3 4 5 6 7 8; do head -c 115200 /dev/zero | tr '\\0' $c; done; exec cat 3>&1 > /dev/null",
    );
    let (mut flood, _a) = start(&bad, video(20, 10));
    let mut steps = video(20, 10);
    steps.push(Step::End(LiveEndReason::Shutdown));
    let (mut decoder, _b) = start(&good, steps);
    let mut seen = vec![next_frame(&mut decoder).await.luma()[0]];
    let (_, ended) = session(&mut flood).await;
    assert!(matches!(ended.cause, DecodeEnd::StderrFlood), "{ended:?}");
    let (rest, ended) = session(&mut decoder).await;
    seen.extend(rest.iter().map(|f| f.luma()[0]));
    assert_eq!(seen, *b"12345678");
    assert!(matches!(ended.cause, DecodeEnd::InputEnded(_)), "{ended:?}");
    bad.assert_reaped();
    good.assert_reaped();
}
