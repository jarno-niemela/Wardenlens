//! A minimal CDP client over `--remote-debugging-pipe` (ADR 0011 section 2).
//!
//! Frames are JSON objects each terminated by a NUL byte. One reader thread cuts frames (cap 64 MiB),
//! parses them and forwards them through a **bounded** channel to a dispatcher task in the test's tokio
//! runtime; one writer thread owns the write end so a blocking `write_all` on a pipe Chrome stopped
//! reading never stalls the runtime. Requests carry increasing ids and are matched with oneshots; events
//! go to per-method subscribers over bounded channels. A pipe that ends, a child that exits, a frame that
//! is too long or not JSON, or a backlog fails every pending command with the cause (ERR-6).

use std::collections::HashMap;
use std::fmt;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use crate::diag::Diagnostics;
use crate::error::Error;

/// The longest frame accepted from Chrome. A longer one is an error that kills the browser.
pub(crate) const MAX_FRAME: usize = 64 * 1024 * 1024;
/// Messages waiting between the reader thread and the dispatcher, and events waiting per subscriber.
///
/// Memory bound (ADR 0011 section 2): a frame is at most [`MAX_FRAME`] bytes and is parsed into a
/// `serde_json::Value`, which can be several times larger, so in the worst case the channel could hold
/// `EVENT_CAPACITY` such values. This is accepted, not budgeted: the peer is a Chrome the harness started
/// itself, frames are a few kilobytes except for screenshots (a few megabytes), and the dispatcher drains
/// the channel as fast as it arrives; a backlog fails the test with `CDP event backlog` rather than
/// growing without limit.
pub(crate) const EVENT_CAPACITY: usize = 1024;
/// Frames waiting for the writer thread.
pub(crate) const WRITE_CAPACITY: usize = 256;
/// The hang guard of one command.
pub(crate) const COMMAND_TIMEOUT: Duration = Duration::from_secs(20);
/// How long the reader waits for the waiter thread's exit status after the pipe ended.
pub(crate) const EXIT_GRACE: Duration = Duration::from_secs(2);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Why a frame could not be read.
#[derive(Debug)]
pub(crate) enum FrameError {
    /// More than the cap before a NUL.
    TooLong,
    /// The input ended in the middle of a frame.
    Truncated,
    /// The OS error.
    Io(io::Error),
}

/// Reads one NUL-terminated frame of at most `cap` bytes (the NUL not counted). `None` at a clean end of
/// input between frames.
pub(crate) fn read_frame<R: BufRead>(r: &mut R, cap: usize) -> Result<Option<Vec<u8>>, FrameError> {
    let mut frame = Vec::new();
    loop {
        let buf = r.fill_buf().map_err(FrameError::Io)?;
        if buf.is_empty() {
            return if frame.is_empty() {
                Ok(None)
            } else {
                Err(FrameError::Truncated)
            };
        }
        let (chunk, terminated) = match buf.iter().position(|b| *b == 0) {
            Some(i) => (buf.get(..i).unwrap_or_default(), true),
            None => (buf, false),
        };
        if frame.len().saturating_add(chunk.len()) > cap {
            return Err(FrameError::TooLong);
        }
        frame.extend_from_slice(chunk);
        let consumed = chunk.len().saturating_add(usize::from(terminated));
        r.consume(consumed);
        if terminated {
            return Ok(Some(frame));
        }
    }
}

/// The bytes of one command frame, NUL included.
pub(crate) fn encode_command(
    id: u64,
    method: &str,
    params: &Value,
    session: Option<&str>,
) -> Vec<u8> {
    let mut msg = json!({ "id": id, "method": method, "params": params });
    if let (Some(s), Some(obj)) = (session, msg.as_object_mut()) {
        obj.insert("sessionId".to_owned(), Value::String(s.to_owned()));
    }
    let mut bytes = msg.to_string().into_bytes();
    bytes.push(0);
    bytes
}

