//! Which of the bytes HTTP/2 writes are response body (#704).
//!
//! hyper polls a response body into h2's send buffer (`max_send_buf_size`, 400 KiB, **plus the last
//! chunk polled**: a single-chunk body is buffered whole, whatever its size) and drops it at its
//! end, long before the last byte has left the socket. "A stream is open until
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
//!
//! **Residual, stated:** a peer that grants one byte of window per under-`h2_idle` seconds to a
//! response tail (a window drip), or sends a cheap request every under-`h2_idle` seconds, holds
//! its connection for as long as it likes: about `h2_idle` times the tail's bytes, and the
//! tail is the last chunk polled plus up to 400 KiB (a single-chunk body: the whole body). The
//! real bound is the connection cap (`MAX_CONNECTIONS`, ADR 0004 section 9). A stream held at
//! window 0 before its body is polled is held just as long (as before #704).
//!
//! The same wrapper feeds the keep-alive judgement (`super::track::unresponsive`): it notes the
//! write of a `PING` request, any accepted write, and any byte read from the peer.

use std::io::{self, IoSlice};
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use super::track::ActivityTx;

/// Length of an h2 frame header: 24-bit length, type, flags, 31-bit stream id.
const HEADER: usize = 9;
/// Frame type of `DATA` (RFC 9113 section 6.1).
const DATA: u8 = 0;
/// Frame type of `PING` (RFC 9113 section 6.7) and its `ACK` flag.
const PING: u8 = 6;
const ACK: u8 = 1;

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
    /// `PING` requests (not acks) whose header has gone by since [`Self::take_pings`].
    pings: usize,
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
                let [len0, len1, len2, ty, flags, ..] = self.head;
                if ty == PING && flags & ACK == 0 {
                    self.pings = self.pings.saturating_add(1);
                }
                let len = u32::from_be_bytes([0, len0, len1, len2]);
                self.left = usize::try_from(len).unwrap_or(usize::MAX);
                self.data = ty == DATA;
            }
        }
        seen
    }

    /// How many `PING` requests went by since the last call.
    fn take_pings(&mut self) -> usize {
        std::mem::take(&mut self.pings)
    }
}

/// The stream hyper's HTTP/2 connection writes to, reporting `DATA` writes (see the module).
/// A pass-through when the connection can only be HTTP/1 (`frames` is `None`). On the plain
/// auto listener (`Alpn::Unspecified`) it is on for HTTP/1 connections too, since the protocol is
/// known only from the first bytes: their text is then parsed as frames, which is junk but
/// harmless, because every report is gated on the connection having served an HTTP/2 request
/// (`Activity::h2`), which an HTTP/1 connection never does.
pub(super) struct Watched<T> {
    inner: T,
    /// `Some` while the stream is HTTP/2.
    frames: Option<(FrameCounter, ActivityTx)>,
    /// A `PING` request was written and no byte has been read from the peer since.
    pinged: bool,
}

impl<T> Watched<T> {
    pub(super) fn new(inner: T, h2: Option<ActivityTx>) -> Self {
        Self {
            inner,
            frames: h2.map(|tx| (FrameCounter::default(), tx)),
            pinged: false,
        }
    }

    /// `n` bytes of `bufs`, in order, were accepted by the stream.
    fn accepted(&mut self, bufs: &[IoSlice<'_>], mut n: usize) {
        let Some((counter, tx)) = self.frames.as_mut() else {
            return;
        };
        if n == 0 {
            return;
        }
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
        if counter.take_pings() > 0 {
            super::track::ping_sent(tx);
            self.pinged = true;
        }
        super::track::written(tx);
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for Watched<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        let r = Pin::new(&mut this.inner).poll_read(cx, buf);
        // Any byte from the peer answers the keep-alive question "is it there?".
        if this.pinged
            && matches!(r, Poll::Ready(Ok(())))
            && buf.filled().len() > before
            && let Some((_, tx)) = this.frames.as_ref()
        {
            this.pinged = false;
            super::track::peer_heard(tx);
        }
        r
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
    async fn a_ping_request_starts_the_keep_alive_clock_and_a_byte_from_the_peer_ends_it() {
        use tokio::io::AsyncReadExt;
        let (tx, _rx) = super::super::track::tracker();
        tx.send_modify(|a| a.h2 = true);
        let (near, mut far) = tokio::io::duplex(1 << 16);
        let mut w = Watched::new(near, Some(tx.clone()));
        let mut ack = frame(PING, &[0; 8]);
        ack[4] = ACK;
        w.write_all(&ack).await.unwrap();
        assert!(tx.borrow().ping.is_none(), "an ack is not a request");
        assert!(tx.borrow().wrote.is_some(), "a write is progress");
        w.write_all(&frame(PING, &[0; 8])).await.unwrap();
        assert!(tx.borrow().ping.is_some());
        // A read that returns nothing yet is no answer.
        let mut b = [0u8; 4];
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), w.read(&mut b))
                .await
                .is_err()
        );
        assert!(tx.borrow().ping.is_some());
        tokio::io::AsyncWriteExt::write_all(&mut far, &[1])
            .await
            .unwrap();
        assert_eq!(w.read(&mut b).await.unwrap(), 1);
        assert!(tx.borrow().ping.is_none());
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

#[cfg(test)]
#[expect(
    clippy::arithmetic_side_effects,
    clippy::many_single_char_names,
    reason = "test code: a deterministic frame generator over small, bounded counters"
)]
mod adv_704 {
    use super::*;

