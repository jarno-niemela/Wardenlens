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
//! write of a `PING` request, any accepted write, any byte read from the peer, and the ack of the
//! `PING` (the peer's frames are parsed after the 24-byte client preface).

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

/// Length of the client connection preface (RFC 9113 section 3.4), which the inbound side skips.
const PREFACE: usize = 24;

/// Follows h2 frame boundaries over an arbitrary split of the byte stream, counting `DATA`
/// payload bytes and reporting each complete `PING` frame. Keeps nine bytes of header state and
/// the eight of a `PING` payload, and never buffers any other payload.
#[derive(Debug, Default)]
struct FrameCounter {
    head: [u8; HEADER],
    head_len: usize,
    /// Payload bytes of the current frame still to come.
    left: usize,
    /// Declared payload length of the current frame.
    len: usize,
    /// The current frame is `DATA`.
    data: bool,
    /// The current frame is a `PING`: whether it is an `ACK`.
    ping: Option<bool>,
    /// The current frame's first eight payload bytes, when it is a `PING`.
    payload: [u8; 8],
    /// Bytes still to skip before the first frame (the client preface), zero for the output.
    skip: usize,
}

impl FrameCounter {
    /// A counter for what the peer sends: the client preface comes first.
    fn inbound() -> Self {
        Self {
            skip: PREFACE,
            ..Self::default()
        }
    }

    /// Takes the next `bytes` of the stream; returns how many of them were `DATA` payload.
    #[cfg(test)]
    fn feed(&mut self, bytes: &[u8]) -> usize {
        self.feed_with(bytes, &mut |_, _| {})
    }

    /// Takes the next `bytes` of the stream and returns how many were `DATA` payload; `on_ping(ack, payload)` is called for each complete eight-byte `PING`.
    fn feed_with(&mut self, mut bytes: &[u8], on_ping: &mut impl FnMut(bool, [u8; 8])) -> usize {
        let mut seen = 0usize;
        if self.skip > 0 {
            let n = self.skip.min(bytes.len());
            self.skip = self.skip.saturating_sub(n);
            bytes = bytes.get(n..).unwrap_or_default();
        }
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
                if self.ping.is_some() {
                    let at = self.len.saturating_sub(self.left);
                    // Only eight bytes are kept: stop at the eighth (h2 rejects a longer PING).
                    let room = self.payload.len().saturating_sub(at);
                    for (i, byte) in used.iter().take(room).enumerate() {
                        if let Some(slot) = self.payload.get_mut(at.saturating_add(i)) {
                            *slot = *byte;
                        }
                    }
                }
                self.left = self.left.saturating_sub(used.len());
                if self.data {
                    seen = seen.saturating_add(used.len());
                }
                if self.left == 0
                    && self.len == 8
                    && let Some(ack) = self.ping
                {
                    on_ping(ack, self.payload);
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
                let len = u32::from_be_bytes([0, len0, len1, len2]);
                self.left = usize::try_from(len).unwrap_or(usize::MAX);
                self.len = self.left;
                self.data = ty == DATA;
                self.ping = (ty == PING).then_some(flags & ACK != 0);
            }
        }
        seen
    }
}

/// What [`Watched`] follows while the stream is HTTP/2.
struct Frames {
    /// The server's output.
    out: FrameCounter,
    /// The peer's input.
    inbound: FrameCounter,
    tx: ActivityTx,
    /// Payloads of the `PING` requests whose ack is awaited: only an ack carrying one of them
    /// counts (h2 itself ignores any other ack).
    awaiting: Awaiting,
}

/// The `PING` requests written and not yet acked. hyper's keep-alive and h2's graceful-shutdown
/// `PING` (`Ping::SHUTDOWN`, another payload) can be outstanding together, so two are tracked;
/// the keep-alive is answered only when both are acked (#737).
#[derive(Debug, Default)]
struct Awaiting([Option<[u8; 8]>; 2]);

impl Awaiting {
    /// A `PING` request with `payload` was written. A repeat of one already awaited, or a third
    /// payload while both slots are taken (h2 sends no more than two kinds), is not kept.
    fn sent(&mut self, payload: [u8; 8]) {
        if self.0.contains(&Some(payload)) {
            return;
        }
        if let Some(slot) = self.0.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(payload);
        }
    }

    /// An ack carrying `payload` arrived; returns whether it matched an awaited `PING`.
    fn acked(&mut self, payload: [u8; 8]) -> bool {
        match self.0.iter_mut().find(|slot| **slot == Some(payload)) {
            Some(slot) => {
                *slot = None;
                true
            }
            None => false,
        }
    }

    fn is_empty(&self) -> bool {
        self.0.iter().all(Option::is_none)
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
    frames: Option<Frames>,
}