/// Why the connection ended.
#[derive(Debug)]
pub(crate) enum Cause {
    /// The read side reached end of input.
    Eof,
    /// The child exited (reported by the waiter thread).
    Exited,
    /// Reading from Chrome failed.
    ReadFailed(String),
    /// Writing a command failed.
    WriteFailed(String),
    /// A frame longer than the cap.
    FrameTooLong(usize),
    /// A frame that is not a JSON message of a known shape.
    BadFrame(String),
    /// More messages were waiting than a bounded channel holds.
    EventBacklog(usize),
    /// The harness closed the connection itself.
    Teardown,
}

impl fmt::Display for Cause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Eof => f.write_str("the pipe from Chrome ended"),
            Self::Exited => f.write_str("Chrome exited"),
            Self::ReadFailed(e) => write!(f, "reading from Chrome failed: {e}"),
            Self::WriteFailed(e) => write!(f, "writing to Chrome failed: {e}"),
            Self::FrameTooLong(cap) => {
                write!(
                    f,
                    "a CDP frame was longer than {cap} bytes; Chrome was killed"
                )
            }
            Self::BadFrame(why) => write!(
                f,
                "a CDP frame was not a valid message ({why}); Chrome was killed"
            ),
            Self::EventBacklog(cap) => {
                write!(
                    f,
                    "CDP event backlog: more than {cap} messages waiting; Chrome was killed"
                )
            }
            Self::Teardown => f.write_str("the harness closed the connection"),
        }
    }
}

/// A CDP event.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// The method, for example `Page.loadEventFired`.
    pub method: String,
    /// The flat session it belongs to; `None` for browser-level events.
    pub session_id: Option<String>,
    /// The parameters (`null` when absent).
    pub params: Value,
}

/// Sizes and guards; the defaults are the ADR's, tests shrink them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Config {
    pub(crate) max_frame: usize,
    pub(crate) event_capacity: usize,
    pub(crate) write_capacity: usize,
    pub(crate) command_timeout: Duration,
    pub(crate) exit_grace: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            max_frame: MAX_FRAME,
            event_capacity: EVENT_CAPACITY,
            write_capacity: WRITE_CAPACITY,
            command_timeout: COMMAND_TIMEOUT,
            exit_grace: EXIT_GRACE,
        }
    }
}

type Reply = Result<Value, Error>;

/// A callback run on the dispatcher task for every event of one method; see [`Cdp::on_event`].
type Handler = Arc<dyn Fn(&Event) + Send + Sync>;

#[derive(Default)]
struct State {
    /// `Some(text)` once the connection has ended: the first cause wins.
    closed: Option<String>,
    pending: HashMap<u64, (String, oneshot::Sender<Reply>)>,
    subscribers: HashMap<String, Vec<mpsc::Sender<Event>>>,
    /// Dropped with the connection: a handler holds a [`Cdp`] clone, so keeping it would be a cycle.
    handlers: HashMap<String, Vec<Handler>>,
}

struct Inner {
    state: Mutex<State>,
    next_id: AtomicU64,
    write_tx: Mutex<Option<SyncSender<Vec<u8>>>>,
    diag: Arc<Diagnostics>,
    config: Config,
    on_fatal: Box<dyn Fn() + Send + Sync>,
}

impl Inner {
    fn new(
        write_tx: SyncSender<Vec<u8>>,
        diag: Arc<Diagnostics>,
        config: Config,
        on_fatal: Box<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self {
            state: Mutex::new(State::default()),
            next_id: AtomicU64::new(1),
            write_tx: Mutex::new(Some(write_tx)),
            diag,
            config,
            on_fatal,
        }
    }

    /// Ends the connection: every pending command fails with the cause, every subscriber stream ends,
    /// the writer is released. The first cause wins; later ones are ignored.
    fn close(&self, cause: &Cause) {
        let text = format!("{cause}; {}", self.diag.describe());
        let (pending, _subscribers, _handlers) = {
            let mut st = lock(&self.state);
            if st.closed.is_some() {
                return;
            }
            st.closed = Some(text.clone());
            (
                std::mem::take(&mut st.pending),
                std::mem::take(&mut st.subscribers),
                std::mem::take(&mut st.handlers),
            )
        };
        for (_id, (_method, tx)) in pending {
            // A command that already timed out dropped its receiver; there is nobody to tell.
            let _gone = tx.send(Err(Error::Closed(text.clone())));
        }
        lock(&self.write_tx).take();
    }

