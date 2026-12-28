//! Where the decoder of one camera gets its video, and when it may ask for it.
//!
//! The analysis comes after everything else that uses the camera:
//!
//! * It asks for the sub stream only while the **main stream** runs, and for [`SETTLED`] already. A camera with
//!   room for one session gives it to the recording. When the main stream is lost, the lease of the sub stream is
//!   given up at once, for the same reason.
//! * The login of the main stream is the login of the sub stream. So a wrong password is never tried here: the
//!   main stream would not run.
//! * After an attempt without video, and after a loss of the main stream, it gives up the lease and rests 1 minute,
//!   doubling to 15 ([`Rest::Growing`]). If the sub stream is what makes a camera drop the main one, the recording
//!   is left alone for longer and longer. A refused login, or video that cannot be analysed, is 15 minutes at once.
//! * While the decoder restarts, the lease is kept: the session of the camera goes on, and only the decoder is new.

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
use wardenlens_ingest::InstantClock;
use wardenlens_live::{HubHandle, Subscription};

use super::status::{State, Status};
use crate::wiring::live::{Holder, SubCamera, SubFault, SubLease};

/// How long the main stream must run before the sub stream is asked for.
pub(super) const SETTLED: Duration = Duration::from_secs(10);
/// How long one attempt waits for video: time for two or three connections.
pub(super) const WAIT_FOR_VIDEO: Duration = Duration::from_secs(30);
/// Video for this long, and the next rest is the shortest again.
pub(super) const STEADY: Duration = Duration::from_mins(5);
const FIRST_REST: Duration = Duration::from_mins(1);
/// The same as the wait after unanswered logins of the event sources (ADR 0012 section 5.4).
pub(super) const LONGEST_REST: Duration = Duration::from_mins(15);
/// How often a missing decoder is looked for.
pub(super) const LOOK_FOR_DECODER: Duration = Duration::from_mins(1);

/// Why an attempt gave no video.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
enum Miss {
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
    const fn error(self) -> LiveError {
        match self {
            Self::NotH264 => LiveError::CodecUnsupported,
            Self::BFrames => LiveError::BFramesUnsupported,
            Self::NotJoined(error) => error,
            Self::MainLost | Self::LoginRefused | Self::Refused | Self::Silent => {
                LiveError::SourceUnavailable
            }
        }
    }

    const fn rest(self) -> Rest {
        match self {
            Self::NotH264 | Self::BFrames | Self::LoginRefused => Rest::Longest,
            Self::MainLost | Self::Refused | Self::Silent | Self::NotJoined(_) => Rest::Growing,
        }
    }
}

/// How long the camera is left alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rest {
    Growing,
    Longest,
}

/// The lease of the sub stream, and when the next one may be asked for.
#[derive(Default)]
struct Hold {
    lease: Option<SubLease>,
    /// When the first video came with this lease.
    video_since: Option<Instant>,
    /// Leases given up since the last one with [`STEADY`] video.
    given_up: u32,
    not_before: Option<Instant>,
}