impl<T> Watched<T> {
    pub(super) fn new(inner: T, h2: Option<ActivityTx>) -> Self {
        Self {
            inner,
            frames: h2.map(|tx| Frames {
                out: FrameCounter::default(),
                inbound: FrameCounter::inbound(),
                tx,
                awaiting: Awaiting::default(),
            }),
        }
    }

    /// `n` bytes of `bufs`, in order, were accepted by the stream.
    fn accepted(&mut self, bufs: &[IoSlice<'_>], mut n: usize) {
        let Some(frames) = self.frames.as_mut() else {
            return;
        };
        if n == 0 {
            return;
        }
        let mut data = 0usize;
        let mut pinged = false;
        let awaiting = &mut frames.awaiting;
        for b in bufs {
            if n == 0 {
                break;
            }
            let take = n.min(b.len());
            data = data.saturating_add(frames.out.feed_with(
                b.get(..take).unwrap_or_default(),
                &mut |ack, payload| {
                    if !ack {
                        awaiting.sent(payload);
                        pinged = true;
                    }
                },
            ));
            n = n.saturating_sub(take);
        }
        if data > 0 {
            super::track::data_sent(&frames.tx);
        }
        if pinged {
            super::track::ping_sent(&frames.tx);
        }
        super::track::written(&frames.tx, data > 0);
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
        if matches!(r, Poll::Ready(Ok(())))
            && buf.filled().len() > before
            && let (Some(frames), Some(new)) = (this.frames.as_mut(), buf.filled().get(before..))
        {
            // Any byte from the peer defers the keep-alive verdict; only the acks of the awaited
            // `PING`s answer it (hyper's keep-alive `PING` and the shutdown `PING` can both be
            // outstanding; the verdict stays open until every one of them is acked).
            super::track::peer_heard(&frames.tx);
            let awaiting = &mut frames.awaiting;
            let mut acked = false;
            frames.inbound.feed_with(new, &mut |ack, payload| {
                acked |= ack && awaiting.acked(payload);
            });
            // Answered only when no `PING` of ours is left unacked.
            if acked && frames.awaiting.is_empty() {
                super::track::ping_acked(&frames.tx);
            }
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

    /// The client's side: the preface, then `frames`.
    fn client_bytes(frames: &[Vec<u8>]) -> Vec<u8> {
        let mut v = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
        for f in frames {
            v.extend_from_slice(f);
        }
        v
    }

    fn ping(ack: bool, payload: [u8; 8]) -> Vec<u8> {
        let mut f = frame(PING, &payload);
        f[4] = u8::from(ack) * ACK;
        f
    }

    #[tokio::test]
    async fn a_ping_request_starts_the_clock_and_only_its_ack_ends_it() {
        use tokio::io::AsyncReadExt;
        let (tx, _rx) = super::super::track::tracker();
        tx.send_modify(|a| a.h2 = true);
        let (near, mut far) = tokio::io::duplex(1 << 16);
        let mut w = Watched::new(near, Some(tx.clone()));
        w.write_all(&ping(true, [3; 8])).await.unwrap();
        assert!(tx.borrow().ping.is_none(), "an ack is not a request");
        assert!(tx.borrow().wrote.is_some(), "a write is progress");
        w.write_all(&ping(false, [3; 8])).await.unwrap();
        assert!(tx.borrow().ping.is_some());
        // A read that returns nothing yet is no answer.
        let mut b = [0u8; 64];
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), w.read(&mut b))
                .await
                .is_err()
        );
        assert!(tx.borrow().heard.is_none());
        // The preface, a WINDOW_UPDATE, an ack of another payload, a PING request of the peer's
        // own: bytes heard, none an answer.
        let stray = client_bytes(&[frame(8, &[0; 4]), ping(true, [4; 8]), ping(false, [3; 8])]);
        tokio::io::AsyncWriteExt::write_all(&mut far, &stray)
            .await
            .unwrap();
        let mut got = 0;
        while got < stray.len() {
            got += w.read(&mut b).await.unwrap();
        }
        assert!(tx.borrow().heard.is_some());
        assert!(tx.borrow().ping.is_some(), "no ack of ours came");
        // The ack of ours, split in two reads.
        let ack = ping(true, [3; 8]);
        tokio::io::AsyncWriteExt::write_all(&mut far, &ack[..4])
            .await
            .unwrap();
        assert_eq!(w.read(&mut b).await.unwrap(), 4);
        assert!(tx.borrow().ping.is_some(), "half an ack");
        tokio::io::AsyncWriteExt::write_all(&mut far, &ack[4..])
            .await
            .unwrap();
        assert_eq!(w.read(&mut b).await.unwrap(), ack.len() - 4);
        assert!(tx.borrow().ping.is_none());
    }