    /// `close` for causes that also kill the browser.
    fn close_fatal(&self, cause: &Cause) {
        self.close(cause);
        (self.on_fatal)();
    }

    fn dispatch(&self, message: &Value) {
        let object = message.as_object();
        let id = object.and_then(|o| o.get("id")).and_then(Value::as_u64);
        if let Some(id) = id {
            let entry = lock(&self.state).pending.remove(&id);
            if let Some((method, tx)) = entry {
                let reply = match message.get("error") {
                    Some(err) => Err(Error::Remote {
                        method,
                        code: err.get("code").and_then(Value::as_i64).unwrap_or(0),
                        message: crate::error::escape_controls(
                            err.get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("no message"),
                        ),
                    }),
                    None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
                };
                // A timed-out command dropped its receiver; a late answer is ignored.
                let _gone = tx.send(reply);
            }
            return;
        }
        let Some(method) = object.and_then(|o| o.get("method")).and_then(Value::as_str) else {
            self.close_fatal(&Cause::BadFrame("neither an id nor a method".to_owned()));
            return;
        };
        let event = Event {
            method: method.to_owned(),
            session_id: message
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::to_owned),
            params: message.get("params").cloned().unwrap_or(Value::Null),
        };
        let mut backlog = false;
        let handlers = {
            let mut st = lock(&self.state);
            if let Some(subs) = st.subscribers.get_mut(method) {
                subs.retain(|tx| match tx.try_send(event.clone()) {
                    Ok(()) => true,
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        backlog = true;
                        true
                    }
                    // The subscriber went away: forget it.
                    Err(mpsc::error::TrySendError::Closed(_)) => false,
                });
            }
            st.handlers.get(method).cloned().unwrap_or_default()
        };
        // Outside the lock: a handler may register another one or send a command.
        for handler in &handlers {
            handler(&event);
        }
        if backlog {
            self.close_fatal(&Cause::EventBacklog(self.config.event_capacity));
        }
    }
}

enum Msg {
    Message(Value),
    Closed(Cause),
}

/// The reader thread's body: cut frames, parse, forward through `tx`. Ends on end of input, a bad frame
/// or a full channel. A terminal cause is queued behind the messages already read, so answers that
/// arrived before the end are still delivered.
fn reader_loop<R: Read>(reader: R, tx: &mpsc::Sender<Msg>, inner: &Inner) {
    let mut reader = BufReader::new(reader);
    let cause = loop {
        match read_frame(&mut reader, inner.config.max_frame) {
            Ok(None) => {
                // Child exit is an EOF equivalent: give the waiter and the stderr drain a moment so the
                // message names the status and holds the tail.
                inner.diag.settle(inner.config.exit_grace);
                break Cause::Eof;
            }
            Ok(Some(frame)) => match serde_json::from_slice::<Value>(&frame) {
                Ok(value) => match tx.try_send(Msg::Message(value)) {
                    Ok(()) => {}
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        inner.close_fatal(&Cause::EventBacklog(inner.config.event_capacity));
                        return;
                    }
                    // The dispatcher is gone: the client was dropped.
                    Err(mpsc::error::TrySendError::Closed(_)) => return,
                },
                Err(e) => {
                    inner.close_fatal(&Cause::BadFrame(crate::error::escape_controls(
                        &e.to_string(),
                    )));
                    return;
                }
            },
            Err(FrameError::TooLong) => {
                inner.close_fatal(&Cause::FrameTooLong(inner.config.max_frame));
                return;
            }
            Err(FrameError::Truncated) => {
                inner.diag.settle(inner.config.exit_grace);
                break Cause::Eof;
            }
            Err(FrameError::Io(e)) => {
                inner.diag.settle(inner.config.exit_grace);
                break Cause::ReadFailed(e.to_string());
            }
        }
    };
    if tx.blocking_send(Msg::Closed(cause)).is_err() {
        // The dispatcher is gone; nobody is left to fail.
    }
}

