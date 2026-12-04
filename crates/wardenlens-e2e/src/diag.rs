//! What is known about the Chrome process for failure messages: its exit status and the tail of its
//! stderr. Stderr is drained continuously through a bounded line reader (ADR 0011 section 2): a line
//! without a newline cannot grow a buffer, only the last [`STDERR_KEEP`] lines are kept.

use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Read};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::watch;

use crate::error::escape_controls;

/// The longest stderr line kept; the excess up to the next newline is skipped.
pub(crate) const STDERR_LINE_CAP: usize = 4096;
/// How many stderr lines are kept for a failure message.
pub(crate) const STDERR_KEEP: usize = 50;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A value that threads wait on: **the mutex and the condition variable that goes with it, in one
/// value.** A `Condvar` must only ever be used with one mutex (std documents that mixing may panic), and
/// a wake-up signalled on the wrong variable is lost; holding the pair together makes both mistakes
/// impossible to write, not merely tested for.
#[derive(Debug)]
struct Signal<T> {
    value: Mutex<T>,
    changed: Condvar,
}

impl<T: Clone> Signal<T> {
    fn new(value: T) -> Self {
        Self {
            value: Mutex::new(value),
            changed: Condvar::new(),
        }
    }

    /// Replaces the value and wakes every waiter.
    fn set(&self, value: T) {
        *lock(&self.value) = value;
        self.changed.notify_all();
    }

    fn get(&self) -> T {
        lock(&self.value).clone()
    }

    /// Blocks the calling (non-async) thread while `waiting(value)` holds, at most `grace`; returns the
    /// value then.
    fn wait_while(&self, grace: Duration, waiting: impl FnMut(&mut T) -> bool) -> T {
        let guard = lock(&self.value);
        let (guard, _timeout) = self
            .changed
            .wait_timeout_while(guard, grace, waiting)
            .unwrap_or_else(PoisonError::into_inner);
        guard.clone()
    }
}

/// Exit status and stderr tail of one Chrome process, shared by the threads that learn them.
#[derive(Debug)]
pub(crate) struct Diagnostics {
    tail: Mutex<VecDeque<String>>,
    exit: Signal<Option<String>>,
    stderr_done: Signal<bool>,
    exit_watch: watch::Sender<bool>,
    /// How often `settle` ran: lets a test prove that a failure path waited for the status and the tail.
    #[cfg(test)]
    pub(crate) settle_calls: std::sync::atomic::AtomicUsize,
}

impl Diagnostics {
    pub(crate) fn new() -> Self {
        Self {
            tail: Mutex::new(VecDeque::new()),
            exit: Signal::new(None),
            stderr_done: Signal::new(false),
            exit_watch: watch::channel(false).0,
            #[cfg(test)]
            settle_calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Records one stderr line, dropping the oldest beyond [`STDERR_KEEP`].
    pub(crate) fn push_line(&self, line: &str) {
        let line = escape_controls(line);
        let mut tail = lock(&self.tail);
        if tail.len() >= STDERR_KEEP {
            tail.pop_front();
        }
        tail.push_back(line);
    }

    /// Records the exit status (the text of `ExitStatus`) and wakes everyone waiting for it.
    pub(crate) fn set_exit(&self, status: String) {
        self.exit.set(Some(status));
        self.exit_watch.send_replace(true);
    }

    /// The exit status, once known.
    pub(crate) fn exit_status(&self) -> Option<String> {
        self.exit.get()
    }

    /// A receiver that turns `true` when the exit status is recorded (for async waiters).
    pub(crate) fn exit_watch(&self) -> watch::Receiver<bool> {
        self.exit_watch.subscribe()
    }

    /// Blocks the calling (non-async) thread for the exit status, at most `grace`.
    pub(crate) fn wait_exit(&self, grace: Duration) -> Option<String> {
        self.exit.wait_while(grace, |e| e.is_none())
    }

    /// Records that the stderr pipe reached its end: every line Chrome wrote is in the tail.
    pub(crate) fn set_stderr_done(&self) {
        self.stderr_done.set(true);
    }

    /// Blocks the calling (non-async) thread until the stderr drain has ended, at most `grace`.
    pub(crate) fn wait_stderr_done(&self, grace: Duration) -> bool {
        self.stderr_done.wait_while(grace, |done| !*done)
    }

    /// Waits (at most `grace` each) for the exit status and for the end of stderr, so that a failure
    /// message built afterwards names the status and holds the whole tail.
    pub(crate) fn settle(&self, grace: Duration) {
        #[cfg(test)]
        self.settle_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.wait_exit(grace);
        self.wait_stderr_done(grace);
    }

    /// The exit status and the stderr tail, as one message tail (ERR-6: never an unexplained "closed").
    pub(crate) fn describe(&self) -> String {
        let status = self.exit_status().map_or_else(
            || "Chrome's exit status is not known".to_owned(),
            |s| format!("Chrome exited ({s})"),
        );
        let tail = lock(&self.tail);
        if tail.is_empty() {
            format!("{status}; stderr was empty")
        } else {
            let lines = tail
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join("\n");
            format!("{status}; stderr tail ({} lines):\n{lines}", tail.len())
        }
    }
}

/// Reads one line of at most `cap` bytes: the excess up to the next newline is skipped, never buffered.
/// Returns `None` at end of input; a final line without a newline is returned as it is.
pub(crate) fn read_bounded_line<R: BufRead>(r: &mut R, cap: usize) -> io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    let mut saw_any = false;
    loop {
        let buf = r.fill_buf()?;
        if buf.is_empty() {
            return Ok(saw_any.then_some(line));
        }
        saw_any = true;
        let (chunk, found_newline) = match buf.iter().position(|b| *b == b'\n') {
            Some(i) => (buf.get(..i).unwrap_or_default(), true),
            None => (buf, false),
        };
        let room = cap.saturating_sub(line.len());
        line.extend_from_slice(chunk.get(..chunk.len().min(room)).unwrap_or_default());
        let consumed = chunk.len().saturating_add(usize::from(found_newline));
        r.consume(consumed);
        if found_newline {
            return Ok(Some(line));
        }
    }
}

/// Drains `stderr` to its end into `diag`; returns when the pipe closes.
pub(crate) fn drain_stderr<R: Read>(stderr: R, diag: &Diagnostics) {
    let mut reader = BufReader::new(stderr);
    // A read error ends the drain: the pipe is gone, so there is nothing more to learn from it.
    while let Ok(Some(line)) = read_bounded_line(&mut reader, STDERR_LINE_CAP) {
        diag.push_line(&String::from_utf8_lossy(&line));
    }
    diag.set_stderr_done();
}

#[cfg(test)]
#[path = "diag_tests.rs"]
mod tests;
