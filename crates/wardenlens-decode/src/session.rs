//! One child from start to grave.

use std::io;
use std::pin::{Pin, pin};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::task::Poll;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::{Child, ChildStderr, ChildStdin};
use tokio::sync::mpsc::Sender;
use tokio::sync::watch;
use tokio::time::{Instant, sleep_until, timeout};
use wardenlens_core::live::{LiveEndReason, LiveItem, LiveSubscription};
use wardenlens_core::time::MonotonicClock;

use crate::command::DecoderCommand;
use crate::end::{DecodeEnd, Ended};
use crate::frame::{DecoderEvent, FRAME_BYTES, Frame};
use crate::intake::{Held, Intake, Meter};
use crate::stderr::{Drained, Stderr};
use crate::timeline::{Timeline, length};
use crate::watchdog::{NEXT_FRAME, Verdict, Watchdog};

/// Reads per frame. ffmpeg needs 2 to 3 (the pipe holds 64 KiB) and at most 29 if each brought one page. A child that writes single bytes costs the
/// service a third of a core, at 5 frames per second and for as long as it likes.
const MAX_READS: usize = 1024;

/// How a session went.
pub(crate) struct Report {
    /// `None` if the consumer is gone.
    pub(crate) ended: Option<Ended>,
    pub(crate) frames_for: Duration,
}

/// Why the work with the child stopped.
enum Stop {
    /// The consumer dropped its handle.
    Abandoned,
    /// The child closed its output after this many bytes of an unfinished frame.
    OutputEnd(usize),
    Because(DecodeEnd),
}

/// What the parts of a session share. Never locked across an await.
struct Shared(Mutex<(Timeline, Watchdog, Meter)>);

