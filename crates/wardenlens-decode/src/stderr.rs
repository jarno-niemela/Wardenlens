//! The child's stderr: drained all the time so the child never waits for it, kept to 4 KiB, and a reason to end the child after 1 MiB.

use std::fmt::Write as _;
use std::io;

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
    total: usize,
}

impl<R: AsyncRead + Unpin> Stderr<R> {
    pub(crate) const fn new(pipe: R) -> Self {
        Self {
            pipe,
            kept: Vec::new(),
            total: 0,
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
            self.total = self.total.saturating_add(chunk.len());
            if self.total > MAX_STDERR_BYTES {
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
    use super::*;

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
        assert_eq!(stderr.total, 20_000);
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
