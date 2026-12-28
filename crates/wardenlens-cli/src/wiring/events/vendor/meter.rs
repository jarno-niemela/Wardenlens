//! A connector that counts the requests of a driver ([`Metered`]).
//!
//! The Dahua driver sends a second credential in one attempt when the camera calls the first nonce
//! stale, up to its own limit. That limit does not know the logins of the other sources of the host
//! or of the drivers before it, so the [`Seat`] says how many this attempt has left. The driver's
//! first request of an attempt carries no credential and every later one does, on the same
//! connection or on a new one; it never sends a request before it has read the answer to the one
//! before. So the first write after a read, or on a new connection, begins a request.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use wardenlens_core::mode::{ApprovedAddr, Connector, EgressError, EgressRequest};

use super::hosts::Seat;

pub(crate) struct Metered<C> {
    inner: C,
    seat: Arc<Seat>,
}

impl<C> Metered<C> {
    pub(super) fn new(inner: C, seat: Arc<Seat>) -> Self {
        Self { inner, seat }
    }
}

impl<C: Connector + Sync> Connector for Metered<C> {
    type Stream = MeteredStream<C::Stream>;

    async fn connect(&self, request: EgressRequest) -> Result<Self::Stream, EgressError> {
        Ok(MeteredStream {
            inner: self.inner.connect(request).await?,
            seat: Arc::clone(&self.seat),
            asking: false,
        })
    }

    fn approve(
        &self,
        request: EgressRequest,
    ) -> impl Future<Output = Result<ApprovedAddr, EgressError>> + Send {
        self.inner.approve(request)
    }
}

pub(crate) struct MeteredStream<S> {
    inner: S,
    seat: Arc<Seat>,
    /// A request was begun and nothing has been read since.
    asking: bool,
}

impl<S: AsyncRead + Unpin> AsyncRead for MeteredStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let read = Pin::new(&mut self.inner).poll_read(cx, buf);
        if buf.filled().len() > before {
            self.asking = false;
        }
        read
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for MeteredStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if !self.asking {
            if !self.seat.may_ask() {
                return Poll::Ready(Err(io::Error::other(
                    "the login limit of the host is reached",
                )));
            }
            self.asking = true;
        }
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests;
