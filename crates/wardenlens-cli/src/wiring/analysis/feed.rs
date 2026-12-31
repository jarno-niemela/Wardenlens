//! Where the decoder of one camera gets its video, and when it may ask for it.
//!
//! The analysis comes after everything else that uses the camera:
//!
//! * It asks for the sub stream only while the **main stream** runs, and for [`SETTLED`] already. A camera with
//!   room for one session gives it to the recording. When the main stream is lost, the lease of the sub stream is
//!   given up at once, for the same reason.
//! * The login of the main stream is the login of the sub stream, so a password that is wrong from the start is never
//!   tried here: the main stream would not run. It can become wrong while the main session goes on, so a refusal counts
//!   whenever it comes ([`SubLink`]): it is one attempt, and then 15 minutes of rest. The login guard of the event
//!   sources is not used; it is part of the vendor drivers (ADR 0017 section 1 has the consequence).
//! * After an attempt without video, a refusal, [`MOST_FAILURES`] failed connections in a row, or [`MOST_LOSSES`] breaks without steady video, it gives up the lease and
//!   rests 1 minute, doubling to 15 ([`Rest::Growing`]), until the video was [`STEADY`]. After a loss of the main stream
//!   it does the same, but only an hour with both streams starts that row again ([`Rest::AfterMain`]): if the second
//!   session makes the camera drop the main one, the recording is left alone for longer and longer.
//! * While the decoder restarts, the lease is kept: the session of the camera goes on, and only the decoder is new. A
//!   decoder that does not exist, or may not run, is no reason to hold it.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::{Instant, sleep, sleep_until, timeout};
use wardenlens_core::camera::CameraId;
use wardenlens_core::connection::ConnectionState;
use wardenlens_core::live::{
    LiveEndReason, LiveError, LiveInit, LiveItem, LiveSource, LiveSubscription, Mode, Stream,
};
use wardenlens_decode::{DecodeEnd, DecoderCommand, Ended};
use wardenlens_live::Subscription;

use super::PAUSE;
use super::status::{State, Status};
use crate::wiring::live::{Holder, SubCamera, SubFault, SubLease, SubLink};

/// How long the main stream must run before the sub stream is asked for.
pub(super) const SETTLED: Duration = Duration::from_secs(10);
/// How long one attempt waits for video: time for two or three connections.
pub(super) const WAIT_FOR_VIDEO: Duration = Duration::from_secs(30);
/// Video for this long without a break, and the next rest is the shortest again.
pub(super) const STEADY: Duration = Duration::from_mins(5);
/// A lease of this length, and the next rest after a loss of the main stream is the shortest again.
pub(super) const TOGETHER: Duration = Duration::from_hours(1);
/// After so many breaks without [`STEADY`] video the camera is left alone.
const MOST_LOSSES: u32 = 3;
const FIRST_REST: Duration = Duration::from_mins(1);
/// The same as the wait after unanswered logins of the event sources (ADR 0012 section 5.4).
pub(super) const LONGEST_REST: Duration = Duration::from_mins(15);
/// After so many failed connections in a row the camera is left alone. Some close the connection after a wrong
/// password, or do not answer; the event sources have the same limit (ADR 0012 section 5.4).
const MOST_FAILURES: u32 = 2;
/// How often a missing decoder is looked for.
pub(super) const LOOK_FOR_DECODER: Duration = Duration::from_mins(1);

/// Why the camera gets its session back, and is left alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(super) enum Miss {
    #[error("the main stream was lost, and the recording comes first")]
    MainLost,
    #[error("the camera refused the login of the sub stream")]
    LoginRefused,
    #[error("the camera refused the sub stream; it may have no room for a second session")]
    Refused,
    #[error("the sub stream is not H.264")]
    NotH264,
    #[error("the sub stream has B-frames")]
    BFrames,
    #[error("no video of the sub stream within {} s", WAIT_FOR_VIDEO.as_secs())]
    Silent,
    #[error("{} connections in a row failed for the sub stream", MOST_FAILURES)]
    NoConnection,
    #[error("the sub stream breaks off again and again")]
    Unsteady,
    #[error("the sub stream cannot be joined: {0}")]
    NotJoined(LiveError),
}

