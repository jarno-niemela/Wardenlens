//! Test support shared by the crate's unit tests: a fake Chrome on a pair of pipes.

use std::io::{BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{Value, json};

use crate::cdp::{Cdp, Config, MAX_FRAME, read_frame};
use crate::diag::Diagnostics;

/// Writes a program that a test then runs (mode 0755). A child writes it: a descriptor of this process that is open for writing
/// could be inherited by the fork of a sibling test, and the start then fails with "Text file busy" (#697).
pub(crate) fn write_executable(path: &Path, contents: impl AsRef<[u8]>) {
    let mut writer = Command::new("/bin/sh")
        .args(["-c", r#"cat > "$1" && chmod 755 -- "$1""#, "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    writer
        .stdin
        .take()
        .unwrap()
        .write_all(contents.as_ref())
        .unwrap();
    assert!(
        writer.wait().unwrap().success(),
        "cannot write {}",
        path.display()
    );
}

/// A peer that answers each command with what `responder` returns (replies and events, in order).
pub(crate) fn fake_peer(
    responder: impl FnMut(&Value) -> Vec<Value> + Send + 'static,
) -> (Cdp, JoinHandle<()>) {
    fake_peer_with(Arc::new(Diagnostics::new()), responder)
}

/// [`fake_peer`] with the diagnostics the client reports from.
pub(crate) fn fake_peer_with(
    diag: Arc<Diagnostics>,
    responder: impl FnMut(&Value) -> Vec<Value> + Send + 'static,
) -> (Cdp, JoinHandle<()>) {
    let (cdp, peer) = scripted_peer_with(diag, responder);
    (cdp, peer.thread)
}

/// A fake Chrome the test can also push frames into at any time, and whose received commands it can read.
pub(crate) struct Peer {
    writer: Arc<Mutex<std::io::PipeWriter>>,
    seen: Arc<Mutex<Vec<Value>>>,
    thread: JoinHandle<()>,
    /// One message per command received, after it is in `seen`.
    wake: tokio::sync::mpsc::UnboundedReceiver<()>,
}

/// The generous hang guard of every wait of the test kit (TEST-5 (a)).
const GUARD: Duration = Duration::from_secs(30);

impl Peer {
    /// Sends one frame (an event, or an answer to a command the responder left open) to the client.
    pub(crate) fn push(&self, frame: &Value) {
        let mut bytes = frame.to_string().into_bytes();
        bytes.push(0);
        let mut w = self
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A client that has gone away is the test's business, not an error of the peer.
        let _written = w.write_all(&bytes);
    }

    /// Every command received so far, in order.
    pub(crate) fn commands(&self) -> Vec<Value> {
        self.seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The commands of one method, in order.
    pub(crate) fn commands_of(&self, method: &str) -> Vec<Value> {
        self.commands()
            .into_iter()
            .filter(|c| c["method"] == method)
            .collect()
    }

    /// Waits until at least `n` commands of `method` have been received, and returns them. No sleeping:
    /// the peer thread wakes the waiter for every command; the only time bound is the hang guard.
    pub(crate) async fn expect(&mut self, method: &str, n: usize) -> Vec<Value> {
        let wait = async {
            loop {
                let got = self.commands_of(method);
                if got.len() >= n {
                    return got;
                }
                if self.wake.recv().await.is_none() {
                    return got;
                }
            }
        };
        tokio::time::timeout(GUARD, wait)
            .await
            .unwrap_or_else(|_| panic!("{n} x {method} were not received within the hang guard"))
    }

    /// Ends the connection and joins the peer thread.
    pub(crate) fn finish(self, cdp: &Cdp) {
        cdp.shutdown();
        self.thread.join().unwrap();
    }
}

/// [`fake_peer`] with a handle for pushing frames and reading the commands received.
pub(crate) fn scripted_peer(
    responder: impl FnMut(&Value) -> Vec<Value> + Send + 'static,
) -> (Cdp, Peer) {
    scripted_peer_with(Arc::new(Diagnostics::new()), responder)
}

fn scripted_peer_with(
    diag: Arc<Diagnostics>,
    mut responder: impl FnMut(&Value) -> Vec<Value> + Send + 'static,
) -> (Cdp, Peer) {
    let (client_reader, peer_writer) = std::io::pipe().unwrap();
    let (peer_reader, client_writer) = std::io::pipe().unwrap();
    let config = Config {
        exit_grace: Duration::ZERO,
        ..Config::default()
    };
    let (cdp, _threads) =
        Cdp::start(client_reader, client_writer, diag, config, Box::new(|| {})).unwrap();
    let writer = Arc::new(Mutex::new(peer_writer));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (w, s) = (writer.clone(), seen.clone());
    let (wake_tx, wake) = tokio::sync::mpsc::unbounded_channel();
    let thread = std::thread::spawn(move || {
        let mut reader = BufReader::new(peer_reader);
        while let Ok(Some(frame)) = read_frame(&mut reader, MAX_FRAME) {
            let cmd: Value = serde_json::from_slice(&frame).unwrap();
            s.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(cmd.clone());
            // The waiter may be gone already.
            let _woken = wake_tx.send(());
            for reply in responder(&cmd) {
                let mut bytes = reply.to_string().into_bytes();
                bytes.push(0);
                let mut w = w.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if w.write_all(&bytes).is_err() {
                    return;
                }
            }
        }
    });
    (
        cdp,
        Peer {
            writer,
            seen,
            thread,
            wake,
        },
    )
}

/// Ends the connection and joins a [`fake_peer`] thread.
pub(crate) fn done(cdp: &Cdp, peer: JoinHandle<()>) {
    cdp.shutdown(); // releases the writer thread, so the peer reads EOF and ends
    peer.join().unwrap();
}

/// The success answer to `cmd`.
pub(crate) fn ok(cmd: &Value, result: &Value) -> Value {
    json!({"id": cmd["id"], "result": result})
}

/// One HTTP/1.1 reply.
#[derive(Debug)]
pub(crate) struct Reply {
    pub(crate) status: u16,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

impl Reply {
    /// The value of the first header called `name` (case-insensitive).
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub(crate) fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// Sends one request over a fresh connection (`Connection: close`) and reads the reply to its end.
pub(crate) async fn http(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Reply {
    use std::fmt::Write as _;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let work = async {
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
        for (k, v) in headers {
            write!(req, "{k}: {v}\r\n").unwrap();
        }
        if !body.is_empty() {
            write!(req, "Content-Length: {}\r\n", body.len()).unwrap();
        }
        req.push_str("\r\n");
        stream.write_all(req.as_bytes()).await.unwrap();
        stream.write_all(body).await.unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        raw
    };
    let raw = tokio::time::timeout(GUARD, work)
        .await
        .expect("no HTTP reply within the hang guard");
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("no end of headers");
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let mut lines = head.lines();
    let status = lines
        .next()
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect();
    Reply {
        status,
        headers,
        body: raw[split + 4..].to_vec(),
    }
}
