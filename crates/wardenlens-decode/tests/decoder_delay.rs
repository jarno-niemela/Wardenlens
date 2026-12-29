//! How far the frames of a real ffmpeg are behind live video. A measurement for ADR 0017 and `scripts/docker-selftest`, not a part of the gate: it runs
//! in real time for about 40 s.

#![expect(
    clippy::indexing_slicing,
    clippy::print_stdout,
    clippy::arithmetic_side_effects,
    reason = "test code on synthetic data; panics are failures"
)]

mod common;
mod ffmpeg;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use common::{FakeVideo, Step, next};
use ffmpeg::{at, clip, ffmpeg};
use tokio::time::Instant;
use wardenlens_core::live::{LiveEndReason, LiveFragment, LiveInit, LiveItem, LiveSubscription};
use wardenlens_core::time::{MonoMs, MonotonicClock};
use wardenlens_decode::{DecoderEvent, supervise};

/// Seconds of video per rate, and how many of its first frames are the start and not the steady state: those of the warm-up (ADR 0017 section 3).
const SECONDS: u64 = 12;
const START: usize = 25;

#[derive(Clone, Copy)]
struct Real(Instant);

impl MonotonicClock for Real {
    fn now(&self) -> MonoMs {
        MonoMs::from_millis(u64::try_from(self.0.elapsed().as_millis()).unwrap_or(u64::MAX))
    }
}

/// Gives each picture at its media time and tells which one was the last.
struct Live {
    video: FakeVideo,
    started: Instant,
    fed_ms: Arc<AtomicU64>,
}

impl LiveSubscription for Live {
    fn init(&self) -> &LiveInit {
        self.video.init()
    }

    async fn next(&mut self) -> LiveItem {
        let item = self.video.next().await;
        if let LiveItem::Fragment(LiveFragment { tfdt, .. }) = &item {
            let media = tfdt / 90;
            tokio::time::sleep_until(self.started + Duration::from_millis(media)).await;
            self.fed_ms.store(media, Ordering::SeqCst);
        }
        item
    }
}

/// The median, and "least/median/greatest".
fn spread(mut values: Vec<u64>) -> (u64, String) {
    values.sort_unstable();
    let (least, median) = (values[0], values[values.len() / 2]);
    let greatest = values[values.len() - 1];
    (median, format!("{least}/{median}/{greatest}"))
}

/// Two numbers per rate. "Behind": the start of the newest picture fed, less the media time of the frame, which is what `Delay` judges: nothing is judged
/// above 3 s. "Waited": from the arrival of the picture that the frame shows until the frame is here.
#[tokio::test]
#[ignore = "a measurement in real time; scripts/docker-selftest runs it"]
async fn the_steady_delay_at_live_pace() {
    let Some(fake) = ffmpeg() else { return };
    let (init, clip) = clip();
    for fps in [5_u64, 15, 25] {
        let mut steps: Vec<_> = (0..SECONDS * fps)
            .zip(clip.iter().cycle())
            .map(|(i, bytes)| Step::Fragment {
                tfdt: i * 90_000 / fps,
                duration: u32::try_from(90_000 / fps).unwrap(),
                bytes: at(bytes.clone(), i * 90_000 / fps),
            })
            .collect();
        steps.push(Step::End(LiveEndReason::Shutdown));
        let clock = Real(Instant::now());
        let fed_ms = Arc::new(AtomicU64::new(0));
        let (init, fed) = (init.clone(), Arc::clone(&fed_ms));
        let (mut decoder, work) = supervise(fake.command(), clock, move || {
            let live = Live {
                video: FakeVideo::new(init.clone(), steps.clone()),
                started: Instant::now(),
                fed_ms: Arc::clone(&fed),
            };
            async move { Ok(live) }
        });
        tokio::spawn(work);
        let (mut behind, mut waited, mut marked, mut damaged) = (vec![], vec![], 0, 0);
        let mut frames = 0_usize;
        let ended = loop {
            match next(&mut decoder).await {
                DecoderEvent::Frame(frame) => {
                    frames += 1;
                    // The last frames come at once when the input ends.
                    if frames <= START || frame.media.as_secs() >= SECONDS - 2 {
                        continue;
                    }
                    let media = u64::try_from(frame.media.as_millis()).unwrap();
                    behind.push(fed_ms.load(Ordering::SeqCst).saturating_sub(media));
                    waited.push(clock.now().as_millis() - frame.arrival.as_millis());
                    marked += usize::from(frame.after_gap);
                    damaged += usize::from(frame.damaged);
                }
                DecoderEvent::Ended(ended) => break ended,
                other => panic!("unknown event {other:?}"),
            }
        };
        let steady = behind.len();
        assert!(steady >= 20, "{fps} fps: {steady} steady frames");
        let ((median, behind), (_, waited)) = (spread(behind), spread(waited));
        println!(
            "DELAY {fps} fps: {steady} steady frames, behind {behind} ms, waited {waited} ms (least/median/greatest), \
             {marked} marked, {damaged} damaged, error text {:?}",
            ended.stderr
        );
        assert_eq!(ended.stderr, "", "{fps} fps: a good clip gives errors");
        assert_eq!(damaged, 0, "{fps} fps");
        assert!(median <= 3000, "{fps} fps: nothing would be judged");
    }
}
