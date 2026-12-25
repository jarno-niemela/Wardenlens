//! One HTTP/1.1 connection over the connector's stream, driven by its caller: nothing is spawned,
//! pooled or redirected.

use std::future::poll_fn;
use std::io;
use std::pin::{Pin, pin};

use http_body_util::{BodyExt as _, Empty};
use hyper::body::{Bytes, Incoming};
use hyper::client::conn::http1::{Builder, Connection, SendRequest};
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::session_error::SessionError;

/// Largest response head, in bytes: also the size of the read buffer (ADR 0012 5.2 gives a part's
/// header block the same).
pub const MAX_HEAD_BYTES: usize = 8 * 1024;
/// Most headers of a response (our choice).
pub const MAX_HEAD_HEADERS: usize = 64;
/// Most body bytes of a 401 that are read to use the connection again (our choice).
const MAX_SKIPPED_BODY: usize = 8 * 1024;

type Driver<S> = Pin<Box<Connection<TokioIo<S>, Empty<Bytes>>>>;

/// The two halves of a hyper connection. The driver does the reading and writing, so it is polled
/// with every wait; it is gone once the connection has closed.
pub(crate) struct Http<S: AsyncRead + AsyncWrite + Unpin> {
    driver: Option<Driver<S>>,
    sender: SendRequest<Empty<Bytes>>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Http<S> {
    pub(crate) async fn new(stream: S) -> Result<Self, SessionError> {
        let (sender, driver) = Builder::new()
            .max_buf_size(MAX_HEAD_BYTES)
            .max_headers(MAX_HEAD_HEADERS)
            .handshake(TokioIo::new(stream))
            .await
            .map_err(|e| cause(&e))?;
        Ok(Self {
            driver: Some(Box::pin(driver)),
            sender,
        })
    }

    /// Sends `request` and waits for the head of the response.
    pub(crate) async fn send(
        &mut self,
        request: Request<Empty<Bytes>>,
    ) -> Result<Response<Incoming>, SessionError> {
        drive(&mut self.driver, self.sender.send_request(request))
            .await
            .map_err(|e| cause(&e))
    }

    /// The next piece of the body, at most [`MAX_HEAD_BYTES`]; empty for trailers. Dropping the
    /// future loses nothing.
    pub(crate) async fn read(&mut self, body: &mut Incoming) -> Result<Bytes, SessionError> {
        match drive(&mut self.driver, body.frame()).await {
            Some(Ok(frame)) => Ok(frame.into_data().unwrap_or_default()),
            Some(Err(e)) => Err(cause(&e)),
            None => Err(SessionError::PeerClosed),
        }
    }

    /// Reads the rest of a response nobody needs. `true` when the connection takes another
    /// request.
    pub(crate) async fn skip(&mut self, mut body: Incoming) -> bool {
        let mut left = MAX_SKIPPED_BODY;
        loop {
            match drive(&mut self.driver, body.frame()).await {
                Some(Ok(frame)) => {
                    let len = frame.data_ref().map_or(0, Bytes::len);
                    let Some(rest) = left.checked_sub(len) else {
                        return false;
                    };
                    left = rest;
                }
                Some(Err(_)) => return false,
                None => break,
            }
        }
        drive(&mut self.driver, self.sender.ready()).await.is_ok()
    }
}

/// Polls the connection, then `work`, until `work` is done.
async fn drive<S, F>(driver: &mut Option<Driver<S>>, work: F) -> F::Output
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: Future,
{
    let mut work = pin!(work);
    poll_fn(|cx| {
        if let Some(d) = driver.as_mut()
            && d.as_mut().poll(cx).is_ready()
        {
            // Its error, if any, also reaches whoever waits for the response or the body.
            *driver = None;
        }
        work.as_mut().poll(cx)
    })
    .await
}

/// The observed cause of a hyper error. hyper's own text is not passed on.
fn cause(e: &hyper::Error) -> SessionError {
    if e.is_parse() {
        SessionError::BadResponse
    } else if e.is_incomplete_message() || e.is_canceled() || e.is_closed() {
        SessionError::PeerClosed
    } else {
        std::error::Error::source(e)
            .and_then(|s| s.downcast_ref::<io::Error>())
            .map_or(SessionError::BadResponse, |io| SessionError::Io(io.kind()))
    }
}
