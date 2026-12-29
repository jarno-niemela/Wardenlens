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

/// Holds a lease for `age`, of which the last `video` had video, gives it up, and returns the rest in seconds.
async fn give_up(
    hold: &mut Hold,
    sub: &SubCamera,
    (age, video): (Duration, Duration),
    rest: Rest,
) -> u64 {
    let start = Instant::now();
    hold.keep(sub.acquire_for(Holder::Analysis).await.unwrap(), start);
    if !video.is_zero() {
        let link = SubLink {
            video: true,
            videos: hold.videos + 1,
            ..SubLink::default()
        };
        assert_eq!(hold.look(link, start + age - video), None);
    }
    let end = start + age;
    assert!(hold.release(rest, end));
    assert!(hold.lease.is_none() && hold.video_since.is_none());
    hold.not_before.unwrap().duration_since(end).as_secs()
}

const NONE: Duration = Duration::ZERO;
const TICK: Duration = Duration::from_millis(1);

#[tokio::test(start_paused = true)]
async fn the_rests_double_to_15_minutes_until_the_video_was_steady_for_5() {
    let (mut hold, sub) = (Hold::default(), sub());
    let mut rests = Vec::new();
    for _ in 0..7 {
        rests.push(give_up(&mut hold, &sub, (NONE, NONE), Rest::Growing).await);
    }
    assert_eq!(rests, [60, 120, 240, 480, 900, 900, 900]);
    // The age of the lease does not count, only its video.
    let short = (STEADY * 2, STEADY.checked_sub(TICK).unwrap());
    assert_eq!(give_up(&mut hold, &sub, short, Rest::Growing).await, 900);
    let steady = (STEADY, STEADY);
    assert_eq!(give_up(&mut hold, &sub, steady, Rest::Growing).await, 60);
    assert_eq!(
        give_up(&mut hold, &sub, (NONE, NONE), Rest::Growing).await,
        120
    );
    // No matter how often before: this does not mend itself in a minute.
    let mut fresh = Hold::default();
    assert_eq!(
        give_up(&mut fresh, &sub, (NONE, NONE), Rest::Longest).await,
        900
    );
}

/// If the second session is what makes a camera drop the main one, 5 minutes prove nothing.
#[tokio::test(start_paused = true)]
async fn after_a_main_loss_only_an_hour_with_both_streams_makes_the_rest_short_again() {
    let (mut hold, sub) = (Hold::default(), sub());
    let almost = TOGETHER.checked_sub(TICK).unwrap();
    let mut rests = Vec::new();
    for _ in 0..6 {
        rests.push(give_up(&mut hold, &sub, (almost, almost), Rest::AfterMain).await);
    }
    assert_eq!(rests, [60, 120, 240, 480, 900, 900]);
    // The other row is its own.
    let other = give_up(&mut hold, &sub, (NONE, NONE), Rest::Growing).await;
    assert_eq!(other, 60);
    let long = (TOGETHER, TICK);
    assert_eq!(give_up(&mut hold, &sub, long, Rest::AfterMain).await, 60);
}

/// Two parts of the task can notice the same loss.
#[tokio::test(start_paused = true)]
async fn a_loss_that_is_noticed_twice_counts_once() {
    let (mut hold, sub) = (Hold::default(), sub());
    give_up(&mut hold, &sub, (NONE, NONE), Rest::Growing).await;
    let until = hold.not_before;
    assert!(!hold.release(Rest::Longest, Instant::now() + Duration::from_secs(5)));
    assert_eq!((hold.not_before, hold.grown), (until, 1));
}

#[tokio::test(start_paused = true)]
async fn the_third_break_without_steady_video_ends_the_lease() {
    let (mut hold, sub) = (Hold::default(), sub());
    let mut now = Instant::now();
    let link = |video, videos| SubLink {
        video,
        videos,
        ..SubLink::default()
    };
    hold.keep(sub.acquire_for(Holder::Analysis).await.unwrap(), now);
    // Seen one by one, and the second only by its number.
    assert_eq!(hold.look(link(true, 1), now), None);
    assert_eq!(hold.look(link(false, 1), now), None);
    assert_eq!(
        hold.look(link(false, 1), now),
        None,
        "one break, seen twice"
    );
    assert_eq!(hold.look(link(true, 2), now), None);
    assert_eq!(hold.look(link(true, 3), now), None);
    // Steady video starts the count again.
    now += STEADY;
    for videos in 4..6 {
        assert_eq!(hold.look(link(true, videos), now), None);
    }
    assert_eq!(hold.look(link(true, 6), now), None);
    assert_eq!(hold.look(link(false, 6), now), Some(Miss::Unsteady));
    // The breaks of one lease are not those of the next.
    assert!(hold.release(Rest::Growing, now));
    assert_eq!(hold.look(link(false, 9), now), None, "no lease");
    hold.keep(sub.acquire_for(Holder::Analysis).await.unwrap(), now);
    assert_eq!(hold.look(link(true, 10), now), None);
    assert_eq!(hold.look(link(false, 10), now), None);
}

#[test]
fn each_miss_has_its_state_and_its_rest() {
    let (down, codec) = (State::SourceDown, State::CodecUnsupported);
    for (miss, state, rest) in [
        (Miss::MainLost, down, Rest::AfterMain),
        (Miss::from(SubFault::Refused), down, Rest::Growing),
        (Miss::Silent, down, Rest::Growing),
        (Miss::NoConnection, down, Rest::Growing),
        (Miss::Unsteady, down, Rest::Growing),
        (
            Miss::from(LiveError::SourceUnavailable),
            down,
            Rest::Growing,
        ),
        (Miss::from(SubFault::Login), down, Rest::Longest),
        (Miss::from(SubFault::Codec), codec, Rest::Longest),
        (
            Miss::from(LiveError::CodecUnsupported),
            codec,
            Rest::Longest,
        ),
        (
            Miss::from(LiveError::BFramesUnsupported),
            codec,
            Rest::Longest,
        ),
    ] {
        assert_eq!((miss.state(), miss.rest()), (state, rest), "{miss:?}");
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

/// The main stream can be lost while the session is asked for, when there is no lease yet to give up.
#[tokio::test(start_paused = true)]
async fn a_main_stream_lost_before_the_lease_came_ends_it_too() {
    let (_main, main) = watch::channel(ConnectionState::INITIAL);
    let camera = CameraId::new("cam-a").unwrap();
    let decoder = DecoderCommand::new("/bin/false", "/bin/true").unwrap();
    let (status, _state) = Status::new(camera.clone(), State::SourceDown);
    let feed = Feed::new(camera, sub(), main, (decoder, SETTLED), status);
    let asked = Instant::now();
    assert!(feed.join().await.is_err());
    assert_eq!(asked.elapsed(), NONE);
    let hold = feed.hold();
    assert!(hold.lease.is_none());
    assert_eq!((hold.grown, hold.grown_after_main), (0, 1));
}
