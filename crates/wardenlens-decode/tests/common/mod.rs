//! Fakes: decoders that are shell scripts, a live subscription and a clock.

#![allow(
    dead_code,
    unreachable_pub,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr,
    clippy::arithmetic_side_effects,
    reason = "test helpers, not all used by every test file; panics are failures"
)]

use std::collections::VecDeque;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use wardenlens_core::live::{LiveEndReason, LiveFragment, LiveInit, LiveItem, LiveSubscription};
use wardenlens_core::time::{MonoMs, MonotonicClock};
use wardenlens_decode::{Decoder, DecoderCommand, DecoderEvent, Ended, Frame, supervise};

/// A hang guard only (TEST-5 (a)): the slowest of these tests takes about a second.
pub const GUARD: Duration = Duration::from_secs(60);

/// A directory with one fake launcher, and where it writes its process id.
pub struct Fake {
    dir: tempfile::TempDir,
}

impl Fake {
    /// `body` is `/bin/sh` text. Its last command must be an `exec` if it waits, so that killing the child leaves nothing behind.
    pub fn new(body: &str) -> Self {
        let fake = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        let pid = fake.pid_file();
        let text = format!("#!/bin/sh\necho $$ > '{}'\n{body}\n", pid.display());
        // Written by a child: a write descriptor of this process could be inherited by a sibling's fork ("Text file busy", #697).
        let mut writer = Command::new("/bin/sh")
            .args(["-c", r#"cat > "$1" && chmod 755 "$1""#, "sh"])
            .arg(fake.launcher())
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = writer.stdin.take().unwrap();
        stdin.write_all(text.as_bytes()).unwrap();
        drop(stdin);
        assert!(writer.wait().unwrap().success());
        fake
    }

    fn launcher(&self) -> PathBuf {
        self.dir.path().join("launcher")
    }

    fn pid_file(&self) -> PathBuf {
        self.dir.path().join("pid")
    }

    pub fn settled(&self) -> Step {
        Step::Settled(self.pid_file())
    }

    pub fn command(&self) -> DecoderCommand {
        DecoderCommand::new(self.launcher(), "/fake/decoder").unwrap()
    }

    pub fn was_started(&self) -> bool {
        self.pid_file().exists()
    }

    /// The process of the last child, `/proc/PID`. A zombie would still have it.
    pub fn process(&self) -> PathBuf {
        let pid = std::fs::read_to_string(self.pid_file()).unwrap();
        Path::new("/proc").join(pid.trim())
    }

    pub fn assert_reaped(&self) {
        assert!(!self.process().exists(), "the child is not reaped");
    }
}

/// Milliseconds that the test sets.
#[derive(Clone, Default)]
pub struct FakeClock(pub Arc<AtomicU64>);

impl MonotonicClock for FakeClock {
    fn now(&self) -> MonoMs {
        MonoMs::from_millis(self.0.load(Ordering::SeqCst))
    }
}

/// One step of a fake camera.
#[derive(Clone)]
pub enum Step {
    Fragment {
        tfdt: u64,
        duration: u32,
        bytes: Bytes,
    },
    /// The camera is silent for this long.
    Silence(Duration),
    /// The next fragment comes when the consumer has seen this many frames.
    AfterFrames(usize, tokio::sync::watch::Receiver<usize>),
    /// The next fragment comes when the child has nothing more to do: live pace that does not depend on the speed of the host.
    Settled(PathBuf),
    End(LiveEndReason),
}

/// `count` fragments of `size` bytes, 100 ms each.
pub fn video(count: u64, size: usize) -> Vec<Step> {
    (0..count)
        .map(|i| Step::Fragment {
            tfdt: i * 9000,
            duration: 9000,
            bytes: Bytes::from(vec![0; size]),
        })
        .collect()
}

/// Plays its steps, then waits for ever.
pub struct FakeVideo {
    init: LiveInit,
    steps: VecDeque<Step>,
    /// Fragments taken by the decoder.
    pub taken: Arc<AtomicUsize>,
}

impl FakeVideo {
    pub fn new(init: impl Into<Bytes>, steps: impl IntoIterator<Item = Step>) -> Self {
        Self {
            init: LiveInit::new("video/mp4".to_owned(), init.into(), 160, 120),
            steps: steps.into_iter().collect(),
            taken: Arc::default(),
        }
    }
}

impl LiveSubscription for FakeVideo {
    fn init(&self) -> &LiveInit {
        &self.init
    }

    async fn next(&mut self) -> LiveItem {
        loop {
            match self.steps.pop_front() {
                Some(Step::Fragment {
                    tfdt,
                    duration,
                    bytes,
                }) => {
                    self.taken.fetch_add(1, Ordering::SeqCst);
                    return LiveItem::Fragment(LiveFragment::new(0, tfdt, duration, false, bytes));
                }
                Some(Step::Silence(time)) => tokio::time::sleep(time).await,
                Some(Step::AfterFrames(count, mut seen)) => {
                    seen.wait_for(|&n| n >= count).await.unwrap();
                }
                Some(Step::Settled(pid)) => settled(&pid).await,
                Some(Step::End(reason)) => return LiveItem::End(reason),
                None => std::future::pending().await,
            }
        }
    }
}

/// Supervises `fake`; every session plays `steps`.
pub fn start(fake: &Fake, steps: Vec<Step>) -> (Decoder, tokio::task::JoinHandle<()>) {
    start_with(fake, Bytes::from_static(b"init"), steps)
}

pub fn start_with(
    fake: &Fake,
    init: Bytes,
    steps: Vec<Step>,
) -> (Decoder, tokio::task::JoinHandle<()>) {
    let (decoder, work) = supervise(fake.command(), FakeClock::default(), move || {
        let video = FakeVideo::new(init.clone(), steps.clone());
        async move { Ok(video) }
    });
    (decoder, tokio::spawn(work))
}

pub async fn next(decoder: &mut Decoder) -> DecoderEvent {
    // Under paused time a `timeout` would fire at once, so this guard is a thread's.
    let (alive, watched) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        if watched.recv_timeout(GUARD) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
            eprintln!("a decoder event took over {GUARD:?}");
            std::process::abort();
        }
    });
    let event = decoder.next().await.expect("the supervisor stopped");
    drop(alive);
    event
}

