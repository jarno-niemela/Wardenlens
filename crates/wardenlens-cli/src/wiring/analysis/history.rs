//! The last seconds of cell activity of one camera, in memory.
//!
//! A ring of fixed length with one writer. Every reader has its own place in it, so a slow reader delays nobody
//! and nothing queues up for it: what it was too slow for is gone, and it is told how many reports that were.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;
use wardenlens_core::motion::KeptReport;
use wardenlens_core::time::MonoMs;
use wardenlens_decode::Intake;

/// The reports that are kept: 10 s. The judge looks back 3 s (ADR 0017 section 5); the rest is the time a reader
/// may fall behind. A report has at most about 32 KB, so a camera has at most 1.6 MB of them.
pub(super) const KEPT_REPORTS: usize = 50;

/// Video that arrived so recently may be the beginning of more. Also the longest pause that is not a silence.
pub(crate) const PAUSE: Duration = Duration::from_secs(1);

/// The report of one frame, and when that frame arrived.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Arrived {
    /// The arrival of the newest video that belongs to the frame, on the clock of the event sources and the engine.
    pub(crate) at: MonoMs,
    pub(crate) report: KeptReport,
}

#[derive(Debug, Default)]
struct Ring {
    kept: VecDeque<Arc<Arrived>>,
    /// The place of the oldest one, counted from the first report ever.
    first: u64,
    /// The decoder has delivered a frame whose report is still to come.
    is_waiting: bool,
}

/// Where the analysis puts its reports.
#[derive(Debug)]
pub(crate) struct Writer {
    ring: watch::Sender<Ring>,
    /// Instead of a decoder: every frame arrives when it is given out.
    #[cfg(test)]
    fake: Option<watch::Sender<Intake>>,
}

impl Writer {
    /// For the reports of the frames whose video is `video`.
    pub(crate) fn new_of(video: watch::Receiver<Intake>) -> (Self, Reports) {
        let (sender, ring) = watch::channel(Ring {
            kept: VecDeque::with_capacity(KEPT_REPORTS),
            first: 0,
            is_waiting: false,
        });
        let writer = Self {
            ring: sender,
            #[cfg(test)]
            fake: None,
        };
        (writer, Reports { ring, video })
    }

    #[cfg(test)]
    pub(crate) fn new() -> (Self, Reports) {
        let (sender, video) = watch::channel(Intake::default());
        let (mut writer, reports) = Self::new_of(video);
        writer.fake = Some(sender);
        (writer, reports)
    }

    #[cfg(test)]
    fn arrives(&self) {
        if let Some(fake) = &self.fake {
            fake.send_modify(|video| {
                video.newest = Some(Instant::now());
                video.frames = video.frames.saturating_add(1);
            });
        }
    }

    /// The decoder has delivered a frame, whose report comes next. If it never comes, every reader knows that there is
    /// video it has not seen ([`Reader::is_at_end`]).
    pub(crate) fn expect(&self) {
        #[cfg(test)]
        self.arrives();
        self.ring.send_if_modified(|ring| {
            ring.is_waiting = true;
            false // nothing to read yet
        });
    }

    pub(crate) fn push(&self, arrived: Arrived) {
        #[cfg(test)]
        if !self.ring.borrow().is_waiting {
            self.arrives();
        }
        self.ring.send_modify(|ring| {
            ring.is_waiting = false;
            if ring.kept.len() >= KEPT_REPORTS {
                ring.kept.pop_front();
                ring.first = ring.first.saturating_add(1);
            }
            ring.kept.push_back(Arc::new(arrived));
        });
    }
}

/// Gives out readers.
#[derive(Debug, Clone)]
pub(crate) struct Reports {
    ring: watch::Receiver<Ring>,
    video: watch::Receiver<Intake>,
}

impl Reports {
    /// Those of a camera that is not analysed.
    pub(super) fn none() -> Self {
        Writer::new_of(watch::channel(Intake::default()).1).1
    }

    /// What became of the video.
    pub(crate) fn video(&self) -> watch::Receiver<Intake> {
        self.video.clone()
    }

    /// A reader that starts with the oldest report that is kept.
    pub(crate) fn reader(&self) -> Reader {
        let (ring, video) = (self.ring.clone(), self.video());
        let next = ring.borrow().first;
        Reader { ring, video, next }
    }
}

/// What a [`Reader`] gets, in the order of the frames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Read {
    Report(Arc<Arrived>),
    /// The reader was too slow for this many reports; the next one follows them. The numbers of the frames
    /// ([`wardenlens_core::motion::Report::frame`]) have the same hole.
    Missed(u64),
}

/// What is known when no report comes any more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Silence {
    /// The camera sends nothing, and this reader has had the report of everything it sent, but for what the decoder
    /// always holds back.
    Complete,
    /// There is video that this reader knows nothing of.
    Doubt,
    /// Video arrived just now. More is known at this time.
    LookAgain(Instant),
}

/// One reader's place.
#[derive(Debug)]
pub(crate) struct Reader {
    ring: watch::Receiver<Ring>,
    video: watch::Receiver<Intake>,
    next: u64,
}

impl Reader {
    /// Every report from here on, warm-ups included. `None` when the analysis of the camera has stopped for good.
    /// Cancel-safe.
    pub(crate) async fn next(&mut self) -> Option<Read> {
        loop {
            if let Some(read) = self.ready() {
                return Some(read);
            }
            self.ring.changed().await.ok()?;
        }
    }

    /// What it means that no report comes.
    pub(crate) fn silence(&self) -> Silence {
        let video = self.video();
        let quiet_at = video.newest.and_then(|newest| newest.checked_add(PAUSE));
        if let Some(at) = quiet_at.filter(|at| *at > Instant::now()) {
            return Silence::LookAgain(at);
        }
        // The last video went unseen, or is still inside the decoder; or its frames are on the way.
        let is_unseen = video.unseen_after == Some(video.frames) || video.holds;
        if is_unseen || video.frames != self.next || !self.is_at_end() {
            Silence::Doubt
        } else {
            Silence::Complete
        }
    }

    pub(crate) fn video(&self) -> Intake {
        *self.video.borrow()
    }

    /// Whether this reader has had the report of every frame that the decoder has delivered.
    pub(super) fn is_at_end(&self) -> bool {
        let ring = self.ring.borrow();
        let written = u64::try_from(ring.kept.len()).unwrap_or(u64::MAX);
        !ring.is_waiting && self.next == ring.first.saturating_add(written)
    }

    fn ready(&mut self) -> Option<Read> {
        let ring = self.ring.borrow_and_update();
        let missed = ring.first.saturating_sub(self.next);
        if missed > 0 {
            self.next = ring.first;
            return Some(Read::Missed(missed));
        }
        let place = usize::try_from(self.next.saturating_sub(ring.first)).ok()?;
        let arrived = Arc::clone(ring.kept.get(place)?);
        self.next = self.next.saturating_add(1);
        Some(Read::Report(arrived))
    }
}