/// The threads of a started client, to be joined (bounded) by the teardown.
#[derive(Debug)]
pub(crate) struct ClientThreads {
    pub(crate) reader: JoinHandle<()>,
    pub(crate) writer: JoinHandle<()>,
}

/// A connection to Chrome. Cheap to clone.
#[derive(Clone)]
pub struct Cdp {
    inner: Arc<Inner>,
}

impl fmt::Debug for Cdp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cdp").finish_non_exhaustive()
    }
}

impl Cdp {
    /// Starts the reader thread, the writer thread and the dispatcher task. `on_fatal` is called (once per
    /// fatal cause) when a frame error or a backlog means the browser must be killed.
    ///
    /// # Errors
    ///
    /// [`Error::Protocol`] when called outside a tokio runtime; [`Error::Thread`] (naming the thread and
    /// the OS error) when a reader or writer thread cannot be started.
    pub(crate) fn start<R, W>(
        reader: R,
        writer: W,
        diag: Arc<Diagnostics>,
        config: Config,
        on_fatal: Box<dyn Fn() + Send + Sync>,
    ) -> Result<(Self, ClientThreads), Error>
    where
        R: Read + Send + 'static,
        W: Write + Send + 'static,
    {
        let runtime = tokio::runtime::Handle::try_current()
            .map_err(|e| Error::Protocol(format!("the CDP client needs a tokio runtime: {e}")))?;
        let (write_tx, write_rx) = sync_channel::<Vec<u8>>(config.write_capacity);
        let inner = Arc::new(Inner::new(write_tx, diag, config, on_fatal));
        let (tx, mut rx) = mpsc::channel::<Msg>(config.event_capacity);

        let dispatcher = Arc::downgrade(&inner);
        runtime.spawn(async move {
            while let Some(msg) = rx.recv().await {
                let Some(inner) = dispatcher.upgrade() else {
                    return;
                };
                match msg {
                    Msg::Message(value) => inner.dispatch(&value),
                    Msg::Closed(cause) => inner.close(&cause),
                }
            }
        });

        let reader_inner = inner.clone();
        let reader = std::thread::Builder::new()
            .name("cdp-reader".to_owned())
            .spawn(move || reader_loop(reader, &tx, &reader_inner))
            .map_err(|source| Error::Thread {
                name: "cdp-reader",
                source,
            })?;

        let writer_inner = inner.clone();
        let writer = std::thread::Builder::new()
            .name("cdp-writer".to_owned())
            .spawn(move || {
                let mut writer = writer;
                // Ends when every sender is gone (close, teardown) or a write fails.
                while let Ok(frame) = write_rx.recv() {
                    if let Err(e) = writer.write_all(&frame).and_then(|()| writer.flush()) {
                        // A broken pipe usually means Chrome died: let the waiter and the stderr drain
                        // report, so the message names the status and holds the tail.
                        writer_inner.diag.settle(writer_inner.config.exit_grace);
                        writer_inner.close(&Cause::WriteFailed(e.to_string()));
                        return;
                    }
                }
            })
            .map_err(|source| Error::Thread {
                name: "cdp-writer",
                source,
            })?;

        Ok((Self { inner }, ClientThreads { reader, writer }))
    }

    /// Ends the connection because the child exited (called by the waiter thread after it recorded the
    /// status in the diagnostics).
    pub(crate) fn child_exited(&self) {
        self.inner.close(&Cause::Exited);
    }

    /// Ends the connection on purpose and releases the writer thread (teardown step 3).
    pub(crate) fn shutdown(&self) {
        self.inner.close(&Cause::Teardown);
    }