pub async fn next_frame(decoder: &mut Decoder) -> Frame {
    match next(decoder).await {
        DecoderEvent::Frame(frame) => frame,
        other => panic!("expected a frame, got {other:?}"),
    }
}

/// The frames up to the end of the session, and the end.
pub async fn session(decoder: &mut Decoder) -> (Vec<Frame>, Ended) {
    let mut frames = Vec::new();
    loop {
        match next(decoder).await {
            DecoderEvent::Frame(frame) => {
                // No test has more; a supervisor that takes frames without end must not fill the memory.
                assert!(frames.len() < 100, "frames without end");
                frames.push(frame);
            }
            DecoderEvent::Ended(ended) => return (frames, ended),
            other => panic!("unknown event {other:?}"),
        }
    }
}

/// Waits until the child took all its input, all it wrote was read, and all its threads sleep. Two looks without a switch between them, so none of its
/// threads woke another one in the meantime.
async fn settled(pid: &Path) {
    let mut before = None;
    loop {
        let now = asleep(pid);
        if now.is_some() && now == before {
            return;
        }
        before = now;
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

/// How often each thread of the child was switched, or `None` if one runs, a pipe is not empty or the child is not there.
fn asleep(pid: &Path) -> Option<Vec<String>> {
    let pid = std::fs::read_to_string(pid).ok()?;
    let process = Path::new("/proc").join(pid.strip_suffix('\n')?);
    let input = std::fs::File::open(process.join("fd/0")).ok()?;
    let output = std::fs::File::options()
        .write(true)
        .open(process.join("fd/1"))
        .ok()?;
    let mut switches = Vec::new();
    for thread in std::fs::read_dir(process.join("task")).ok()? {
        let status = std::fs::read_to_string(thread.ok()?.path().join("status")).ok()?;
        if !status.contains("\nState:\tS") {
            return None;
        }
        switches.extend(
            status
                .lines()
                .filter(|l| l.contains("ctxt_switches") || l.starts_with("Pid:"))
                .map(str::to_owned),
        );
    }
    let empty = |pipe: &std::fs::File| rustix::io::ioctl_fionread(pipe).is_ok_and(|n| n == 0);
    (empty(&input) && empty(&output)).then_some(switches)
}
