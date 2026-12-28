//! Child after child, for as long as somebody wants the frames.

use std::pin::pin;
use std::task::Poll;

use tokio::sync::mpsc::{Receiver, Sender, channel};
use tokio::time::sleep;
use wardenlens_core::live::{LiveError, LiveSubscription};
use wardenlens_core::time::MonotonicClock;

use crate::command::DecoderCommand;
use crate::end::{DecodeEnd, Ended};
use crate::frame::DecoderEvent;
use crate::restart::RestartDelay;
use crate::session::{self, Report};

/// Frames that wait for the consumer. When both places are taken, the reader waits, then the child, then the subscription lags and ends.
const QUEUED_EVENTS: usize = 2;

/// The frames of one camera. Dropping it ends the supervision, and the child is killed and reaped.
#[derive(Debug)]
pub struct Decoder {
    events: Receiver<DecoderEvent>,
}

impl Decoder {
    /// The next frame or end; `None` when the supervision future was dropped. Cancel-safe.
    pub async fn next(&mut self) -> Option<DecoderEvent> {
        self.events.recv().await
    }
}

/// Supervises the decoder of one camera. The future does the work: spawn it on the runtime (it needs the I/O and time drivers). It ends when the
/// [`Decoder`] is dropped. If the future is dropped first, the child is killed too and the runtime reaps it.
///
/// Each session calls `subscribe`, starts a child and feeds it. After **every** end the child is killed and reaped, the subscription is dropped,
/// [`DecoderEvent::Ended`] is queued, and the next session waits 1 s, doubling to 60 s (1 s again after 60 s of frames).
///
/// `clock` gives the arrival times.
pub fn supervise<S, C, F, Fut>(
    command: DecoderCommand,
    clock: C,
    subscribe: F,
) -> (Decoder, impl Future<Output = ()> + Send)
where
    S: LiveSubscription + Send,
    C: MonotonicClock + Send + Sync,
    F: FnMut() -> Fut + Send,
    Fut: Future<Output = Result<S, LiveError>> + Send,
{
    let (sender, events) = channel(QUEUED_EVENTS);
    (Decoder { events }, run(command, clock, subscribe, sender))
}

async fn run<S, C, F, Fut>(
    command: DecoderCommand,
    clock: C,
    mut subscribe: F,
    events: Sender<DecoderEvent>,
) where
    S: LiveSubscription + Send,
    C: MonotonicClock + Send + Sync,
    F: FnMut() -> Fut + Send,
    Fut: Future<Output = Result<S, LiveError>> + Send,
{
    let mut delay = RestartDelay::new();
    while let Some(subscription) = unless_closed(&events, subscribe()).await {
        let report = match subscription {
            // It notices a consumer that is gone by itself, so that the child is reaped before this returns.
            Ok(subscription) => session::run(&command, subscription, &clock, &events).await,
            Err(e) => Report {
                ended: Some(Ended {
                    cause: DecodeEnd::NoSubscription(e),
                    stderr: String::new(),
                }),
                frames_for: std::time::Duration::ZERO,
            },
        };
        let Some(ended) = report.ended else { return };
        if events.send(DecoderEvent::Ended(ended)).await.is_err() {
            return;
        }
        let wait = sleep(delay.after(report.frames_for));
        if unless_closed(&events, wait).await.is_none() {
            return;
        }
    }
}

/// `work`, or `None` as soon as the consumer is gone.
async fn unless_closed<T>(
    events: &Sender<DecoderEvent>,
    work: impl Future<Output = T>,
) -> Option<T> {
    let mut closed = pin!(events.closed());
    let mut work = pin!(work);
    std::future::poll_fn(|cx| {
        if closed.as_mut().poll(cx).is_ready() {
            return Poll::Ready(None);
        }
        work.as_mut().poll(cx).map(Some)
    })
    .await
}
