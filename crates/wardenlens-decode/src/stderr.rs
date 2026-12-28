//! The child's stderr: drained all the time so the child never waits for it, kept to 4 KiB, and a reason to end the child after 1 MiB.

use std::fmt::Write as _;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::io::{AsyncRead, AsyncReadExt as _};

/// What is kept for the log line: the first bytes, because the first message names the cause.
const KEPT_BYTES: usize = 4096;
/// After more than this the child is killed: a flood costs the service CPU time.
pub(crate) const MAX_STDERR_BYTES: usize = 1024 * 1024;

/// How the draining ended.
#[derive(Debug)]
pub(crate) enum Drained {
    /// The child closed it.
    Closed,
    /// More than [`MAX_STDERR_BYTES`] came.
    Flood,
    /// It cannot be read.
    Failed(io::Error),
}

/// The reading end, with what it has kept and counted so far.
pub(crate) struct Stderr<R> {
    pipe: R,
    kept: Vec<u8>,
    total: Arc<AtomicUsize>,
}

impl<R: AsFd> Stderr<R> {
    /// Tells later whether the child wrote something.
    pub(crate) fn listener(&self) -> io::Result<Listener> {
        Ok(Listener {
            pipe: self.pipe.as_fd().try_clone_to_owned()?,
            total: Arc::clone(&self.total),
            heard: 0,
        })
    }
}

/// Knows whether the child complained, also of what is still in the pipe.
///
/// ffmpeg writes its error before it writes a frame that shows the damaged picture. But stderr and stdout are two pipes, and the runtime may wake the
/// reader of stdout first. So whoever has read a frame asks the kernel how much waits in the other pipe: everything written before the frame is seen. Text
/// written after it may be seen too, which marks a frame too many and never one too few.
pub(crate) struct Listener {
    pipe: OwnedFd,
    total: Arc<AtomicUsize>,
    heard: usize,
}

impl Listener {
    /// True if text came since the last call. Must run in the task that drains, not beside it.
    pub(crate) fn heard_more(&mut self) -> bool {
        let Ok(waiting) = rustix::io::ioctl_fionread(&self.pipe) else {
            // Not known, so the frame cannot be trusted.
            return true;
        };
        let waiting = usize::try_from(waiting).unwrap_or(usize::MAX);
        let now = self.total.load(Ordering::Relaxed).saturating_add(waiting);
        std::mem::replace(&mut self.heard, now) != now
    }
}

impl<R: AsyncRead + Unpin> Stderr<R> {
    pub(crate) fn new(pipe: R) -> Self {
        Self {
            pipe,
            kept: Vec::new(),
            total: Arc::default(),
        }
    }

    /// Reads to the end or to the limit. May be dropped at any await and called again: nothing is lost.
    pub(crate) async fn drain(&mut self) -> Drained {
        let mut buffer = [0_u8; 8192];
        loop {
            let chunk = match self.pipe.read(&mut buffer).await {
                Ok(0) => return Drained::Closed,
                Ok(n) => buffer.get(..n).unwrap_or_default(),
                Err(e) => return Drained::Failed(e),
            };
            let room = KEPT_BYTES.saturating_sub(self.kept.len());
            self.kept.extend(chunk.iter().take(room));
            // It cannot overflow: the limit is far below.
            let before = self.total.fetch_add(chunk.len(), Ordering::Relaxed);
            if before.saturating_add(chunk.len()) > MAX_STDERR_BYTES {
                return Drained::Flood;
            }
        }
    }

    /// The bytes kept.
    pub(crate) fn kept(&self) -> &[u8] {
        &self.kept
    }

    /// The bytes kept, as one line that is safe to log.
    pub(crate) fn escaped(&self) -> String {
        escape(&self.kept)
    }
}

/// Printable ASCII passes, everything else becomes an escape (a pass-list: control, direction and look-alike characters are all outside it).
fn escape(bytes: &[u8]) -> String {
    let mut line = String::new();
    for c in String::from_utf8_lossy(bytes).trim_end().chars() {
        match c {
            '\\' => line.push_str("\\\\"),
            ' '..='~' => line.push(c),
            '\n' => line.push_str("\\n"),
            // Writing to a string cannot fail.
            _ => {
                let _ = write!(line, "\\u{{{:x}}}", u32::from(c));
            }
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use std::io::{PipeReader, Read as _, Write as _};
    use std::os::fd::BorrowedFd;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use tokio::io::ReadBuf;

    use super::*;

    /// A pipe that is read at once; the tests only read what is there.
    struct Pipe(PipeReader);

    impl AsFd for Pipe {
        fn as_fd(&self) -> BorrowedFd<'_> {
            self.0.as_fd()
        }
    }

    impl AsyncRead for Pipe {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buffer: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            let n = self.0.read(buffer.initialize_unfilled())?;
            buffer.advance(n);
            Poll::Ready(Ok(()))
        }
    }

    #[test]
    fn only_printable_ascii_passes() {
        let cases: [(&[u8], &str); 6] = [
            (b"", ""),
            (b"plain ~ text\n", "plain ~ text"),
            (b"a\nb\r\x1b[31m", "a\\nb\\u{d}\\u{1b}[31m"),
            (b"back\\slash", "back\\\\slash"),
            ("\u{202e}\u{7f}\u{e9}".as_bytes(), "\\u{202e}\\u{7f}\\u{e9}"),
            (b"\xff\0", "\\u{fffd}\\u{0}"),
        ];
        for (input, want) in cases {
            assert_eq!(escape(input), want);
        }
    }

    #[tokio::test]
    async fn it_keeps_the_first_4_kib_and_reads_on() {
        let text: Vec<u8> = (b'a'..=b'z').cycle().take(20_000).collect();
        let mut stderr = Stderr::new(text.as_slice());
        assert!(matches!(stderr.drain().await, Drained::Closed));
        assert_eq!(stderr.kept(), &text[..4096]);
        assert_eq!(stderr.total.load(Ordering::Relaxed), 20_000);
    }

    /// Without the bytes in the pipe the text before a frame would be missed whenever the runtime wakes the other reader first.
    #[tokio::test]
    async fn text_counts_once_whether_it_was_read_or_waits_in_the_pipe() {
        let (reader, mut writer) = std::io::pipe().unwrap();
        let mut stderr = Stderr::new(Pipe(reader));
        let mut listener = stderr.listener().unwrap();
        assert!(!listener.heard_more());
        writer.write_all(b"one").unwrap();
        assert!(listener.heard_more() && !listener.heard_more());
        drop(writer);
        // Now the same bytes are read.
        assert!(matches!(stderr.drain().await, Drained::Closed));
        assert_eq!(stderr.kept(), b"one");
        assert!(!listener.heard_more());
    }

    #[test]
    fn a_pipe_that_cannot_be_asked_counts_as_text() {
        let mut listener = Listener {
            // No pipe, so the kernel refuses the question.
            pipe: std::fs::File::open("/dev/null").unwrap().into(),
            total: Arc::default(),
            heard: 0,
        };
        assert!(listener.heard_more() && listener.heard_more());
    }

    #[tokio::test]
    async fn one_mib_is_allowed_and_one_byte_more_is_a_flood() {
        let text = vec![b'x'; 1_048_577];
        let mut exact = Stderr::new(&text[1..]);
        assert!(matches!(exact.drain().await, Drained::Closed));
        let mut over = Stderr::new(&text[..]);
        assert!(matches!(over.drain().await, Drained::Flood));
    }
}
