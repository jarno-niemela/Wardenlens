//! The byte-budgeted live tee (ADR 0008 section 1, ticket #412).
//!
//! The recorder's own thread takes each frame from the supervisor's channel (the supervisor sends straight
//! into it, as before #412) and offers a copy with [`LiveTee::offer`] before it hands the frame to the
//! recorder. `offer` uses only `try_acquire` and `try_send`: it never waits, so the recorder never lags out
//! and never waits on a viewer, and the recorder path buffers what it always did. The copy is bounded in **bytes**: every frame is
//! charged `len + 256` against `live.tee_bytes` (a [`Semaphore`] whose permits are bytes) **before** the
//! copy is made; a frame that cannot be charged is a loss for live only. The charge travels with the frame
//! through the pump to the hub, and the hub's held-back frame keeps its charge until the next frame has been
//! published (the next charge is taken on arrival, so two frames are charged at once).
//!
//! After a loss the tee **carries the parameter sets forward** (ingest sends them once; a newer set replaces
//! the kept one) and flags the next frame it delivers `discontinuity`.

use std::sync::Arc;

use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::task::JoinHandle;
use wardenlens_core::live::LiveLimits;
use wardenlens_core::time::MonotonicClock;
use wardenlens_core::video::{Frame, H264Params};

use crate::hub::{LiveHub, run_ticks};
use crate::limits::FRAME_OVERHEAD_BYTES;

/// A frame with its byte charge.
struct Charged {
    frame: Frame,
    charge: OwnedSemaphorePermit,
}

/// A charged copy that was staged but not yet handed to the pump. Part of the lower-level API that
/// [`LiveTee::offer`] is built on ([`LiveTee::stage`] then [`LiveTee::deliver`]).
///
/// **Contract:** the owed parameter sets and the pending discontinuity moved into this copy when it was
/// staged. Dropping a `Staged` without delivering it releases its charge but **consumes** them: the next frame
/// is not flagged and does not get the params. The caller must therefore `deliver` every `Staged`; `offer`
/// always does.
#[must_use = "a staged frame is lost unless it is passed to `LiveTee::deliver`"]
pub struct Staged(Charged);

/// The producer end of the tee: owned by the recorder's frame source, one per hub. Not `Clone`.
pub struct LiveTee {
    budget: Arc<Semaphore>,
    tx: mpsc::Sender<Charged>,
    /// Parameter sets of a frame that was not delivered, owed to the next delivered one.
    owed_params: Option<H264Params>,
    /// A frame was lost: the next delivered frame is a discontinuity.
    pending_discontinuity: bool,
    lost: u64,
}

/// The consumer end: pass it to [`spawn_producer`], which runs the pump on it.
pub struct TeeReceiver(mpsc::Receiver<Charged>);

/// A tee with the budget `limits.tee_bytes()`.
#[must_use]
pub fn tee(limits: &LiveLimits) -> (LiveTee, TeeReceiver) {
    // `Semaphore::new` panics above `MAX_PERMITS`; the validated range is far below it.
    let budget = usize::try_from(limits.tee_bytes())
        .unwrap_or(usize::MAX)
        .min(Semaphore::MAX_PERMITS);
    // Every queued frame holds at least `FRAME_OVERHEAD_BYTES` of the budget, so the byte budget is the bound;
    // the slot count is the same bound in frames and only exists because the channel needs a capacity.
    let slots = (budget / FRAME_OVERHEAD_BYTES).max(1);
    let (tx, rx) = mpsc::channel(slots);
    (
        LiveTee {
            budget: Arc::new(Semaphore::new(budget)),
            tx,
            owed_params: None,
            pending_discontinuity: false,
            lost: 0,
        },
        TeeReceiver(rx),
    )
}

impl Staged {
    /// The charged copy (what the pump will publish).
    #[must_use]
    pub const fn frame(&self) -> &Frame {
        &self.0.frame
    }
}

impl LiveTee {
    #[cfg(test)]
    pub(crate) fn budget(&self) -> Arc<Semaphore> {
        Arc::clone(&self.budget)
    }

    /// Offers a copy of `frame` to the hub's pump: charges `len + 256` and copies it, or counts a loss. The
    /// charge is taken **before** the copy, and a frame that cannot be charged is never copied. The copy
    /// carries the owed parameter sets and the pending discontinuity. Never waits and never fails, so it may
    /// run on the recorder's thread before the frame is handed on.
    pub fn offer(&mut self, frame: &Frame) {
        if let Some(staged) = self.stage(frame) {
            self.deliver(staged);
        }
    }