impl From<SubFault> for Miss {
    fn from(fault: SubFault) -> Self {
        match fault {
            SubFault::Codec => Self::NotH264,
            SubFault::Login => Self::LoginRefused,
            SubFault::Refused => Self::Refused,
        }
    }
}

impl From<LiveError> for Miss {
    fn from(error: LiveError) -> Self {
        match error {
            LiveError::CodecUnsupported => Self::NotH264,
            LiveError::BFramesUnsupported => Self::BFrames,
            other => Self::NotJoined(other),
        }
    }
}

impl Miss {
    const fn state(self) -> State {
        match self {
            Self::NotH264 | Self::BFrames => State::CodecUnsupported,
            Self::MainLost
            | Self::LoginRefused
            | Self::Refused
            | Self::Silent
            | Self::NoConnection
            | Self::Unsteady
            | Self::NotJoined(_) => State::SourceDown,
        }
    }

    const fn rest(self) -> Rest {
        match self {
            Self::NotH264 | Self::BFrames | Self::LoginRefused => Rest::Longest,
            Self::MainLost => Rest::AfterMain,
            Self::Refused
            | Self::Silent
            | Self::NoConnection
            | Self::Unsteady
            | Self::NotJoined(_) => Rest::Growing,
        }
    }
}

/// How long the camera is left alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rest {
    /// Longer each time, until the video was [`STEADY`].
    Growing,
    /// Longer each time, until both streams ran [`TOGETHER`].
    AfterMain,
    Longest,
}

/// The lease of the sub stream, and when the next one may be asked for.
#[derive(Default)]
struct Hold {
    lease: Option<SubLease>,
    held_since: Option<Instant>,
    /// Since when the connection that is open now gives video.
    video_since: Option<Instant>,
    /// [`SubLink::videos`] at the last look.
    videos: u32,
    /// How often the video of this lease broke off since it was steady.
    losses: u32,
    /// How many rests grew already: [`Rest::Growing`] and [`Rest::AfterMain`].
    grown: u32,
    grown_after_main: u32,
    not_before: Option<Instant>,
}

impl Hold {
    /// Holds `lease`. It replaces the one that is held, so that session goes on.
    fn keep(&mut self, lease: SubLease, now: Instant) {
        if self.lease.replace(lease).is_none() {
            self.held_since = Some(now);
            self.losses = 0;
        }
    }

    /// Heeds the connection; a [`Miss`] if the lease has to go.
    fn look(&mut self, link: SubLink, now: Instant) -> Option<Miss> {
        self.lease.as_ref()?;
        // The number shows a loss that was over before anybody looked.
        if !link.video || link.videos != self.videos {
            self.video_ended(now);
        }
        self.videos = link.videos;
        if link.video {
            self.video_since.get_or_insert(now);
        }
        match link.fault {
            Some(fault) => Some(fault.into()),
            None if link.failures >= MOST_FAILURES => Some(Miss::NoConnection),
            None if self.losses >= MOST_LOSSES => Some(Miss::Unsteady),
            None => None,
        }
    }

    fn video_ended(&mut self, now: Instant) {
        match self.video_since.take() {
            Some(since) if now.saturating_duration_since(since) >= STEADY => {
                self.losses = 0;
                self.grown = 0;
            }
            Some(_) => self.losses = self.losses.saturating_add(1),
            None => {}
        }
    }

    /// Gives up the lease and rests. `false` if there is none: then this was done already.
    fn release(&mut self, rest: Rest, now: Instant) -> bool {
        if self.lease.take().is_none() {
            return false;
        }
        self.video_ended(now);
        let held_since = self.held_since.take();
        if held_since.is_some_and(|since| now.saturating_duration_since(since) >= TOGETHER) {
            self.grown_after_main = 0;
        }
        let rest = match rest {
            Rest::Growing => longer(&mut self.grown),
            Rest::AfterMain => longer(&mut self.grown_after_main),
            Rest::Longest => LONGEST_REST,
        };
        self.not_before = now.checked_add(rest);
        true
    }
}

