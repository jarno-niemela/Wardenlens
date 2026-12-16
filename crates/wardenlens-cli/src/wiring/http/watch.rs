//! Which of the bytes HTTP/2 writes are response body (#704).
//!
//! hyper polls a response body into h2's send buffer (up to `max_send_buf_size`, 400 KiB) and
//! drops it at its end, long before the last byte has left the socket. "A stream is open until
//! its body is polled to the end" therefore lets the h2 idle bound close a connection that is
//! still sending the tail of a download to a slow reader. Neither hyper nor h2 says when a
//! stream's last `DATA` frame has gone out, so the connection's own output is watched instead:
//! [`Watched`] sits between hyper and the stream, follows the frame boundaries of what h2
//! writes, and reports every write that carried `DATA` payload to the activity tracker
//! ([`super::track::ActivityTx`]), which restarts the idle clock.
//!
//! Only `DATA` counts. A `PING` ack, a `SETTINGS` ack or a `WINDOW_UPDATE` is written in answer
//! to anything the peer sends, so counting them would let a peer with no stream keep the
//! connection for ever, which is what the idle bound is for. `DATA` is written only for a body
//! this server produced. A reader that stops reading is cut by the write stall; one that stops
//! granting flow-control window leaves no `DATA` going out, and the idle bound closes the
//! connection `h2_idle` after the last `DATA` byte.

use std::io::{self, IoSlice};
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use super::track::ActivityTx;

/// Length of an h2 frame header: 24-bit length, type, flags, 31-bit stream id.
const HEADER: usize = 9;
/// Frame type of `DATA` (RFC 9113 section 6.1).
const DATA: u8 = 0;

/// Follows h2 frame boundaries over an arbitrary split of the byte stream, counting `DATA`
/// payload bytes. Keeps nine bytes of state and never buffers the payload.
#[derive(Debug, Default)]
struct FrameCounter {
    head: [u8; HEADER],
    head_len: usize,
    /// Payload bytes of the current frame still to come.
    left: usize,
    /// The current frame is `DATA`.
    data: bool,
}

impl FrameCounter {
    /// Takes the next `bytes` of the stream; returns how many of them were `DATA` payload.
    fn feed(&mut self, mut bytes: &[u8]) -> usize {
        let mut seen = 0usize;
        while !bytes.is_empty() {
            let payload = self.left > 0;
            let want = if payload {
                self.left
            } else {
                HEADER.saturating_sub(self.head_len)
            };
            let Some((used, rest)) = bytes.split_at_checked(want.min(bytes.len())) else {
                break;
            };
            bytes = rest;
            if payload {
                self.left = self.left.saturating_sub(used.len());
                if self.data {
                    seen = seen.saturating_add(used.len());
                }
                continue;
            }
            for byte in used {
                if let Some(slot) = self.head.get_mut(self.head_len) {
                    *slot = *byte;
                }
                self.head_len = self.head_len.saturating_add(1);
            }
            if self.head_len >= HEADER {
                self.head_len = 0;
                let [len0, len1, len2, ty, ..] = self.head;
                let len = u32::from_be_bytes([0, len0, len1, len2]);
                self.left = usize::try_from(len).unwrap_or(usize::MAX);
                self.data = ty == DATA;
            }
        }
        seen
    }
}

/// The stream hyper's HTTP/2 connection writes to, reporting `DATA` writes (see the module).
/// Off (a pass-through) for HTTP/1, whose bytes are no frames.
pub(super) struct Watched<T> {
    inner: T,
    /// `Some` while the stream is HTTP/2.
    frames: Option<(FrameCounter, ActivityTx)>,
}

impl<T> Watched<T> {
    pub(super) fn new(inner: T, h2: Option<ActivityTx>) -> Self {
        Self {
            inner,
            frames: h2.map(|tx| (FrameCounter::default(), tx)),
        }
    }

