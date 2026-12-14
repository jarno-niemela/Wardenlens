//! The opaque TLS stream: any `AsyncRead + AsyncWrite + Unpin` stream wrapped after a completed handshake.

use std::io::{self, IoSlice};
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use crate::KxGroup;

/// A TLS stream over `S`, server or client side. It is itself `AsyncRead + AsyncWrite` and reports the negotiated
/// key-exchange group and ALPN protocol. It names no rustls type.
#[derive(Debug)]
pub struct TlsStream<S> {
    inner: tokio_rustls::TlsStream<S>,
}

impl<S> TlsStream<S> {
    pub(crate) fn new(inner: tokio_rustls::TlsStream<S>) -> Self {
        Self { inner }
    }

    /// The key-exchange group negotiated on this connection.
    #[must_use]
    pub fn negotiated_group(&self) -> Option<KxGroup> {
        let group = match &self.inner {
            tokio_rustls::TlsStream::Client(s) => s.get_ref().1.negotiated_key_exchange_group(),
            tokio_rustls::TlsStream::Server(s) => s.get_ref().1.negotiated_key_exchange_group(),
        };
        group.map(|g| KxGroup::from_named(g.name()))
    }

    /// The ALPN protocol both sides agreed on (`h2` or `http/1.1`), if any.
    #[must_use]
    pub fn alpn_protocol(&self) -> Option<&[u8]> {
        match &self.inner {
            tokio_rustls::TlsStream::Client(s) => s.get_ref().1.alpn_protocol(),
            tokio_rustls::TlsStream::Server(s) => s.get_ref().1.alpn_protocol(),
        }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for TlsStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for TlsStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
    }

    /// What the underlying TLS stream reports (tokio-rustls: whether rustls's writer takes vectored writes).
    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}