/// The next rest of a growing row.
fn longer(grown: &mut u32) -> Duration {
    let rest = FIRST_REST.saturating_mul(2_u32.saturating_pow(*grown));
    *grown = grown.saturating_add(1);
    rest.min(LONGEST_REST)
}

/// The video of one camera, for one session of the decoder after the other.
pub(super) struct Feed {
    camera: CameraId,
    sub: SubCamera,
    main: watch::Receiver<ConnectionState>,
    decoder: DecoderCommand,
    settled: Duration,
    status: Status,
    /// The main stream runs, and has done so for long enough.
    main_is_settled: watch::Sender<bool>,
    /// Tells the video that the lease is gone.
    given_up: watch::Sender<()>,
    hold: Mutex<Hold>,
}

impl Feed {
    pub(super) fn new(
        camera: CameraId,
        sub: SubCamera,
        main: watch::Receiver<ConnectionState>,
        (decoder, settled): (DecoderCommand, Duration),
        status: Status,
    ) -> Self {
        Self {
            camera,
            sub,
            main,
            decoder,
            settled,
            status,
            main_is_settled: watch::Sender::new(false),
            given_up: watch::Sender::new(()),
            hold: Mutex::default(),
        }
    }

    pub(super) const fn status(&self) -> &Status {
        &self.status
    }

    /// The video for the next session of the decoder, as soon as the camera may be asked for it.
    pub(super) async fn open(self: Arc<Self>) -> Result<Video, LiveError> {
        loop {
            self.rested().await;
            self.decoder_exists().await;
            // An error is impossible: `self` holds the sender.
            let _ = self
                .main_is_settled
                .subscribe()
                .wait_for(|settled| *settled)
                .await;
            // The lease may have been given up while this waited.
            if self.resting_until().is_none() {
                return self.join().await;
            }
        }
    }

    /// Heeds the end of a session.
    pub(super) fn ended(&self, ended: &Ended) {
        tracing::debug!(camera = %self.camera, "decoder session ended: {ended}");
        match ended.cause {
            // `give_up` has said why.
            DecodeEnd::NoSubscription(_) => return,
            // Nothing that goes away soon, and without a decoder the video is of no use.
            DecodeEnd::SandboxUnavailable => {
                self.let_go(Rest::Longest);
            }
            // It may be back soon; `decoder_exists` waits for it.
            DecodeEnd::ProgramMissing => {
                self.let_go(Rest::Growing);
            }
            // The decoder ended because the lease did, however it took that.
            _ if !self.has_lease() => return,
            _ => {}
        }
        let cause = &ended.cause;
        self.status.set(State::after(cause), cause.into(), ended);
    }

    pub(super) fn has_lease(&self) -> bool {
        self.hold().lease.is_some()
    }

    /// Gives the lease back when the camera needs it or does not serve it, also between two sessions of the decoder.
    /// Never ends.
    pub(super) async fn follow(&self) {
        tokio::join!(self.follow_main(), self.follow_link());
    }

    /// Lets [`open`](Self::open) go on when the main stream has settled.
    async fn follow_main(&self) {
        let mut main = self.main.clone();
        loop {
            runs(&mut main).await;
            if timeout(self.settled, lost(&mut main)).await.is_err() {
                self.main_is_settled.send_replace(true);
                lost(&mut main).await;
                self.main_is_settled.send_replace(false);
                self.give_up(Miss::MainLost);
            }
        }
    }

    /// The supervisor of the sub stream tries again 2 s after a refusal, and this stops it at once.
    async fn follow_link(&self) {
        let mut link = self.sub.link();
        while link.changed().await.is_ok() {
            self.look_at_link();
        }
        // The service stops.
        std::future::pending::<()>().await;
    }

    fn look_at_link(&self) {
        let link = *self.sub.link().borrow();
        let miss = self.hold().look(link, Instant::now());
        if let Some(miss) = miss {
            self.give_up(miss);
        }
    }

    fn give_up(&self, miss: Miss) {
        if self.let_go(miss.rest()) {
            self.status.set(miss.state(), miss.into(), miss);
        }
    }

