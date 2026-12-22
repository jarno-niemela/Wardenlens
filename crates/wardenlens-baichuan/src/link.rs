//! One connection: a bounded receive buffer, whole frames out of it, and requests into it.

use std::time::Duration;

use bytes::{Buf as _, BytesMut};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::time::timeout;
use wardenlens_core::events::Arrival;
use wardenlens_core::time::{Clock, DurationMs, MonoMs, MonotonicClock, UnixMs, WallClockError};
use zeroize::Zeroizing;

use crate::cipher::Session;
use crate::frame::{Frame, FrameParse, parse_frame, parse_frame_final};
use crate::header::{HeaderError, Stage, Tag};
use crate::request::{Request, encode_request};
use crate::session_error::{SessionError, Step};
use crate::source::BaichuanCounters;

/// Most frames handled in one second; the rest are dropped and counted (ADR 0012 5.1).
pub const MAX_FRAMES_PER_SECOND: u32 = 64;
const RATE_WINDOW_MS: u64 = 1_000;
/// Longest a write may block on a camera that does not read (our choice: the 10 s that
/// ADR 0012 5.1 gives an operation reply).
pub const WRITE_TIMEOUT: DurationMs = DurationMs::from_secs(10);
/// Bytes read at a time. The buffer never holds more than one incomplete frame plus this.
const READ_CHUNK: usize = 4_096;
/// The channel byte of every request (note 3.3, Q3: open; one of the two layouts in use).
const CHANNEL_BYTE: u8 = 0;

pub(crate) fn duration(d: DurationMs) -> Duration {
    Duration::from_millis(d.as_millis())
}

/// The two injected clocks. The wall clock only stamps; every deadline is monotonic.
pub(crate) struct Clocks<W, M> {
    pub(crate) wall: W,
    pub(crate) mono: M,
}

impl<W: Clock, M: MonotonicClock> Clocks<W, M> {
    pub(crate) fn now(&self) -> MonoMs {
        self.mono.now()
    }

    fn stamp(&self) -> Stamp {
        Stamp {
            wall: UnixMs::try_from(self.wall.now()).ok(),
            mono: self.mono.now(),
        }
    }

    /// The wall time clamped into 2000 to 2099, for `Connected` and `Lost`: a state change is
    /// never lost to a wrong clock.
    pub(crate) fn clamped(&self) -> Arrival {
        let wall = match UnixMs::try_from(self.wall.now()) {
            Ok(w) => w,
            Err(WallClockError::TooLate(_)) => UnixMs::MAX,
            Err(_) => UnixMs::MIN,
        };
        Arrival {
            wall,
            mono: self.mono.now(),
        }
    }
}

/// When a read finished; `wall` is `None` outside 2000 to 2099.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Stamp {
    pub(crate) wall: Option<UnixMs>,
    pub(crate) mono: MonoMs,
}

/// What [`Link::take`] found in the buffer.
pub(crate) enum Taken<R> {
    /// No whole frame: read more.
    NeedMore,
    /// A whole frame over [`MAX_FRAMES_PER_SECOND`], dropped unread.
    Dropped,
    /// The value `read` made of a frame.
    Frame(R),
}