    /// The text of the cause that ended the connection, if it has ended.
    pub(crate) fn closed_cause(&self) -> Option<String> {
        lock(&self.inner.state).closed.clone()
    }

    /// Subscribes to events of `method` (from every session). Subscribe before the command that causes the
    /// event. A subscriber that stops reading fails the connection with `CDP event backlog` once its
    /// channel is full.
    #[must_use]
    pub fn subscribe(&self, method: &str) -> mpsc::Receiver<Event> {
        let (tx, rx) = mpsc::channel(self.inner.config.event_capacity);
        let mut st = lock(&self.inner.state);
        if st.closed.is_none() {
            st.subscribers
                .entry(method.to_owned())
                .or_default()
                .push(tx);
        }
        rx
    }

    /// Registers `handler` to run for every event of `method` (from every session), **on the dispatcher
    /// task, in arrival order, before any later message is looked at**. This is the dispatcher side of
    /// ADR 0011 section 3 item 7: a handler must not block, and must not await; it records what it
    /// needs and `tokio::spawn`s whatever has to be sent. A consumer that reads a [`Cdp::subscribe`]
    /// receiver sequentially in the test's own task would deadlock on a command whose answer depends on
    /// the event (a popup that is paused until the harness resumes it holds `Input.dispatchMouseEvent`
    /// open). Because handlers run inline, once the answer of a command has been delivered every event
    /// Chrome sent before it has been handled: the end-of-test check relies on that.
    ///
    /// Register before the command that causes the event. Handlers are dropped when the connection
    /// ends; one registered afterwards is dropped at once.
    pub(crate) fn on_event(&self, method: &str, handler: impl Fn(&Event) + Send + Sync + 'static) {
        let mut st = lock(&self.inner.state);
        if st.closed.is_none() {
            st.handlers
                .entry(method.to_owned())
                .or_default()
                .push(Arc::new(handler));
        }
    }

    /// Sends a command on the browser connection (`session` `None`) or a flat session and waits for the
    /// answer under the command hang guard.
    ///
    /// # Errors
    ///
    /// [`Error::Closed`] when the connection has ended (with the cause, the exit status and the stderr tail);
    /// [`Error::Remote`] for a protocol error answer; [`Error::CommandTimeout`]; [`Error::WriteBacklog`].
    pub async fn send(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Value, Error> {
        self.send_with_timeout(session, method, params, self.inner.config.command_timeout)
            .await
    }

    /// [`Cdp::send`] with a hang guard of `timeout` instead of the configured one.
    ///
    /// # Errors
    ///
    /// See [`Cdp::send`].
    pub(crate) async fn send_with_timeout(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, Error> {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let frame = encode_command(id, method, &params, session);
        let (tx, rx) = oneshot::channel();
        {
            let mut st = lock(&self.inner.state);
            if let Some(text) = &st.closed {
                return Err(Error::Closed(text.clone()));
            }
            st.pending.insert(id, (method.to_owned(), tx));
        }
        let queued = match lock(&self.inner.write_tx).as_ref() {
            Some(w) => w.try_send(frame).map_err(|e| match e {
                TrySendError::Full(_) => Some(Error::WriteBacklog {
                    capacity: self.inner.config.write_capacity,
                }),
                TrySendError::Disconnected(_) => None,
            }),
            None => Err(None),
        };
        if let Err(full) = queued {
            lock(&self.inner.state).pending.remove(&id);
            return Err(full.unwrap_or_else(|| {
                Error::Closed(
                    self.closed_cause()
                        .unwrap_or_else(|| "the writer thread has ended".to_owned()),
                )
            }));
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(_dropped)) => Err(Error::Closed(
                self.closed_cause()
                    .unwrap_or_else(|| "the command was dropped".to_owned()),
            )),
            Err(_elapsed) => {
                lock(&self.inner.state).pending.remove(&id);
                Err(Error::CommandTimeout {
                    method: method.to_owned(),
                    secs: timeout.as_secs(),
                })
            }
        }
    }
}

#[cfg(test)]
#[path = "cdp_tests.rs"]
mod tests;
