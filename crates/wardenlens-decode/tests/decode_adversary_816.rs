//! Attacks on the supervisor: retimed video through a real ffmpeg, join bursts, tiny writes and two decoders at once.

#![expect(
    clippy::indexing_slicing,
    clippy::print_stderr,
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "test code: helpers outside #[test] fns on synthetic data; panics are failures"
)]

mod common;
mod ffmpeg;

use bytes::Bytes;
use common::{Fake, FakeVideo, Step, next_frame, session, start, video};
use ffmpeg::{Ticking, at, clip, ffmpeg, harm, play};
use wardenlens_core::live::LiveEndReason;
use wardenlens_decode::{DecodeEnd, Frame, supervise};

/// Decodes the clip with its pictures at `times` (ticks) at live pace: a fragment comes when ffmpeg has nothing more to give without it. The service's
/// clock goes on by `step` ms per fragment. The pictures in `damaged` hold nothing that can be decoded.
async fn decode(
    fake: &Fake,
    times: &[u64],
    step: u64,
    damaged: std::ops::Range<usize>,
) -> (Vec<Frame>, DecodeEnd) {
    let (init, fragments) = clip();
    let mut steps = Vec::new();
    for (i, (bytes, &tfdt)) in fragments.into_iter().zip(times).enumerate() {
        let bytes = if damaged.contains(&i) {
            harm(&bytes, 0)
        } else {
            bytes
        };
        steps.push(Step::Fragment {
            tfdt,
            duration: times.get(i + 1).map_or(3600, |n| (n - tfdt) as u32),
            bytes: at(bytes, tfdt),
        });
        steps.push(fake.settled());
    }
    steps.push(Step::End(LiveEndReason::Shutdown));
    let (count, _) = tokio::sync::watch::channel(0);
    let (frames, ended) = play(fake, &init, steps, step, count).await;
    (frames, ended.cause)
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
            let (frames, end) = decode(&fake, &times, 1000 / fps, 0..0).await;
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
///
/// Its threads race each other at the start, whatever the pace of the input: with the fifth picture come 16 frames and seldom, more often on a busy
/// host, 17 or 18 (#898). The frames that came early are the least delay for the 25 frames that `Delay` looks back, and the steady state after them is
/// marked for that long. So marks may follow the start, but only once, for no longer than that, and never later in the clip.
#[tokio::test]
async fn one_picture_per_second_is_not_marked_for_ever() {
    let Some(fake) = ffmpeg() else { return };
    let times: Vec<_> = (0..30).map(|i| i * 90_000).collect();
    let (frames, _) = decode(&fake, &times, 1000, 0..0).await;
    assert!(frames.len() > 140, "{}", frames.len());
    let marked: Vec<_> = (0..frames.len()).filter(|&k| frames[k].after_gap).collect();
    // At the start ffmpeg waits for four pictures, which are 4 s here.
    let after_start: Vec<_> = marked.iter().copied().filter(|&k| k >= 5).collect();
    if let (Some(first), Some(last)) = (after_start.first(), after_start.last()) {
        assert!(last - first < 25, "marked for too long: {marked:?}");
        assert!(*last < 75, "marked in the steady state: {marked:?}");
    }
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
    steps.insert(3, Step::AfterFrames(1, seen));
    steps.push(Step::End(LiveEndReason::Shutdown));
    let init = Bytes::from_static(b"init");
    let (frames, end) = play(&fake, &init, steps, 200, count).await;
    assert!(matches!(end.cause, DecodeEnd::InputEnded(_)), "{end:?}");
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
    let (frames, _) = decode(&fake, &times, 250, 10..20).await;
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

/// A gap at every phase of the 200 ms grid. A run of equal pictures over 1 s must say so on each repeat; pictures after the gap must not. Returns how
/// many such runs there were, or `None` without ffmpeg.
async fn gap_at_every_phase(gap: u64) -> Option<usize> {
    let mut runs = 0;
    let fake = ffmpeg()?;
    for phase in [0_u64, 1, 4500, 8999, 9000, 9001, 13_500, 17_999] {
        // Keyframe at picture 10, as after a loss.
        let times: Vec<_> = (0..30_u64)
            .map(|i| i * 9000 + if i >= 9 { phase } else { 0 } + if i >= 10 { gap } else { 0 })
            .collect();
        let (frames, _) = decode(&fake, &times, 100, 0..0).await;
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
    Some(runs)
}

/// Too short for such a run, but it is marked and the marks end.
#[tokio::test]
async fn a_gap_of_just_over_1_s_is_marked_and_ends() {
    for gap in [90_001, 95_000] {
        let runs = gap_at_every_phase(gap).await;
        assert!(runs.is_none_or(|n| n == 0), "{runs:?}");
    }
}

#[tokio::test]
async fn no_long_run_of_repeats_looks_calm_after_a_gap_of_1300_ms() {
    let runs = gap_at_every_phase(117_003).await;
    assert!(runs.is_none_or(|n| n == 8), "{runs:?}");
}

#[tokio::test]
async fn no_long_run_of_repeats_looks_calm_after_a_gap_of_2_s() {
    let runs = gap_at_every_phase(180_000).await;
    assert!(runs.is_none_or(|n| n == 8), "{runs:?}");
}

#[tokio::test]
async fn no_long_run_of_repeats_looks_calm_after_a_gap_of_3300_ms() {
    let runs = gap_at_every_phase(301_234).await;
    assert!(runs.is_none_or(|n| n == 8), "{runs:?}");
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
    let clock = Ticking::new(100);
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

/// The hub gives a joiner the seconds before now at once. Taking them takes a few milliseconds, so no two arrivals are equal.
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
    let clock = Ticking::new(1);
    let (mut decoder, work) = supervise(fake.command(), clock, move || {
        let video = FakeVideo::new("init", steps.clone());
        async move { Ok(video) }
    });
    tokio::spawn(work);
    let (frames, _) = session(&mut decoder).await;
    let marked: Vec<_> = (0..frames.len()).filter(|&k| frames[k].after_gap).collect();
    // Frame 0 has 3.9 s of video after it, over the limit of 3 s, and so have the next 4. From frame 6 on the burst gained over 1 s. Frame 5 lies
    // between the two rules.
    assert_eq!(frames.len(), 15);
    assert_eq!(marked, [0, 1, 2, 3, 4, 6, 7, 8, 9, 10, 11, 12, 13, 14]);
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