    /// h2's graceful-shutdown `PING` (its own payload) written after the keep-alive's: the
    /// shutdown ack alone does not answer the keep-alive (#737); the keep-alive's ack does.
    #[tokio::test]
    async fn a_shutdown_ack_before_the_keep_alive_ack_does_not_answer_it() {
        use tokio::io::AsyncReadExt;
        for order in [[[5u8; 8], [3; 8]], [[3; 8], [5; 8]]] {
            let (tx, _rx) = super::super::track::tracker();
            tx.send_modify(|a| a.h2 = true);
            let (near, mut far) = tokio::io::duplex(1 << 16);
            let mut w = Watched::new(near, Some(tx.clone()));
            // The keep-alive PING [3; 8] first, then the shutdown one [5; 8], in one write.
            let mut both = ping(false, [3; 8]);
            both.extend(ping(false, [5; 8]));
            w.write_all(&both).await.unwrap();
            assert!(tx.borrow().ping.is_some());
            let mut b = [0u8; 64];
            let first = client_bytes(&[ping(true, order[0])]);
            tokio::io::AsyncWriteExt::write_all(&mut far, &first)
                .await
                .unwrap();
            let mut got = 0;
            while got < first.len() {
                got += w.read(&mut b).await.unwrap();
            }
            assert!(
                tx.borrow().ping.is_some(),
                "one ack of two answered {order:?}"
            );
            // A repeat of the same ack answers nothing more.
            let again = ping(true, order[0]);
            tokio::io::AsyncWriteExt::write_all(&mut far, &again)
                .await
                .unwrap();
            assert_eq!(w.read(&mut b).await.unwrap(), again.len());
            assert!(
                tx.borrow().ping.is_some(),
                "a repeated ack answered {order:?}"
            );
            let second = ping(true, order[1]);
            tokio::io::AsyncWriteExt::write_all(&mut far, &second)
                .await
                .unwrap();
            assert_eq!(w.read(&mut b).await.unwrap(), second.len());
            assert!(tx.borrow().ping.is_none(), "both acked {order:?}");
        }
    }

    #[test]
    fn awaiting_keeps_two_payloads_and_ignores_a_third_and_repeats() {
        let mut a = Awaiting::default();
        assert!(a.is_empty());
        a.sent([1; 8]);
        a.sent([1; 8]);
        a.sent([2; 8]);
        a.sent([3; 8]);
        assert!(!a.acked([3; 8]), "a third payload is not kept");
        assert!(a.acked([1; 8]));
        assert!(
            !a.acked([1; 8]),
            "a repeat of the same payload took two slots"
        );
        assert!(!a.is_empty());
        assert!(a.acked([2; 8]));
        assert!(a.is_empty());
    }

    #[test]
    fn a_ping_longer_than_eight_bytes_is_no_ping_and_keeps_the_stream_in_step() {
        let mut long = frame(PING, &vec![9; 20_000]);
        long[4] = ACK;
        let mut s = long;
        s.extend(ping(true, [6; 8]));
        for step in [1, 7, 4096, s.len()] {
            let mut c = FrameCounter::default();
            let mut got = Vec::new();
            for ch in s.chunks(step) {
                c.feed_with(ch, &mut |ack, p| got.push((ack, p)));
            }
            assert_eq!(got, vec![(true, [6u8; 8])], "step {step}");
        }
    }

    #[tokio::test]
    async fn an_h1_request_on_the_auto_listener_answers_nothing() {
        use tokio::io::AsyncReadExt;
        let (tx, _rx) = super::super::track::tracker();
        tx.send_modify(|a| a.h2 = true);
        let (near, mut far) = tokio::io::duplex(1 << 16);
        let mut w = Watched::new(near, Some(tx.clone()));
        w.write_all(&ping(false, [3; 8])).await.unwrap();
        let req = b"GET /api/v1/health HTTP/1.1\r\nHost: x\r\n\r\nGET / HTTP/1.1\r\n\r\n";
        tokio::io::AsyncWriteExt::write_all(&mut far, req)
            .await
            .unwrap();
        let mut b = [0u8; 128];
        assert_eq!(w.read(&mut b).await.unwrap(), req.len());
        assert!(tx.borrow().ping.is_some());
    }

