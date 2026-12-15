//! The TLS side of the accept loop (ADR 0009 section 8.5, #295): the per-connection handshake and
//! the stream it yields. `wardenlens-tls` owns the rules (TLS 1.3 only, ALPN `h2` then
//! `http/1.1`, no client certificate, no 0-RTT); this only runs them under the accept loop's
//! bounds.

use std::io::{self, IoSlice};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use wardenlens_ingest::CancelToken;
use wardenlens_tls::{TlsAcceptor, TlsHandshakeError, TlsStream};

/// What the connection speaks, as ALPN decided it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Alpn {
    /// A plain listener: no negotiation; the limits decide (prior knowledge, ADR 0008).
    Unspecified,
    /// `http/1.1`, or no ALPN extension at all (a client that offered none speaks HTTP/1.1).
    Http1,
    /// `h2`.
    H2,
}

/// A connection's stream: plain, or after a completed TLS handshake.
pub(super) enum Served<S> {
    Plain(S),
    Tls(Box<TlsStream<S>>),
}

impl<S> Served<S> {
    /// The protocol ALPN chose; [`Alpn::Unspecified`] for a plain stream.
    pub(super) fn alpn(&self) -> Alpn {
        match self {
            Self::Plain(_) => Alpn::Unspecified,
            Self::Tls(tls) => match tls.alpn_protocol() {
                Some(b"h2") => Alpn::H2,
                _ => Alpn::Http1,
            },
        }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for Served<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for Served<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }

    /// Forwarded, not defaulted: hyper picks queued (vectored) or flat writes by this, and the
    /// default `false` would copy every body byte of a plain listener into one buffer.
    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_write_vectored(cx, bufs),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_write_vectored(cx, bufs),
        }
    }

    fn is_write_vectored(&self) -> bool {
        match self {
            Self::Plain(s) => s.is_write_vectored(),
            Self::Tls(s) => s.is_write_vectored(),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_flush(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Self::Tls(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

/// Why a connection did not get past the handshake (logged at `debug`: a scanner or a plain-HTTP
/// client on the TLS port is routine, and nothing here is secret).
#[derive(Debug, thiserror::Error)]
pub(super) enum Refused {
    /// The client did not finish the handshake within the header timeout (a stall, SEC-3).
    #[error("the handshake did not finish within the header timeout")]
    TimedOut,
    /// The service is stopping.
    #[error("the service is stopping")]
    Stopping,
    /// The handshake failed: not TLS at all (plain HTTP), no common group, a refusal, a reset.
    #[error("{0}")]
    Failed(#[from] TlsHandshakeError),
}

/// Runs the server handshake on `stream` within `within`, giving it up at once when `stop`
/// (the drain) is cancelled. The stream is dropped on every error: no byte of plain text is
/// ever written to it (the TLS library writes at most an alert).
pub(super) async fn handshake<S>(
    acceptor: &TlsAcceptor,
    stream: S,
    within: Duration,
    stop: &CancelToken,
) -> Result<Served<S>, Refused>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    tokio::select! {
        biased;
        () = stop.cancelled() => Err(Refused::Stopping),
        done = tokio::time::timeout(within, acceptor.accept(stream)) => match done {
            Err(_elapsed) => Err(Refused::TimedOut),
            Ok(Err(e)) => Err(Refused::Failed(e)),
            Ok(Ok(tls)) => Ok(Served::Tls(Box::new(tls))),
        },
    }
}