    /// The lower-level half of [`LiveTee::offer`]: the charge and the copy, without the hand-over. Public for
    /// callers that must inspect the copy before handing it on; `offer` is `stage` then `deliver`.
    ///
    /// The owed parameter sets and the pending discontinuity move **into the returned copy**; if it is dropped
    /// undelivered they are gone (see [`Staged`]), so deliver every `Staged`.
    pub fn stage(&mut self, frame: &Frame) -> Option<Staged> {
        let cost = frame.data.len().saturating_add(FRAME_OVERHEAD_BYTES);
        let charge = u32::try_from(cost)
            .ok()
            .and_then(|n| Arc::clone(&self.budget).try_acquire_many_owned(n).ok());
        let Some(charge) = charge else {
            self.lose(frame.params.clone());
            return None;
        };
        let mut copy = frame.clone();
        if let Some(owed) = self.owed_params.take()
            && copy.params.is_none()
        {
            copy.params = Some(owed);
        }
        if self.pending_discontinuity {
            copy.discontinuity = true;
            self.pending_discontinuity = false;
        }
        Some(Staged(Charged {
            frame: copy,
            charge,
        }))
    }

    /// The lower-level half of [`LiveTee::offer`]: hands a staged copy to the pump. Never waits. If the pump
    /// cannot take it (it ended), the copy is a loss and its parameter sets and discontinuity are owed to the
    /// next one.
    pub fn deliver(&mut self, staged: Staged) {
        if let Err(e) = self.tx.try_send(staged.0) {
            let charged = match e {
                mpsc::error::TrySendError::Full(c) | mpsc::error::TrySendError::Closed(c) => c,
            };
            // The copy carried the owed parameters and flag: they are owed again, merged with its own.
            self.lose(charged.frame.params);
            // The flag of the lost copy is covered by `lose`, which flags the next frame.
        }
    }

    /// Frames lost to live so far (the recorder never loses one here). The cli logs it when the recorder
    /// ends; #301 exposes it as a gauge.
    #[must_use]
    pub const fn lost(&self) -> u64 {
        self.lost
    }

    /// Bytes of the budget currently free (for tests and gauges).
    #[must_use]
    pub fn available_bytes(&self) -> usize {
        self.budget.available_permits()
    }

    fn lose(&mut self, params: Option<H264Params>) {
        self.lost = self.lost.saturating_add(1);
        self.pending_discontinuity = true;
        if params.is_some() {
            self.owed_params = params;
        }
    }
}

/// Publishes every teed frame to `hub` until the tee is dropped. The tee charge of a frame is held until the
/// **next** frame has been published (the hub holds a frame back by one frame) and then released. What the
/// hub keeps of a frame longer, for instance the held-back frame across a loss, is bounded by the window
/// cap `W`, not by the tee charge: the tee budget covers only the frames in flight to the hub. Dropping the
/// hub's last producer closes it, so when this ends the hub ends `SourceLost`.
pub(crate) async fn run_pump<C: MonotonicClock>(mut rx: TeeReceiver, hub: LiveHub<C>) {
    // The charge of the frame the hub holds back; replacing it releases the charge of the one before.
    let mut held_back: Option<OwnedSemaphorePermit> = None;
    while let Some(Charged { frame, charge }) = rx.0.recv().await {
        hub.publish(frame);
        held_back = Some(charge);
    }
    drop(held_back);
}

/// The two tasks [`spawn_producer`] started.
#[derive(Debug)]
pub struct ProducerTasks {
    /// `run_pump`: ends when the tee is dropped (and then closes the hub).
    pub pump: JoinHandle<()>,
    /// [`run_ticks`]: ends within one tick of the hub closing.
    pub ticks: JoinHandle<()>,
}

/// Spawns the pump and, next to it, [`run_ticks`] (without it a quiet source is never ended as
/// `SourceLost`).
///
/// # Panics
/// Panics if called outside a tokio runtime (it uses `tokio::spawn`).
pub fn spawn_producer<C>(rx: TeeReceiver, hub: LiveHub<C>) -> ProducerTasks
where
    C: MonotonicClock + Send + Sync + 'static,
{
    let ticks = tokio::spawn(run_ticks(hub.handle()));
    let pump = tokio::spawn(run_pump(rx, hub));
    ProducerTasks { pump, ticks }
}