    #[test]
    fn inbound_acks_are_found_whatever_the_split_and_preface() {
        let mut s = client_bytes(&[
            frame(4, &[0; 6]),
            ping(false, [1; 8]),
            frame(DATA, &[5; 30]),
            ping(true, [2; 8]),
            frame(8, &[0; 4]),
            ping(true, [7; 8]),
        ]);
        let mut short = frame(PING, &[9; 7]); // a malformed length is no ack
        short[4] = ACK;
        s.extend(short);
        let want = vec![[2u8; 8], [7u8; 8]];
        for step in 1..=s.len() {
            let mut c = FrameCounter::inbound();
            let mut got = Vec::new();
            for ch in s.chunks(step) {
                c.feed_with(ch, &mut |ack, p| {
                    if ack {
                        got.push(p);
                    }
                });
            }
            assert_eq!(got, want, "step {step}");
        }
        for cut in 0..s.len() {
            let mut c = FrameCounter::inbound();
            let mut got = Vec::new();
            for part in [&s[..cut], &s[cut..]] {
                c.feed_with(part, &mut |ack, p| {
                    if ack {
                        got.push(p);
                    }
                });
            }
            assert_eq!(got, want, "cut {cut}");
        }
    }

    #[test]
    fn a_huge_inbound_length_and_garbage_are_not_buffered_and_never_panic() {
        let mut c = FrameCounter::inbound();
        let mut n = 0;
        c.feed_with(&[0xff; 24], &mut |_, _| n += 1);
        c.feed_with(&[0xff, 0xff, 0xff, PING, ACK, 0, 0, 0, 1], &mut |_, _| {
            n += 1;
        });
        for _ in 0..1000 {
            c.feed_with(&[0xab; 4096], &mut |_, _| n += 1);
        }
        assert_eq!(n, 0);
        assert!(c.left > 0 && c.len == 0xff_ffff);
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
            // The oracle: DATA payload bytes among the first `i` bytes, by a plain walk.
            let mut upto = vec![0usize; s.len() + 1];
            let (mut at, mut total) = (0usize, 0usize);
            while at + HEADER <= s.len() {
                let len =
                    usize::try_from(u32::from_be_bytes([0, s[at], s[at + 1], s[at + 2]])).unwrap();
                let is_data = s[at + 3] == DATA;
                for i in 0..HEADER + len {
                    if is_data && i >= HEADER {
                        total += 1;
                    }
                    upto[at + i + 1] = total;
                }
                at += HEADER + len;
            }
            assert_eq!(total, want, "case {case}: oracle");
            let (tx, _rx) = super::super::track::tracker();
            tx.send_modify(|a| a.h2 = true);
            let mut w = Watched::new(tokio::io::sink(), Some(tx.clone()));
            let mut rest = &s[..];
            let (mut done, mut expect_writes) = (0usize, 0u64);
            while !rest.is_empty() {
                let a = g.below(u64::try_from(rest.len()).unwrap() + 1);
                let b = g.below(u64::try_from(rest.len() - a).unwrap() + 1);
                let (x, yz) = rest.split_at(a);
                let (y, z) = yz.split_at(b);
                let bufs = [IoSlice::new(x), IoSlice::new(y), IoSlice::new(z)];
                let n = 1 + g.below(u64::try_from(rest.len()).unwrap());
                w.accepted(&bufs, n);
                if upto[done + n] > upto[done] {
                    expect_writes += 1;
                }
                done += n;
                rest = &rest[n..];
            }
            let c = &w.frames.as_ref().unwrap().out;
            assert_eq!((c.head_len, c.left), (0, 0), "case {case}: desynced");
            assert_eq!(tx.borrow().tail_writes, expect_writes, "case {case}");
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
        let c = &w.frames.as_ref().unwrap().out;
        assert_eq!((c.head_len, c.left), (0, 0));
    }

    /// Adversary #737: forged, early, interleaved and byte-split acks against the two-slot
    /// tracking. Each step asserts whether the keep-alive question is still open.
    mod adv_737 {
        use super::*;

        fn ping(ack: bool, payload: [u8; 8]) -> Vec<u8> {
            let mut f = vec![0, 0, 8, PING, u8::from(ack) * ACK, 0, 0, 0, 0];
            f.extend_from_slice(&payload);
            f
        }

        fn client_bytes(frames: &[Vec<u8>]) -> Vec<u8> {
            let mut v = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
            for f in frames {
                v.extend_from_slice(f);
            }
            v
        }
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};

