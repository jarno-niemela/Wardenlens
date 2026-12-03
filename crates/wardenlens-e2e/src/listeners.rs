//! Loopback listeners the planted tests aim the page at, and the plain-HTTP page server of planted test
//! (b). **Never a real foreign host**: "foreign" is a stand-in listener on `127.0.0.2`, which the resolver
//! rule refuses (`MAP * ~NOTFOUND , EXCLUDE 127.0.0.1`) and which therefore receives nothing unless a
//! layer failed.

use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, UdpSocket};
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::task::{JoinHandle, JoinSet};

use crate::error::Error;

/// The address of a "foreign host": another loopback address, not the one the page's origin is on.
pub const FOREIGN: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 2);

fn bind_error(what: &'static str) -> impl FnOnce(std::io::Error) -> Error {
    move |source| Error::Server { what, source }
}

/// A TCP listener that counts the connections it is offered. Nothing is read or written: a connection is
/// counted and closed. The count is taken by draining the listener's backlog on the calling thread, so it
/// is exact and needs no task and no sleeping.
#[derive(Debug)]
pub struct TcpRecorder {
    listener: TcpListener,
    seen: AtomicUsize,
}

impl TcpRecorder {
    /// Listens on `ip:0`.
    ///
    /// # Errors
    ///
    /// [`Error::Server`] when the address cannot be bound.
    pub fn bind(ip: Ipv4Addr) -> Result<Self, Error> {
        let listener =
            TcpListener::bind((ip, 0)).map_err(bind_error("binding a recording TCP listener"))?;
        listener
            .set_nonblocking(true)
            .map_err(bind_error("making the recording listener non-blocking"))?;
        Ok(Self {
            listener,
            seen: AtomicUsize::new(0),
        })
    }

    /// The listening port.
    ///
    /// # Errors
    ///
    /// [`Error::Server`] when the address cannot be read.
    pub fn port(&self) -> Result<u16, Error> {
        self.listener
            .local_addr()
            .map(|a| a.port())
            .map_err(bind_error("reading the recording listener's address"))
    }

    /// How many connections have been made to it so far (every one is counted once).
    #[must_use]
    pub fn connections(&self) -> usize {
        loop {
            match self.listener.accept() {
                Ok((_stream, _peer)) => {
                    self.seen.fetch_add(1, Ordering::SeqCst);
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                // `WouldBlock`: the backlog is empty. Any other error ends the count too.
                Err(_) => return self.seen.load(Ordering::SeqCst),
            }
        }
    }
}

/// A UDP socket that counts the datagrams it receives (the STUN and ICE traffic of planted tests (g) and
/// (h)), drained on the calling thread like [`TcpRecorder`].
#[derive(Debug)]
pub struct UdpRecorder {
    socket: UdpSocket,
    seen: AtomicUsize,
}

impl UdpRecorder {
    /// Binds `ip:0`.
    ///
    /// # Errors
    ///
    /// [`Error::Server`] when the address cannot be bound.
    pub fn bind(ip: Ipv4Addr) -> Result<Self, Error> {
        let socket =
            UdpSocket::bind((ip, 0)).map_err(bind_error("binding a recording UDP socket"))?;
        socket
            .set_nonblocking(true)
            .map_err(bind_error("making the recording socket non-blocking"))?;
        Ok(Self {
            socket,
            seen: AtomicUsize::new(0),
        })
    }

    /// The bound port.
    ///
    /// # Errors
    ///
    /// [`Error::Server`] when the address cannot be read.
    pub fn port(&self) -> Result<u16, Error> {
        self.socket
            .local_addr()
            .map(|a| a.port())
            .map_err(bind_error("reading the recording socket's address"))
    }

    /// How many datagrams have arrived so far.
    #[must_use]
    pub fn datagrams(&self) -> usize {
        let mut buf = [0_u8; 2048];
        loop {
            match self.socket.recv_from(&mut buf) {
                Ok(_) => {
                    self.seen.fetch_add(1, Ordering::SeqCst);
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return self.seen.load(Ordering::SeqCst),
            }
        }
    }
}

/// The longest request head read by [`PlainPage`].
const MAX_HEAD: usize = 16 * 1024;

/// A plain HTTP server for one page **without a CSP**: planted test (b) serves a page that opens a
/// WebSocket to another loopback port from here, to show that without the production CSP the socket is
/// created, reported by `webSocketCreated`, and fails the test. `/` answers the page; every other path
/// answers `404`. It dies with the value.
#[derive(Debug)]
pub struct PlainPage {
    addr: SocketAddr,
    task: JoinHandle<()>,
}

impl PlainPage {
    /// Serves `html` at `/` on `127.0.0.1:0`.
    ///
    /// # Errors
    ///
    /// [`Error::Server`] when the listener cannot be bound.
    pub async fn start(html: &str) -> Result<Self, Error> {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(bind_error("binding the plain page listener"))?;
        let addr = listener
            .local_addr()
            .map_err(bind_error("reading the plain page address"))?;
        let html = html.to_owned();
        let task = tokio::spawn(async move {
            // The set aborts every connection task when this one is aborted: Chrome opens idle
            // speculative connections, so a connection must never hold up the next accept.
            let mut connections = JoinSet::new();
            while let Ok((stream, _peer)) = listener.accept().await {
                let html = html.clone();
                connections.spawn(answer(stream, html));
            }
        });
        Ok(Self { addr, task })
    }

    /// The listening port.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// `http://127.0.0.1:<port>/`.
    #[must_use]
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/", self.addr.port())
    }
}

impl Drop for PlainPage {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The path of a request head's first line; `None` for anything that is not `GET <path> HTTP/1.x`.
pub(crate) fn request_path(head: &[u8]) -> Option<&str> {
    let line_end = head.windows(2).position(|w| w == b"\r\n")?;
    let line = std::str::from_utf8(head.get(..line_end)?).ok()?;
    let mut parts = line.split(' ');
    let (method, path, version) = (parts.next()?, parts.next()?, parts.next()?);
    (method == "GET" && version.starts_with("HTTP/1.") && parts.next().is_none()).then_some(path)
}

async fn answer(mut stream: tokio::net::TcpStream, html: String) {
    let mut head = Vec::new();
    let mut chunk = [0_u8; 1024];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") && head.len() < MAX_HEAD {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(n) => head.extend_from_slice(chunk.get(..n).unwrap_or_default()),
        }
    }
    let reply = if request_path(&head) == Some("/") {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
            html.len()
        )
    } else {
        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()
    };
    // The client may have gone away already.
    let _written = stream.write_all(reply.as_bytes()).await;
    let _flushed = stream.shutdown().await;
}

#[cfg(test)]
#[path = "listeners_tests.rs"]
mod tests;
