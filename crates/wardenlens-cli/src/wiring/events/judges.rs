//! The engine's side of the judges of `motion` events (ADR 0017 section 6): what a judge sends the engine,
//! what the engine tells it, and the two queues between them. A user's word on an event ([`super::review`]) comes in the
//! same queue, so that the engine sees one order of verdicts.
//!
//! **The engine never waits for a judge.** When one of the queues is full:
//!
//! * *To a judge* ([`NOTICE_CAPACITY`] each): the notice is dropped, and the drop is logged. The engine opens at most 10
//!   events at once and then one per 10 s, so the queue fills only if the judge has read nothing for over
//!   3 minutes. It renews no lease in that time, so every event the engine holds has the verdict `None` by
//!   then, and none of them can be hidden any more. A judge that goes on reads its notices before it renews
//!   the lease.
//! * *From the judges* ([`JUDGED_CAPACITY`] for all): the judge waits. Nothing is dropped, because a lost
//!   "this is real after all" would leave an event hidden. While it waits it renews no lease, so what it
//!   had filtered is shown after 5 s.

use std::collections::BTreeMap;

use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;
use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    Change, Engine, Event, EventId, EventSources, OpenTimes, Transition, Verdict,
};
use wardenlens_core::time::MonoMs;

/// The openings and closings that wait for one judge.
pub(crate) const NOTICE_CAPACITY: usize = 64;
/// The messages of all judges that wait for the engine: some seconds of leases, and verdicts.
pub(super) const JUDGED_CAPACITY: usize = 256;

/// What a judge sends the engine.
#[derive(Debug)]
pub(crate) enum FromJudge {
    /// From now on the judge of `camera` wants to know its `motion` events. It replaces an earlier one.
    Join {
        camera: CameraId,
        notices: mpsc::Sender<Notice>,
    },
    /// The analysis of `camera` works: its newest valid frame arrived at `frame`.
    Analysed { camera: CameraId, frame: MonoMs },
    /// Video of `camera` arrives again after a silence. This does not come from the judge, which may be the one that
    /// hangs.
    VideoArrives { camera: CameraId },
    /// A verdict on an event of `camera`. `is_complete`: its video is lost, and the evidence up to there is complete.
    Judged {
        camera: CameraId,
        id: EventId,
        verdict: Verdict,
        is_complete: bool,
    },
    /// Not from a judge: a user said that this event is no false alarm, and this is how it is stored now.
    MadeReal {
        event: Event,
        /// Whether that changed the store; if not, everybody has heard of it.
        is_change: bool,
    },
}

/// What the engine tells the judge of a camera about its `motion` events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Notice {
    Opened {
        id: EventId,
        times: OpenTimes,
        /// All it has at the open.
        sources: EventSources,
    },
    /// `at`: when the step that closed it was taken.
    Closed { id: EventId, at: MonoMs },
}

/// The judges that joined.
#[derive(Debug, Default)]
pub(super) struct Judges(BTreeMap<CameraId, Desk>);

#[derive(Debug)]
struct Desk {
    notices: mpsc::Sender<Notice>,
    /// The last notice found no room.
    is_behind: bool,
}

impl Judges {
    pub(super) fn join(&mut self, camera: CameraId, notices: mpsc::Sender<Notice>) {
        let desk = Desk {
            notices,
            is_behind: false,
        };
        self.0.insert(camera, desk);
    }

    /// Tells the judges what `step`, the last one of `engine`, opened and closed at `now`. One step can do
    /// both with the same event. An event whose times the engine does not know is not announced; it then ends as
    /// shown.
    pub(super) fn tell(&mut self, engine: &Engine, step: &[Transition], now: MonoMs) {
        for t in step.iter().filter(|t| t.change == Change::Opened) {
            let (id, camera, sources) = (t.event.id(), t.event.camera(), t.event.sources());
            if let Some(times) = engine.open_times(camera, id) {
                self.send(camera, Notice::Opened { id, times, sources });
            }
        }
        let closed = step.iter().filter(|t| t.change == Change::Closed);
        for t in closed.filter(|t| Verdict::applies_to(t.event.kind())) {
            let (id, at) = (t.event.id(), now);
            self.send(t.event.camera(), Notice::Closed { id, at });
        }
    }

    /// The cameras whose judge has ended. It stays so: a word that it sent before may still be on the way.
    pub(super) fn ended(&self) -> Vec<CameraId> {
        let ended = self.0.iter().filter(|(_, desk)| desk.notices.is_closed());
        ended.map(|(camera, _)| camera.clone()).collect()
    }

    fn send(&mut self, camera: &CameraId, notice: Notice) {
        let Some(desk) = self.0.get_mut(camera) else {
            return; // the camera has no analysis
        };
        match desk.notices.try_send(notice) {
            Ok(()) => desk.is_behind = false,
            Err(TrySendError::Full(_)) => {
                if !std::mem::replace(&mut desk.is_behind, true) {
                    tracing::warn!(camera = %camera, "the judge of the motion events does not keep up; the events of the camera are shown");
                }
            }
            // The judge has ended, which `wiring::judge` logs. No lease is renewed any more, and at its next tick the
            // engine hears that no evidence is complete (`ended`).
            Err(TrySendError::Closed(_)) => {}
        }
    }
}