impl Shared {
    fn lock(&self) -> MutexGuard<'_, (Timeline, Watchdog, Meter)> {
        // Nothing under the lock can panic half way.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Runs one child until it or its input ends. It is dead and reaped when this returns; dropping the future kills it, and the runtime reaps it.
pub(crate) async fn run<S, C>(
    command: &DecoderCommand,
    subscription: S,
    clock: &C,
    events: &Sender<DecoderEvent>,
    intake: &watch::Sender<Intake>,
) -> Report
where
    S: LiveSubscription + Send,
    C: MonotonicClock + Sync,
{
    let failed = |step, source| Report {
        ended: Some(Ended {
            cause: DecodeEnd::Io { step, source },
            stderr: String::new(),
        }),
        frames_for: Duration::ZERO,
    };
    let mut child = match command.build().spawn() {
        Ok(child) => child,
        Err(e) => return failed("start the decoder's launcher", e),
    };
    let (Some(stdin), Some(mut stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return failed("take the decoder's pipes", io::ErrorKind::BrokenPipe.into());
    };
    let mut stderr = Stderr::new(stderr);
    let mut complaints = match stderr.listener() {
        Ok(listener) => listener,
        Err(e) => return failed("copy the descriptor of the decoder's messages", e),
    };
    let shared = Shared(Mutex::new((
        Timeline::default(),
        Watchdog::new(Instant::now()),
        Meter::new(intake.clone()),
    )));

    // In the order of who is asked first. The input is dropped here, so a lagging subscription ends before the child is reaped.
    let stop = first([
        pin!(abandoned(events)),
        pin!(messages(&mut stderr)),
        pin!(frames(
            &mut stdout,
            || complaints.heard_more(),
            events,
            &shared
        )),
        pin!(input(stdin, subscription, clock, &shared)),
        pin!(deadlines(&shared)),
    ])
    .await;
    let cause = match stop {
        Stop::Abandoned => None,
        Stop::Because(cause) => Some(cause),
        Stop::OutputEnd(partial) => Some(last_words(&mut child, &mut stderr, partial).await),
    };
    // It fails only for a child that is reaped already; otherwise dropping `child` tries again.
    let _ = child.kill().await;

    let guard = shared.lock();
    let cause = cause.map(|cause| match (cause, guard.1.end_of_input()) {
        // That is how a child ends that has no more input.
        (DecodeEnd::Exited(0), Some(reason)) => DecodeEnd::InputEnded(reason),
        (cause, _) => cause,
    });
    guard.2.ended(guard.0.is_empty(), cause.as_ref());
    Report {
        ended: cause.map(|cause| Ended {
            cause,
            stderr: stderr.escaped(),
        }),
        frames_for: guard.1.frames_for(),
    }
}

/// The first of `parts` to finish.
async fn first<const N: usize>(
    mut parts: [Pin<&mut (dyn Future<Output = Stop> + Send)>; N],
) -> Stop {
    std::future::poll_fn(|cx| {
        for part in &mut parts {
            if let Poll::Ready(stop) = part.as_mut().poll(cx) {
                return Poll::Ready(stop);
            }
        }
        Poll::Pending
    })
    .await
}

/// Without this a child that gives no frames would outlive the consumer's interest.
async fn abandoned(events: &Sender<DecoderEvent>) -> Stop {
    events.closed().await;
    Stop::Abandoned
}

/// Keeps stderr empty.
async fn messages(stderr: &mut Stderr<impl AsyncRead + Unpin>) -> Stop {
    match stderr.drain().await {
        // A child may close it and go on.
        Drained::Closed => std::future::pending().await,
        Drained::Flood => Stop::Because(DecodeEnd::StderrFlood),
        Drained::Failed(source) => Stop::Because(DecodeEnd::Io {
            step: "read the decoder's messages",
            source,
        }),
    }
}

/// Reads whole frames and queues them. While the queue is full nothing is read, so the child waits.
async fn frames(
    stdout: &mut (impl AsyncRead + Unpin),
    mut complained: impl FnMut() -> bool,
    events: &Sender<DecoderEvent>,
    shared: &Shared,
) -> Stop {
    loop {
        let mut picture = vec![0_u8; FRAME_BYTES];
        let mut got = 0_usize;
        let mut reads = 0_usize;
        while let Some(rest) = picture.get_mut(got..).filter(|rest| !rest.is_empty()) {
            if reads == MAX_READS {
                return Stop::Because(DecodeEnd::TinyWrites);
            }
            reads = reads.saturating_add(1);
            match stdout.read(rest).await {
                Ok(0) => return Stop::OutputEnd(got),
                Ok(n) => got = got.saturating_add(n),
                Err(source) => {
                    return Stop::Because(DecodeEnd::Io {
                        step: "read the decoder's output",
                        source,
                    });
                }
            }
        }
        let stamp = {
            let mut guard = shared.lock();
            let (line, watchdog, meter) = &mut *guard;
            watchdog.frame_read();
            let normal = line.held().normal;
            let Some(stamp) = line.next_frame(complained()) else {
                return Stop::Because(DecodeEnd::AheadOfInput);
            };
            let now = line.held().now;
            meter.frame_read(Held { now, normal }, stamp.lost, Instant::now());
            stamp
        };
        let event = DecoderEvent::Frame(Frame::new(picture, stamp));
        if events.send(event).await.is_err() {
            return Stop::Abandoned;
        }
        let mut guard = shared.lock();
        guard.1.frame_queued(Instant::now());
        guard.2.frame_queued();
    }
}

/// Writes the init segment, then one fragment at a time. A slow child makes this wait, never the producer: the subscription then ends as `lagged`.
/// Nothing is left out of the middle, since that would damage every picture up to the next keyframe.
async fn input<S, C>(mut stdin: ChildStdin, mut subscription: S, clock: &C, shared: &Shared) -> Stop
where
    S: LiveSubscription,
    C: MonotonicClock,
{
    let init = subscription.init().init_segment.clone();
    shared.lock().1.write_started(Instant::now());
    let mut written = stdin.write_all(&init).await;
    while written.is_ok() {
        {
            let mut guard = shared.lock();
            guard.1.write_done(Instant::now());
            let held = guard.0.held();
            guard.2.write_done(held, Instant::now());
        }
        match subscription.next().await {
            LiveItem::Fragment(fragment) => {
                {
                    let mut guard = shared.lock();
                    guard.0.feed(fragment.tfdt, fragment.duration, clock.now());
                    guard.1.write_started(Instant::now());
                    let held = guard.0.held();
                    guard
                        .2
                        .write_started(held, length(fragment.duration), Instant::now());
                }
                written = stdin.write_all(&fragment.bytes).await;
            }
            end => {
                let reason = match end {
                    LiveItem::End(reason) => reason,
                    // An item this crate does not know cannot be decoded, and leaving it out would damage the pictures: start again.
                    _ => LiveEndReason::Restarted,
                };
                let mut guard = shared.lock();
                guard.0.input_ended();
                guard.1.input_ended(reason, Instant::now());
                break;
            }
        }
    }
    // Closing stdin lets the child finish the last pictures. After a failed write the child is about to end by itself, and how it does is the
    // cause to report; if it does not, the deadline runs, because the write counts as unfinished.
    drop(stdin);
    std::future::pending().await
}

async fn deadlines(shared: &Shared) -> Stop {
    loop {
        let verdict = shared.lock().1.verdict(Instant::now());
        match verdict {
            Verdict::Expired(cause) => return Stop::Because(cause),
            Verdict::LookAgain(at) => sleep_until(at).await,
        }
    }
}

/// The child closed its output, so it should be ending: how it does is the cause.
async fn last_words(
    child: &mut Child,
    stderr: &mut Stderr<ChildStderr>,
    partial: usize,
) -> DecodeEnd {
    let ending = async {
        match stderr.drain().await {
            Drained::Flood => return DecodeEnd::StderrFlood,
            // The exit code still says what happened.
            Drained::Closed | Drained::Failed(_) => {}
        }
        match child.wait().await {
            Ok(status) => DecodeEnd::from_status(status, stderr.kept(), partial),
            Err(source) => DecodeEnd::Io {
                step: "wait for the decoder",
                source,
            },
        }
    };
    timeout(NEXT_FRAME, ending)
        .await
        .unwrap_or(DecodeEnd::OutputClosed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gives `left` bytes, `first` at first and then in pieces of `size`, and then fails.
    struct Pieces {
        first: usize,
        size: usize,
        left: usize,
    }

    impl AsyncRead for Pieces {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
            buffer: &mut tokio::io::ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            let size = match std::mem::take(&mut self.first) {
                0 => self.size,
                first => first,
            };
            let n = size.min(self.left).min(buffer.remaining());
            if n == 0 {
                return Poll::Ready(Err(io::ErrorKind::ConnectionReset.into()));
            }
            buffer.put_slice(&vec![0; n]);
            self.left = self.left.saturating_sub(n);
            Poll::Ready(Ok(()))
        }
    }

    fn fed() -> Shared {
        let mut line = Timeline::default();
        line.feed(0, 9000, wardenlens_core::time::MonoMs::from_millis(0));
        let (watchdog, meter) = (
            Watchdog::new(Instant::now()),
            Meter::new(watch::Sender::default()),
        );
        Shared(Mutex::new((line, watchdog, meter)))
    }

    /// How `frames` ends for two frames in pieces like these, and how many came through.
    async fn read_two(first: usize, size: usize) -> (String, usize) {
        let (sender, mut events) = tokio::sync::mpsc::channel(2);
        let left = 2 * FRAME_BYTES;
        let stop = frames(&mut Pieces { first, size, left }, || false, &sender, &fed()).await;
        let Stop::Because(cause) = stop else {
            panic!("it did not fail")
        };
        let came = std::iter::from_fn(|| events.try_recv().ok()).count();
        (cause.to_string(), came)
    }

    #[tokio::test]
    async fn a_frame_may_take_1024_reads_and_no_more() {
        // The first frame is 624 bytes and 1023 pieces of 112. The second one needs 1029 of them.
        let (cause, came) = read_two(624, 112).await;
        assert!(came == 1 && cause.contains("too many pieces"), "{cause}");
        // 512 bytes and 1024 pieces.
        let (cause, came) = read_two(512, 112).await;
        assert!(came == 0 && cause.contains("too many pieces"), "{cause}");
        // 600 reads each: every frame counts from zero.
        let (cause, came) = read_two(0, 192).await;
        assert!(
            came == 2 && cause.contains("read the decoder's output"),
            "{cause}"
        );
    }

    #[tokio::test]
    async fn messages_that_cannot_be_read_end_the_session() {
        let mut stderr = Stderr::new(Pieces {
            first: 0,
            size: 5,
            left: 10,
        });
        let Stop::Because(DecodeEnd::Io { step, source }) = messages(&mut stderr).await else {
            panic!("it did not fail")
        };
        assert_eq!(step, "read the decoder's messages");
        assert_eq!(source.kind(), io::ErrorKind::ConnectionReset);
    }

    /// Paused time moves only when nothing else can happen, so the 5 s pass at once and the order is certain.
    #[tokio::test(start_paused = true)]
    async fn a_child_that_closes_its_output_and_stays_is_given_5_s() {
        let start = |arguments: &[&str]| {
            tokio::process::Command::new("/bin/sleep")
                .args(arguments)
                .stderr(std::process::Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap()
        };
        let mut child = start(&["600"]);
        let mut stderr = Stderr::new(child.stderr.take().unwrap());
        let before = Instant::now();
        let end = last_words(&mut child, &mut stderr, 0).await;
        assert!(matches!(end, DecodeEnd::OutputClosed), "{end:?}");
        assert_eq!(before.elapsed(), NEXT_FRAME);
        child.kill().await.unwrap();
    }
}
