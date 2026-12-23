//! One connection: a bounded receive buffer, whole frames out of it, and requests into it.

use std::time::Duration;

use bytes::{Buf as _, BytesMut};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::time::timeout;
use wardenlens_core::events::Arrival;
use wardenlens_core::time::{Clock, DurationMs, MonoMs, MonotonicClock, UnixMs, WallClockError};
use zeroize::Zeroizing;

use crate::cipher::Session;
use crate::counters::{BaichuanCounters, add};
use crate::frame::{Frame, FrameParse, MsgId, parse_frame, parse_frame_final};
use crate::header::{Front, ReplyId, Stage, Tag, peek_front};
use crate::request::{Request, encode_request};
use crate::session_error::{SessionError, Step};

/// Most frames handled in one second; the rest are dropped and counted (ADR 0012 5.1). Before
/// the login is accepted a message 1 is never dropped (it may be the refusal), and after it a
/// dropped message 33 ends the session (it may be a stop).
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
    rate: Rate,
    next_number: u16,
}

/// Counts frames per one-second window.
struct Rate {
    window_start: MonoMs,
    window_frames: u32,
}

impl Rate {
    /// Charges one frame that arrived at `now`; `false` when it is over the limit.
    fn admit(&mut self, now: MonoMs) -> bool {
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
}

/// The id of the reply to the request of `message` sent under `tag`.
pub(crate) fn reply_id(message: MsgId, tag: Tag) -> ReplyId {
    (message.as_u32(), CHANNEL_BYTE, tag)
}

impl<S: AsyncRead + AsyncWrite + Unpin> Link<S> {
    pub(crate) fn new<W: Clock, M: MonotonicClock>(stream: S, clocks: &Clocks<W, M>) -> Self {
        let read_at = clocks.stamp();
        Self {
            stream,
            buf: BytesMut::new(),
            stage: Stage::PreLogin,
            read_at,
            rate: Rate {
                window_start: read_at.mono,
                window_frames: 0,
            },
            next_number: 0,
        }
    }

    /// The login was accepted: the larger body cap applies.
    pub(crate) fn logged_in(&mut self) {
        self.stage = Stage::PostLogin;
    }

    /// What the frame at the start of the buffer says in its first 20 bytes, whole or not.
    pub(crate) fn front(&self) -> Option<Front> {
        peek_front(&self.buf)
    }

    /// Takes the next whole frame out of the buffer and hands it to `read`. Reads nothing.
    ///
    /// # Errors
    /// A refused header, and [`SessionError::PushDropped`] for a push over the rate limit.
    pub(crate) fn take<R>(
        &mut self,
        counters: &mut BaichuanCounters,
        read: impl FnOnce(&Frame<'_>, Stamp, &mut BaichuanCounters) -> R,
    ) -> Result<Taken<R>, SessionError> {
        // The rate is charged only for a whole frame.
        let FrameParse::Frame { frame, consumed } = parse_frame(&self.buf, self.stage)? else {
            return Ok(Taken::NeedMore);
        };
        let admitted = self.rate.admit(self.read_at.mono);
        let taken = match (frame.msg_id(), self.stage) {
            (MsgId::Login, Stage::PreLogin) => Taken::Frame(read(&frame, self.read_at, counters)),
            _ if admitted => Taken::Frame(read(&frame, self.read_at, counters)),
            (id, stage) => {
                add(&mut counters.dropped_frames, 1);
                if (id, stage) == (MsgId::Push, Stage::PostLogin) {
                    return Err(SessionError::PushDropped);
                }
                Taken::Dropped
            }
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

    /// As [`Self::fill`], until `deadline`, then [`SessionError::Timeout`] of `step`.
    pub(crate) async fn fill_until<W: Clock, M: MonotonicClock>(
        &mut self,
        clocks: &Clocks<W, M>,
        deadline: MonoMs,
        step: Step,
    ) -> Result<(), SessionError> {
        // Checked here because `timeout` never fires while data is always ready.
        let left = deadline.saturating_duration_since(clocks.now());
        if left.as_millis() == 0 {
            return Err(SessionError::Timeout(step));
        }
        timeout(duration(left), self.fill(clocks))
            .await
            .map_err(|_| SessionError::Timeout(step))?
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

    /// Sends `request` and returns the tag its reply echoes.
    pub(crate) async fn send(
        &mut self,
        request: &Request,
        session: &Session,
        limit: DurationMs,
    ) -> Result<Tag, SessionError> {
        let (tag, bytes) = self.encode(request, session)?;
        self.write(&bytes, limit).await?;
        Ok(tag)
    }

    /// The bytes of `request` under a fresh message number, and the tag its reply echoes (note
    /// 3.3). The bytes are wiped: a login carries the digests under a public key.
    pub(crate) fn encode(
        &mut self,
        request: &Request,
        session: &Session,
    ) -> Result<(Tag, Zeroizing<Vec<u8>>), SessionError> {
        // Byte 13 is 0 and bytes 14 and 15 count (note 3.3, Q1: open).
        let tag = Tag::from_parts(0, self.next_number);
        self.next_number = self.next_number.wrapping_add(1);
        let bytes = Zeroizing::new(encode_request(request, CHANNEL_BYTE, tag, session)?);
        Ok((tag, bytes))
    }

    /// Writes an encoded request.
    pub(crate) async fn write(
        &mut self,
        bytes: &[u8],
        limit: DurationMs,
    ) -> Result<(), SessionError> {
        let write = async {
            self.stream.write_all(bytes).await?;
            self.stream.flush().await
        };
        timeout(duration(limit), write)
            .await
            .map_err(|_| SessionError::Timeout(Step::Write))?
            .map_err(|e| SessionError::Io(e.kind()))
    }

    /// Ends the stream; the socket closes when the link is dropped.
    pub(crate) async fn shutdown(&mut self, limit: DurationMs) {
        // The connection is being given up: whether the peer saw the end changes nothing.
        let _ = timeout(duration(limit), self.stream.shutdown()).await;
    }
}