    /// `n` bytes of `bufs`, in order, were accepted by the stream.
    fn accepted(&mut self, bufs: &[IoSlice<'_>], mut n: usize) {
        let Some((counter, tx)) = self.frames.as_mut() else {
            return;
        };
        let mut data = 0usize;
        for b in bufs {
            if n == 0 {
                break;
            }
            let take = n.min(b.len());
            data = data.saturating_add(counter.feed(b.get(..take).unwrap_or_default()));
            n = n.saturating_sub(take);
        }
        if data > 0 {
            super::track::data_sent(tx);
        }
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for Watched<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Watched<T> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let r = Pin::new(&mut this.inner).poll_write(cx, buf);
        if let Poll::Ready(Ok(n)) = r {
            this.accepted(&[IoSlice::new(buf)], n);
        }
        r
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let r = Pin::new(&mut this.inner).poll_write_vectored(cx, bufs);
        if let Poll::Ready(Ok(n)) = r {
            this.accepted(bufs, n);
        }
        r
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(ty: u8, payload: &[u8]) -> Vec<u8> {
        let len = u32::try_from(payload.len()).unwrap();
        let mut f = len.to_be_bytes()[1..].to_vec();
        f.extend_from_slice(&[ty, 0, 0, 0, 0, 1]);
        f.extend_from_slice(payload);
        f
    }

    fn stream() -> Vec<u8> {
        let mut s = frame(4, &[0; 6]); // SETTINGS
        s.extend(frame(DATA, &[7; 100]));
        s.extend(frame(6, &[0; 8])); // PING
        s.extend(frame(DATA, &[]));
        s.extend(frame(DATA, &[9; 1]));
        s.extend(frame(8, &[0; 4])); // WINDOW_UPDATE
        s
    }

    #[test]
    fn counts_data_payload_only_whatever_the_split() {
        let s = stream();
        for step in [1, 2, 8, 9, 10, 13, 50, s.len()] {
            let mut c = FrameCounter::default();
            let n: usize = s.chunks(step).map(|ch| c.feed(ch)).sum();
            assert_eq!(n, 101, "step {step}");
        }
    }

    #[test]
    fn a_frame_header_split_at_every_byte_is_followed() {
        let s = stream();
        for cut in 0..s.len() {
            let mut c = FrameCounter::default();
            let n = c.feed(&s[..cut]) + c.feed(&s[cut..]);
            assert_eq!(n, 101, "cut {cut}");
        }
    }

    #[test]
    fn a_huge_declared_length_is_not_buffered() {
        let mut c = FrameCounter::default();
        assert_eq!(c.feed(&[0xff, 0xff, 0xff, DATA, 0, 0, 0, 0, 1]), 0);
        assert_eq!(c.feed(&[1; 10]), 10);
    }

    use tokio::io::AsyncWriteExt;

    /// An h2 stream (no open request, so each report is a change of the activity) behind a
    /// `Watched`, and how often the activity changed after writing `bytes` in `pieces`.
    async fn changes(bytes: &[u8], pieces: usize, h2: bool, vectored: bool) -> u64 {
        let (tx, mut rx) = super::super::track::tracker();
        tx.send_modify(|a| a.h2 = true);
        let (near, mut far) = tokio::io::duplex(1 << 20);
        let mut w = Watched::new(near, h2.then(|| tx.clone()));
        for piece in bytes.chunks(pieces) {
            if vectored {
                let (x, y) = piece.split_at(piece.len() / 2);
                let mut bufs = [IoSlice::new(x), IoSlice::new(y)];
                let mut left = &mut bufs[..];
                while !left.is_empty() {
                    let n = w.write_vectored(left).await.unwrap();
                    IoSlice::advance_slices(&mut left, n);
                }
            } else {
                w.write_all(piece).await.unwrap();
            }
        }
        drop(w);
        let mut out = Vec::new();
        tokio::io::AsyncReadExt::read_to_end(&mut far, &mut out)
            .await
            .unwrap();
        assert_eq!(out, bytes, "the watcher altered the stream");
        let _ = rx.borrow_and_update();
        tx.borrow().tail_writes
    }

    #[tokio::test]
    async fn a_data_write_is_reported_and_the_bytes_pass_unchanged() {
        let data = frame(DATA, &[1; 40]);
        for vectored in [false, true] {
            assert_eq!(changes(&data, data.len(), true, vectored).await, 1);
            assert_eq!(changes(&data, 3, true, vectored).await, 14, "a piece each");
        }
    }

    #[tokio::test]
    async fn control_frames_are_not_reported_and_neither_is_h1() {
        let mut control = frame(6, &[0; 8]);
        control.extend(frame(4, &[]));
        control.extend(frame(8, &[0; 4]));
        control.extend(frame(7, &[0; 8]));
        for vectored in [false, true] {
            assert_eq!(changes(&control, control.len(), true, vectored).await, 0);
            assert_eq!(changes(&frame(DATA, &[1; 40]), 5, false, vectored).await, 0);
        }
    }
}
