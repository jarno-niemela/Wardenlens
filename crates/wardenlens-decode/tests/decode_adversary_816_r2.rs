//! Holes of many lengths and kinds in live video through a real ffmpeg: does a repeated picture look calm? (#816).

#![expect(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "test code: helpers outside #[test] fns on synthetic data; panics are failures"
)]

mod common;
mod ffmpeg;

use common::{Fake, Step};
use ffmpeg::{at, clip, ffmpeg, harm, play};
use wardenlens_core::live::LiveEndReason;
use wardenlens_decode::Frame;

/// The clip again and again at `fps`: 6 s or a little more, then `hole` ms of damaged pictures up to a keyframe, then 3 s. A fragment comes whenever ffmpeg
/// has nothing more to give, and both clocks run together.
async fn with_hole(fake: &Fake, fps: usize, hole: usize, keep: usize) -> (Vec<Frame>, String) {
    let (init, clip) = clip();
    let bad = hole * fps / 1000;
    let end = (6 * fps + bad).div_ceil(10) * 10;
    let (count, _) = tokio::sync::watch::channel(0);
    let mut steps = Vec::new();
    for i in 0..end + 3 * fps {
        let (tfdt, duration) = (i as u64 * 90_000 / fps as u64, (90_000 / fps) as u32);
        let mut bytes = clip[i % 30].clone();
        if (end - bad..end).contains(&i) {
            bytes = harm(&bytes, keep);
        }
        let bytes = at(bytes, tfdt);
        steps.push(Step::Fragment {
            tfdt,
            duration,
            bytes,
        });
        steps.push(fake.settled());
    }
    steps.push(Step::End(LiveEndReason::Shutdown));
    let (frames, ended) = play(fake, &init, steps, 1000 / fps as u64, count).await;
    (frames, ended.stderr)
}

/// The longest run of frames that show nothing new and do not say so. The clip always moves. As in ADR 0017 section 3 a pixel has changed if it differs
/// by more than 10; 20 of them are one active cell.
fn longest_calm(frames: &[Frame]) -> usize {
    let (mut longest, mut run) = (0, 0);
    for pair in frames.windows(2) {
        let pixels = pair[0].luma().iter().zip(pair[1].luma());
        let changed = pixels.filter(|(a, b)| a.abs_diff(**b) > 10).count();
        run = if changed < 20 && !pair[1].after_gap {
            run + 1
        } else {
            0
        };
        longest = longest.max(run);
    }
    longest
}

/// Every hole of over a second is marked at once, and only its tail looks calm: less than the 25 frames of the warm-up that the marks start.
#[tokio::test]
async fn lost_pictures_leave_only_a_short_calm_tail() {
    let Some(fake) = ffmpeg() else { return };
    for (fps, hole) in [(5, 1200), (5, 2000), (5, 4400), (8, 1600), (8, 4400)] {
        let (frames, _) = with_hole(&fake, fps, hole, 0).await;
        let calm = longest_calm(&frames);
        assert!(calm <= 8, "{fps} fps, {hole} ms: {calm} calm frames");
        assert!(frames.iter().any(|f| f.after_gap), "{fps} fps, {hole} ms");
        let last = frames.last().unwrap();
        assert!(!last.after_gap, "{fps} fps, {hole} ms: marked for ever");
    }
}

/// Ten seconds of pictures of which only the first bytes are right. ffmpeg says on stderr that it cannot decode them and gives the last good picture
/// again, on time: no clock steps and there is no delay.
#[tokio::test]
async fn pictures_that_ffmpeg_makes_up_do_not_look_calm() {
    let Some(fake) = ffmpeg() else { return };
    let (frames, stderr) = with_hole(&fake, 5, 10_000, 4).await;
    assert_ne!(stderr, "", "ffmpeg decoded it");
    let calm = longest_calm(&frames);
    let marked = frames.iter().filter(|f| f.after_gap).count();
    assert!(
        calm <= 8,
        "{calm} calm frames, {marked} marked of {}; ffmpeg wrote: {stderr:.300}",
        frames.len()
    );
    // The six good seconds before it say nothing, and the damage ends.
    assert!(frames[..25].iter().all(|f| !f.damaged));
    assert!(!frames.last().unwrap().damaged, "damaged for ever");
}

/// The same with more of each picture right. ffmpeg must write every message: it would only count a line that equals the one before, much later.
#[tokio::test]
async fn half_right_pictures_do_not_look_calm() {
    let Some(fake) = ffmpeg() else { return };
    for keep in [5, 16, 100] {
        let (frames, stderr) = with_hole(&fake, 5, 4000, keep).await;
        let calm = longest_calm(&frames);
        assert!(calm <= 5, "{keep}: {calm} calm frames");
        assert!(!stderr.contains("repeated"), "{stderr}");
    }
}