        const USER: [u8; 8] = [0x3b, 0x7c, 0xdb, 0x7a, 0x0b, 0x87, 0x16, 0xb4];
        const SHUTDOWN: [u8; 8] = [0x0b, 0x7b, 0xa2, 0xf0, 0x8b, 0x9b, 0xfe, 0x54];

        struct Rig {
            tx: super::super::super::track::ActivityTx,
            w: Watched<DuplexStream>,
            far: DuplexStream,
            preface_sent: bool,
        }

        impl Rig {
            fn new() -> Self {
                let (tx, _rx) = super::super::super::track::tracker();
                tx.send_modify(|a| a.h2 = true);
                let (near, far) = tokio::io::duplex(1 << 16);
                let w = Watched::new(near, Some(tx.clone()));
                Self {
                    tx,
                    w,
                    far,
                    preface_sent: false,
                }
            }
            async fn server_writes(&mut self, bytes: &[u8]) {
                self.w.write_all(bytes).await.unwrap();
                let mut sink = vec![0u8; bytes.len()];
                self.far.read_exact(&mut sink).await.unwrap();
            }
            async fn peer_sends(&mut self, frames: &[Vec<u8>], step: usize) {
                let bytes = if self.preface_sent {
                    frames.concat()
                } else {
                    self.preface_sent = true;
                    client_bytes(frames)
                };
                let mut b = [0u8; 64];
                for ch in bytes.chunks(step) {
                    self.far.write_all(ch).await.unwrap();
                    let mut got = 0;
                    while got < ch.len() {
                        got += self.w.read(&mut b).await.unwrap();
                    }
                }
            }
            fn open(&self) -> bool {
                self.tx.borrow().ping.is_some()
            }
        }

        #[tokio::test]
        async fn an_ack_sent_before_the_ping_does_not_answer_it() {
            let mut r = Rig::new();
            r.peer_sends(&[ping(true, USER), ping(true, SHUTDOWN)], 64)
                .await;
            r.server_writes(&ping(false, USER)).await;
            assert!(r.open(), "a pre-sent ack answered a later PING");
            r.peer_sends(&[ping(true, USER)], 64).await;
            assert!(!r.open());
        }

        #[tokio::test]
        async fn both_acks_in_one_read_answer_and_byte_split_frames_still_match() {
            for step in [1usize, 3, 64] {
                let mut r = Rig::new();
                let mut both = ping(false, USER);
                both.extend(ping(false, SHUTDOWN));
                // One byte per write: the PING frames are split across many writes.
                for b in &both {
                    r.server_writes(std::slice::from_ref(b)).await;
                }
                assert!(r.open());
                r.peer_sends(&[ping(true, SHUTDOWN), ping(true, USER)], step)
                    .await;
                assert!(!r.open(), "step {step}");
            }
        }

        #[tokio::test]
        async fn a_new_keep_alive_after_a_lone_shutdown_ping_needs_both_acks() {
            let mut r = Rig::new();
            r.server_writes(&ping(false, USER)).await;
            r.peer_sends(&[ping(true, USER)], 64).await;
            assert!(!r.open());
            r.server_writes(&ping(false, SHUTDOWN)).await;
            assert!(r.open());
            r.server_writes(&ping(false, USER)).await;
            // A flood of repeated and foreign acks answers nothing.
            let mut junk = Vec::new();
            for i in 0..50u8 {
                junk.push(ping(true, [i; 8]));
            }
            r.peer_sends(&junk, 7).await;
            assert!(r.open());
            r.peer_sends(&[ping(true, SHUTDOWN), ping(true, SHUTDOWN)], 64)
                .await;
            assert!(r.open(), "the keep-alive is unanswered");
            r.peer_sends(&[ping(true, USER)], 64).await;
            assert!(!r.open());
            // State is empty again: a later lone keep-alive is answered by its own ack.
            r.server_writes(&ping(false, USER)).await;
            assert!(r.open());
            r.peer_sends(&[ping(true, USER)], 64).await;
            assert!(!r.open());
        }

        #[tokio::test]
        async fn a_peer_ping_request_with_our_payload_is_not_an_ack() {
            let mut r = Rig::new();
            r.server_writes(&ping(false, USER)).await;
            r.peer_sends(&[ping(false, USER)], 64).await;
            assert!(r.open());
            // The server's own ack of the peer's PING is no request of ours either.
            r.server_writes(&ping(true, USER)).await;
            r.peer_sends(&[ping(true, USER)], 64).await;
            assert!(!r.open());
        }
    }
}