impl Hold {
    /// Gives up the lease, if there is one, and rests. Without one this was done already.
    fn give_up(&mut self, rest: Rest, now: Instant) {
        if self.lease.take().is_none() {
            return;
        }
        let video_since = self.video_since.take();
        if video_since.is_some_and(|since| now.saturating_duration_since(since) >= STEADY) {
            self.given_up = 0;
        }
        let rest = match rest {
            Rest::Growing => FIRST_REST
                .saturating_mul(2_u32.saturating_pow(self.given_up))
                .min(LONGEST_REST),
            Rest::Longest => LONGEST_REST,
        };
        self.given_up = self.given_up.saturating_add(1);
        self.not_before = now.checked_add(rest);
    }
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
            hold: Mutex::default(),
        }
    }

    pub(super) const fn status(&self) -> &Status {
        &self.status
    }

    /// The video for the next session of the decoder, as soon as the camera may be asked for it.
    pub(super) async fn open(self: Arc<Self>) -> Result<Video, LiveError> {
        self.rested().await;
        self.decoder_exists().await;
        // An error is impossible: `self` holds the sender.
        let _ = self
            .main_is_settled
            .subscribe()
            .wait_for(|settled| *settled)
            .await;
        match self.join().await {
            Ok(inner) => {
                self.hold().video_since.get_or_insert_with(Instant::now);
                Ok(Video {
                    inner,
                    main: self.main.clone(),
                })
            }
            Err(miss) => {
                self.hold().give_up(miss.rest(), Instant::now());
                let error = miss.error();
                let state = State::after(&DecodeEnd::NoSubscription(error));
                self.status.set(state, miss);
                Err(error)
            }
        }
    }

    /// Heeds the end of a session.
    pub(super) fn ended(&self, ended: &Ended) {
        tracing::debug!(camera = %self.camera, "decoder session ended: {ended}");
        match ended.cause {
            // Nothing that goes away soon, and without a decoder the video is of no use.
            DecodeEnd::SandboxUnavailable => self.hold().give_up(Rest::Longest, Instant::now()),
            // It may be back soon; `decoder_exists` waits for it.
            DecodeEnd::ProgramMissing => self.hold().give_up(Rest::Growing, Instant::now()),
            _ => {}
        }
        self.status.set(State::after(&ended.cause), ended);
    }

    /// Follows the main stream: lets [`open`](Self::open) go on when it has settled, and gives up the sub stream when
    /// it is lost, also between two sessions. Never ends.
    pub(super) async fn follow_main(&self) {
        let mut main = self.main.clone();
        loop {
            runs(&mut main).await;
            if timeout(self.settled, lost(&mut main)).await.is_err() {
                self.main_is_settled.send_replace(true);
                lost(&mut main).await;
                self.main_is_settled.send_replace(false);
                self.hold().give_up(Rest::Growing, Instant::now());
                // Quietly: the log says already that the main stream is down.
                self.status.set_quietly(State::SourceDown);
            }
        }
    }

    fn hold(&self) -> MutexGuard<'_, Hold> {
        self.hold.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn rested(&self) {
        loop {
            let until = self.hold().not_before;
            match until.filter(|until| *until > Instant::now()) {
                Some(until) => sleep_until(until).await,
                None => return,
            }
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
            let ended = DecodeEnd::ProgramMissing;
            self.status.set(State::after(&ended), ended);
            sleep(LOOK_FOR_DECODER).await;
        }
    }

    async fn join(&self) -> Result<Subscription, Miss> {
        let (hub, mut fault) = self.lease().await;
        let mut main = self.main.clone();
        let faulty = async {
            match fault.wait_for(Option::is_some).await.map(|fault| *fault) {
                Ok(Some(fault)) => fault,
                // The session has ended, so the hub is closed.
                _ => std::future::pending().await,
            }
        };
        let joined = LiveSource::subscribe(&hub, &self.camera, Stream::Sub, Mode::All);
        tokio::select! {
            biased;
            () = lost(&mut main) => Err(Miss::MainLost),
            fault = faulty => Err(fault.into()),
            joined = timeout(WAIT_FOR_VIDEO, joined) => {
                joined.map_err(|_| Miss::Silent)?.map_err(Miss::from)
            }
        }
    }

    /// The hub of the sub stream. The new lease replaces the one that is held, so that session goes on.
    async fn lease(&self) -> (HubHandle<InstantClock>, watch::Receiver<Option<SubFault>>) {
        let Ok(lease) = self.sub.acquire_for(Holder::Analysis).await else {
            // The service stops, which also ends whoever waits here.
            return std::future::pending().await;
        };
        let parts = (lease.hub().clone(), lease.fault());
        self.hold().lease = Some(lease);
        parts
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

/// The sub stream, for as long as the main stream runs.
pub(super) struct Video {
    inner: Subscription,
    main: watch::Receiver<ConnectionState>,
}

impl LiveSubscription for Video {
    fn init(&self) -> &LiveInit {
        self.inner.init()
    }

    async fn next(&mut self) -> LiveItem {
        tokio::select! {
            biased;
            () = lost(&mut self.main) => LiveItem::End(LiveEndReason::SourceLost),
            item = LiveSubscription::next(&mut self.inner) => item,
        }
    }
}

#[cfg(test)]
mod tests;