    /// A deterministic generator (no clock, no `rand`).
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0 >> 33
        }
        fn below(&mut self, n: u64) -> usize {
            usize::try_from(self.next() % n).unwrap()
        }
    }

    /// A random server frame stream and its `DATA` payload byte count (the oracle).
    fn random_stream(g: &mut Lcg) -> (Vec<u8>, usize) {
        let mut out = Vec::new();
        let mut data = 0;
        for _ in 0..g.below(40) {
            let ty = [0u8, 0, 0, 1, 3, 4, 6, 7, 8, 9, 0xff][g.below(11)];
            let len = match g.below(4) {
                0 => 0,
                1 => g.below(16),
                2 => g.below(20_000),
                _ => 16_384,
            };
            let payload: Vec<u8> = (0..len)
                .map(|_| u8::try_from(g.below(256)).unwrap())
                .collect();
            let l = u32::try_from(len).unwrap().to_be_bytes();
            out.extend_from_slice(&l[1..]);
            out.extend_from_slice(&[ty, u8::try_from(g.below(256)).unwrap(), 0, 0, 0, 1]);
            out.extend_from_slice(&payload);
            if ty == DATA {
                data += len;
            }
        }
        (out, data)
    }

    #[test]
    fn random_streams_random_splits_match_the_oracle() {
        let mut g = Lcg(0x704);
        for case in 0..400 {
            let (s, want) = random_stream(&mut g);
            let mut c = FrameCounter::default();
            let mut rest = &s[..];
            let mut got = 0;
            while !rest.is_empty() {
                let k = 1 + g.below(u64::try_from(rest.len()).unwrap().min(40_000));
                got += c.feed(&rest[..k]);
                rest = &rest[k..];
            }
            assert_eq!(got, want, "case {case}");
            assert_eq!(
                (c.head_len, c.left),
                (0, 0),
                "case {case}: not at a boundary"
            );
        }
    }

    /// Vectored writes that the stream accepts only partly (`n` below the total, cutting a
    /// slice) feed exactly the accepted prefix, in order.
    #[tokio::test]
    async fn partial_vectored_acceptance_feeds_exactly_the_accepted_prefix() {
        let mut g = Lcg(0x7041);
        for case in 0..200 {
            let (s, want) = random_stream(&mut g);
            let (tx, _rx) = super::super::track::tracker();
            let mut w = Watched::new(tokio::io::sink(), Some(tx));
            let mut rest = &s[..];
            while !rest.is_empty() {
                let a = g.below(u64::try_from(rest.len()).unwrap() + 1);
                let b = g.below(u64::try_from(rest.len() - a).unwrap() + 1);
                let (x, yz) = rest.split_at(a);
                let (y, z) = yz.split_at(b);
                let bufs = [IoSlice::new(x), IoSlice::new(y), IoSlice::new(z)];
                let n = 1 + g.below(u64::try_from(rest.len()).unwrap());
                w.accepted(&bufs, n);
                rest = &rest[n..];
            }
            let (c, _) = w.frames.as_ref().unwrap();
            assert_eq!((c.head_len, c.left), (0, 0), "case {case}: desynced");
            let _ = want;
        }
    }

    /// A write the inner stream reports as larger than the buffer (a misbehaving stream) does
    /// not panic or over-read.
    #[test]
    fn an_n_beyond_the_buffers_is_clamped() {
        let (tx, _rx) = super::super::track::tracker();
        let mut w = Watched::new(tokio::io::sink(), Some(tx));
        let f = [0u8, 0, 2, DATA, 0, 0, 0, 0, 1, 7, 7];
        w.accepted(&[IoSlice::new(&f)], usize::MAX);
        let (c, _) = w.frames.as_ref().unwrap();
        assert_eq!((c.head_len, c.left), (0, 0));
    }
}
