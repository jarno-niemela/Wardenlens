//! The last seconds of cell activity of one camera, in memory.
//!
//! A ring of fixed length with one writer. Every reader has its own place in it, so a slow reader delays nobody
//! and nothing queues up for it: what it was too slow for is gone, and it is told how many reports that were.

use std::collections::VecDeque;
use std::sync::Arc;

use tokio::sync::watch;
use wardenlens_core::motion::KeptReport;
use wardenlens_core::time::MonoMs;

/// The reports that are kept: 10 s. The judge looks back 3 s (ADR 0017 section 5); the rest is the time a reader
/// may fall behind. A report has at most about 32 KB, so a camera has at most 1.6 MB of them.
pub(super) const KEPT_REPORTS: usize = 50;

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
}

/// Where the analysis puts its reports.
#[derive(Debug)]
pub(super) struct Writer(watch::Sender<Ring>);

impl Writer {
    pub(super) fn new() -> (Self, Reports) {
        let (sender, ring) = watch::channel(Ring {
            kept: VecDeque::with_capacity(KEPT_REPORTS),
            first: 0,
        });
        (Self(sender), Reports(ring))
    }

    pub(super) fn push(&self, arrived: Arrived) {
        self.0.send_modify(|ring| {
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
pub(crate) struct Reports(watch::Receiver<Ring>);

#[cfg_attr(not(test), expect(dead_code, reason = "read by the judge of #824"))]
impl Reports {
    /// A reader that starts with the oldest report that is kept.
    pub(crate) fn reader(&self) -> Reader {
        let ring = self.0.clone();
        let next = ring.borrow().first;
        Reader { ring, next }
    }
}

/// What a [`Reader`] gets, in the order of the frames.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), expect(dead_code, reason = "read by the judge of #824"))]
pub(crate) enum Read {
    Report(Arc<Arrived>),
    /// The reader was too slow for this many reports; the next one follows them. The numbers of the frames
    /// ([`wardenlens_core::motion::Report::frame`]) have the same hole.
    Missed(u64),
}

/// One reader's place.
#[derive(Debug)]
#[cfg_attr(not(test), expect(dead_code, reason = "read by the judge of #824"))]
pub(crate) struct Reader {
    ring: watch::Receiver<Ring>,
    next: u64,
}

#[cfg_attr(not(test), expect(dead_code, reason = "read by the judge of #824"))]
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
