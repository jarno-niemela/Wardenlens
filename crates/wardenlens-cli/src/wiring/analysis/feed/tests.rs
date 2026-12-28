//! When the lease is given up and how long the camera then rests.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "tests: small bounded synthetic values"
)]

use wardenlens_core::live::{LiveLimits, LiveLimitsInput};
use wardenlens_ingest::{CancelToken, FrameSource, IngestError, StreamSource, SupervisorConfig};

use super::*;
use crate::wiring::live::SubSpec;

/// A camera that never answers.
struct Mute;

impl FrameSource for Mute {
    async fn next_frame(&mut self) -> Result<Option<wardenlens_core::video::Frame>, IngestError> {
        std::future::pending().await
    }
}

impl StreamSource for Mute {
    type Stream = Self;

    async fn open(&mut self, _: Duration) -> Result<Self, IngestError> {
        std::future::pending().await
    }
}

fn sub() -> SubCamera {
    let spec = SubSpec::new(
        CameraId::new("cam-a").unwrap(),
        Mute,
        LiveLimits::new(LiveLimitsInput::default()).unwrap(),
        SupervisorConfig::default(),
        1,
        CancelToken::new(),
    );
    SubCamera::spawn(spec).0
}

/// Gives up a lease that had video for `video`, and returns the rest in seconds.
async fn give_up(hold: &mut Hold, sub: &SubCamera, video: Option<Duration>, rest: Rest) -> u64 {
    let (now, video_for) = (Instant::now(), video.unwrap_or_default());
    hold.lease = Some(sub.acquire_for(Holder::Analysis).await.unwrap());
    hold.video_since = Some(now);
    hold.give_up(rest, now + video_for);
    assert!(hold.lease.is_none() && hold.video_since.is_none());
    hold.not_before
        .unwrap()
        .duration_since(now + video_for)
        .as_secs()
}

#[tokio::test(start_paused = true)]
async fn the_rests_double_to_15_minutes_until_the_video_was_steady_for_5() {
    let (mut hold, sub) = (Hold::default(), sub());
    let mut rests = Vec::new();
    for _ in 0..7 {
        rests.push(give_up(&mut hold, &sub, None, Rest::Growing).await);
    }
    assert_eq!(rests, [60, 120, 240, 480, 900, 900, 900]);
    let short = STEADY.checked_sub(Duration::from_millis(1));
    assert_eq!(give_up(&mut hold, &sub, short, Rest::Growing).await, 900);
    let steady = Some(STEADY);
    assert_eq!(give_up(&mut hold, &sub, steady, Rest::Growing).await, 60);
    assert_eq!(give_up(&mut hold, &sub, None, Rest::Growing).await, 120);
    // No matter how often before: this does not mend itself in a minute.
    let mut fresh = Hold::default();
    assert_eq!(give_up(&mut fresh, &sub, None, Rest::Longest).await, 900);
}

/// Two parts of the task can notice the same loss.
#[tokio::test(start_paused = true)]
async fn a_loss_that_is_noticed_twice_counts_once() {
    let (mut hold, sub) = (Hold::default(), sub());
    give_up(&mut hold, &sub, None, Rest::Growing).await;
    let until = hold.not_before;
    hold.give_up(Rest::Longest, Instant::now() + Duration::from_secs(5));
    assert_eq!((hold.not_before, hold.given_up), (until, 1));
}

#[test]
fn each_miss_has_its_state_and_its_rest() {
    for (miss, state, rest) in [
        (Miss::MainLost, "source_down", Rest::Growing),
        (Miss::from(SubFault::Refused), "source_down", Rest::Growing),
        (Miss::Silent, "source_down", Rest::Growing),
        (
            Miss::from(LiveError::SourceUnavailable),
            "source_down",
            Rest::Growing,
        ),
        (Miss::from(SubFault::Login), "source_down", Rest::Longest),
        (
            Miss::from(SubFault::Codec),
            "codec_unsupported",
            Rest::Longest,
        ),
        (
            Miss::from(LiveError::CodecUnsupported),
            "codec_unsupported",
            Rest::Longest,
        ),
        (
            Miss::from(LiveError::BFramesUnsupported),
            "codec_unsupported",
            Rest::Longest,
        ),
    ] {
        let after = State::after(&DecodeEnd::NoSubscription(miss.error()));
        assert_eq!((after.as_str(), miss.rest()), (state, rest), "{miss:?}");
    }
    assert_eq!(
        Miss::from(LiveError::BFramesUnsupported).to_string(),
        "the sub stream has B-frames"
    );
    assert_eq!(
        Miss::from(SubFault::Refused).to_string(),
        "the camera refused the sub stream; it may have no room for a second session"
    );
}