pub(crate) struct Link<S> {
    stream: S,
    buf: BytesMut,
    stage: Stage,
    /// When the bytes now in the buffer arrived.
    pub(crate) read_at: Stamp,
    window_start: MonoMs,
    window_frames: u32,
    next_number: u16,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Link<S> {
    pub(crate) fn new<W: Clock, M: MonotonicClock>(stream: S, clocks: &Clocks<W, M>) -> Self {
        let read_at = clocks.stamp();
        Self {
            stream,
            buf: BytesMut::new(),
            stage: Stage::PreLogin,
            read_at,
            window_start: read_at.mono,
            window_frames: 0,
            next_number: 0,
        }
    }

    /// The login was accepted: the larger body cap applies.
    pub(crate) fn logged_in(&mut self) {
        self.stage = Stage::PostLogin;
    }

    fn within_rate(&mut self) -> bool {
        let now = self.read_at.mono;
        if now.saturating_duration_since(self.window_start).as_millis() >= RATE_WINDOW_MS {
            self.window_start = now;
            self.window_frames = 0;
        }
        if self.window_frames >= MAX_FRAMES_PER_SECOND {
            return false;
        }
        self.window_frames = self.window_frames.saturating_add(1);
        true
    }

    /// Takes the next whole frame out of the buffer and hands it to `read`. Reads nothing.
    pub(crate) fn take<R>(
        &mut self,
        counters: &mut BaichuanCounters,
        read: impl FnOnce(&Frame<'_>, Stamp, &mut BaichuanCounters) -> R,
    ) -> Result<Taken<R>, HeaderError> {
        // The rate is charged only for a whole frame.
        if let FrameParse::NeedMore { .. } = parse_frame(&self.buf, self.stage)? {
            return Ok(Taken::NeedMore);
        }
        let admitted = self.within_rate();
        let FrameParse::Frame { frame, consumed } = parse_frame(&self.buf, self.stage)? else {
            return Ok(Taken::NeedMore);
        };
        let taken = if admitted {
            Taken::Frame(read(&frame, self.read_at, counters))
        } else {
            counters.dropped_frames = counters.dropped_frames.saturating_add(1);
            Taken::Dropped
        };
        self.buf.advance(consumed);
        Ok(taken)
    }

    /// Reads once, waiting for at least one byte. Call it only when [`Self::take`] found no
    /// whole frame, which is what bounds the buffer. Dropping the future loses no byte.
    pub(crate) async fn fill<W: Clock, M: MonotonicClock>(
        &mut self,
        clocks: &Clocks<W, M>,
    ) -> Result<(), SessionError> {
        let mut chunk = [0_u8; READ_CHUNK];
        let n = self
            .stream
            .read(&mut chunk)
            .await
            .map_err(|e| SessionError::Io(e.kind()))?;
        self.read_at = clocks.stamp();
        let got = chunk.get(..n).unwrap_or_default();
        if got.is_empty() {
            return Err(self.ended());
        }
        self.buf.extend_from_slice(got);
        Ok(())
    }

    /// The stream ended: a clean close only when no frame was in progress.
    fn ended(&self) -> SessionError {
        if self.buf.is_empty() {
            return SessionError::PeerClosed;
        }
        match parse_frame_final(&self.buf, self.stage) {
            Err(e) => SessionError::Header(e),
            Ok(_) => SessionError::PeerClosed,
        }
    }

    /// Sends `request` under a fresh message number and returns the tag its reply echoes (note
    /// 3.3). The request bytes are wiped: a login carries the digests under a public key.
    pub(crate) async fn send(
        &mut self,
        request: &Request,
        session: &Session,
        limit: DurationMs,
    ) -> Result<Tag, SessionError> {
        // Byte 13 is 0 and bytes 14 and 15 count (note 3.3, Q1: open).
        let tag = Tag::from_parts(0, self.next_number);
        self.next_number = self.next_number.wrapping_add(1);
        let bytes = Zeroizing::new(encode_request(request, CHANNEL_BYTE, tag, session)?);
        let write = async {
            self.stream.write_all(&bytes).await?;
            self.stream.flush().await
        };
        timeout(duration(limit), write)
            .await
            .map_err(|_| SessionError::Timeout(Step::Write))?
            .map_err(|e| SessionError::Io(e.kind()))?;
        Ok(tag)
    }

    /// Whether `frame` echoes the message id, channel byte and number of a request (note 3.3).
    pub(crate) fn answers(frame: &Frame<'_>, message: crate::MsgId, tag: Tag) -> bool {
        frame.msg_id() == message && frame.header.channel == CHANNEL_BYTE && frame.header.tag == tag
    }

    /// Ends the stream; the socket closes when the link is dropped.
    pub(crate) async fn shutdown(&mut self, limit: DurationMs) {
        // The connection is being given up: whether the peer saw the end changes nothing.
        let _ = timeout(duration(limit), self.stream.shutdown()).await;
    }
}