    /// Gives up the lease, if there is one, and ends the video of the decoder that runs.
    fn let_go(&self, rest: Rest) -> bool {
        let gone = self.hold().release(rest, Instant::now());
        if gone {
            self.given_up.send_replace(());
        }
        gone
    }

    fn hold(&self) -> MutexGuard<'_, Hold> {
        self.hold.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn resting_until(&self) -> Option<Instant> {
        let until = self.hold().not_before;
        until.filter(|until| *until > Instant::now())
    }

    async fn rested(&self) {
        while let Some(until) = self.resting_until() {
            sleep_until(until).await;
        }
    }

    /// Without the program no camera is bothered. Any other trouble with the file is the launcher's to report.
    async fn decoder_exists(&self) {
        loop {
            let program = self.decoder.program().to_path_buf();
            let looked = tokio::task::spawn_blocking(move || std::fs::metadata(program)).await;
            let missing = matches!(looked, Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound);
            if !missing {
                return;
            }
            self.let_go(Rest::Growing);
            let end = DecodeEnd::ProgramMissing;
            self.status.set(State::after(&end), (&end).into(), &end);
            sleep(LOOK_FOR_DECODER).await;
        }
    }

    /// Joins the session of the sub stream, or starts it.
    async fn join(&self) -> Result<Video, LiveError> {
        let Ok(lease) = self.sub.acquire_for(Holder::Analysis).await else {
            // The service stops, which also ends whoever waits here.
            return std::future::pending().await;
        };
        let hub = lease.hub().clone();
        let mut given_up = self.given_up.subscribe();
        self.hold().keep(lease, Instant::now());
        // Both may have changed before there was a lease to give up.
        if !*self.main_is_settled.borrow() {
            self.give_up(Miss::MainLost);
        }
        self.look_at_link();
        let joined = LiveSource::subscribe(&hub, &self.camera, Stream::Sub, Mode::All);
        let miss = tokio::select! {
            biased;
            _ = given_up.changed() => return Err(LiveError::SourceUnavailable),
            joined = timeout(WAIT_FOR_VIDEO, joined) => match joined {
                Ok(Ok(inner)) => return Ok(Video { inner, given_up, last: None }),
                Ok(Err(error)) => Miss::from(error),
                Err(_) => Miss::Silent,
            },
        };
        self.give_up(miss);
        Err(LiveError::SourceUnavailable)
    }
}

fn is_streaming(state: &ConnectionState) -> bool {
    matches!(state, ConnectionState::Streaming { .. })
}

/// Waits until the stream runs; for ever if its supervisor has ended.
async fn runs(stream: &mut watch::Receiver<ConnectionState>) {
    let it_runs = stream.wait_for(is_streaming).await.is_ok();
    // The last state stays readable after the end: it would be `Streaming` and lost at the same time.
    if !it_runs || stream.has_changed().is_err() {
        std::future::pending::<()>().await;
    }
}

/// Waits until the stream does not run.
async fn lost(stream: &mut watch::Receiver<ConnectionState>) {
    // An error means that its supervisor has ended, and the stream with it.
    let _ = stream.wait_for(|state| !is_streaming(state)).await;
}

/// The sub stream, until the lease is given up. A viewer may hold the session longer.
pub(super) struct Video {
    inner: Subscription,
    given_up: watch::Receiver<()>,
    /// When the last fragment came.
    last: Option<Instant>,
}

impl LiveSubscription for Video {
    fn init(&self) -> &LiveInit {
        self.inner.init()
    }

    async fn next(&mut self) -> LiveItem {
        tokio::select! {
            biased;
            _ = self.given_up.changed() => {
                // Video that still arrives goes on without the analysis, which is not the end of the video.
                let arrives = self.last.is_some_and(|last| last.elapsed() < PAUSE);
                LiveItem::End(if arrives {
                    LiveEndReason::Restarted
                } else {
                    LiveEndReason::SourceLost
                })
            }
            item = LiveSubscription::next(&mut self.inner) => {
                self.last = Some(Instant::now());
                item
            }
        }
    }
}

#[cfg(test)]
mod tests;
