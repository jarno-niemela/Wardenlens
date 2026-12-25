//! The camera's side of a Dahua `eventManager` session as raw HTTP (`docs/protocols/dahua-cgi.md`
//! 2.1, 3.1, 4.1 to 4.3, 5.1, 10.1, 10.4). Synthetic values only.

use std::fmt::Write as _;

use sha2::Digest as _;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const URI: &str = "/cgi-bin/eventManager.cgi?action=attach&codes=[All]";
const REALM: &str = "Login to device";
const NONCE: &str = "1234567890";
const NEXT_NONCE: &str = "1234567891";

/// The camera's end of one connection.
pub(crate) struct Peer<S> {
    wire: S,
    buf: Vec<u8>,
    /// The nonce of the latest challenge.
    nonce: &'static str,
}

fn sha256(text: &str) -> String {
    let mut hex = String::new();
    for b in sha2::Sha256::digest(text) {
        write!(hex, "{b:02x}").unwrap();
    }
    hex
}

impl<S: AsyncRead + AsyncWrite + Unpin> Peer<S> {
    pub(crate) fn new(wire: S) -> Self {
        Self {
            wire,
            buf: Vec::new(),
            nonce: NONCE,
        }
    }

    /// The next request, or `None` when the other side closed the connection.
    pub(crate) async fn read(&mut self) -> Option<String> {
        loop {
            if let Some(end) = self.buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = self.buf.drain(..end.saturating_add(4)).collect();
                return Some(String::from_utf8(head).unwrap());
            }
            let mut chunk = [0_u8; 1024];
            match self.wire.read(&mut chunk).await {
                Ok(n) if n > 0 => self.buf.extend_from_slice(&chunk[..n]),
                _ => return None,
            }
        }
    }

    async fn send(&mut self, text: &str) {
        self.wire.write_all(text.as_bytes()).await.unwrap();
    }

    /// Answers the first request, which must carry no credential, with `challenge`.
    async fn challenge(&mut self, challenge: &str) {
        let asked = self.read().await.expect("a request, not a close");
        assert!(asked.starts_with(&format!("GET {URI} HTTP/1.1\r\n")));
        assert_eq!(authorization(&asked), None);
        self.send(&format!(
            "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: {challenge}\r\nContent-Length: 0\r\n\r\n"
        ))
        .await;
    }

    /// Asks for Digest and reads the login, which must be the one of `user` and `password`. The
    /// login stays unanswered.
    pub(crate) async fn login_of(&mut self, user: &str, password: &str) {
        self.ask_for_digest().await;
        self.read_login_of(user, password).await;
    }

    pub(crate) async fn ask_for_digest(&mut self) {
        self.challenge(&format!(
            "Digest realm=\"{REALM}\", qop=\"auth\", algorithm=SHA-256, nonce=\"{NONCE}\""
        ))
        .await;
    }

    /// Reads the login, which comes on a connection of its own once the camera has left one
    /// unanswered.
    pub(crate) async fn read_login_of(&mut self, user: &str, password: &str) {
        assert!(self.login_or_close(user, password).await, "a login");
    }

    /// As [`Self::read_login_of`]; `false` when the other side closed the connection instead.
    pub(crate) async fn login_or_close(&mut self, user: &str, password: &str) -> bool {
        let Some(login) = self.read().await else {
            return false;
        };
        let answer = authorization(&login).expect("a credential");
        let param = |name: &str| {
            let rest = answer.strip_prefix("Digest ").unwrap();
            rest.split(", ")
                .find_map(|p| p.split_once('=').filter(|(n, _)| *n == name))
                .map(|(_, v)| v.trim_matches('"').to_owned())
                .unwrap()
        };
        assert_eq!(param("username"), user);
        let secret = sha256(&format!("{user}:{REALM}:{password}"));
        let request = sha256(&format!("GET:{URI}"));
        let (nc, cnonce) = (param("nc"), param("cnonce"));
        let want = sha256(&format!(
            "{secret}:{}:{nc}:{cnonce}:auth:{request}",
            self.nonce
        ));
        assert_eq!(param("response"), want, "password");
        true
    }

    /// Asks for Basic, like old firmware; the credential that is sent then, if any.
    pub(crate) async fn basic_login(&mut self) -> Option<String> {
        self.challenge("Basic realm=\"Device_CGI\"").await;
        self.read().await.as_deref().and_then(authorization)
    }

    /// Answers a login with another nonce, because the first one is too old.
    pub(crate) async fn call_stale(&mut self) {
        self.nonce = NEXT_NONCE;
        self.send(&format!(
            "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Digest realm=\"{REALM}\", qop=\"auth\", \
             algorithm=SHA-256, stale=true, nonce=\"{NEXT_NONCE}\"\r\nContent-Length: 0\r\n\r\n"
        ))
        .await;
    }

    pub(crate) async fn refuse(&mut self) {
        self.send("HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n")
            .await;
    }

    /// Accepts the login: the event stream begins.
    pub(crate) async fn accept(&mut self) {
        self.send(
            "HTTP/1.1 200 OK\r\nConnection: close\r\n\
             Content-Type: multipart/x-mixed-replace; boundary=myboundary\r\n\r\n",
        )
        .await;
    }

    /// The start or the stop of a motion on the channel `index`.
    pub(crate) async fn motion(&mut self, on: bool, index: u32) {
        let action = if on { "Start" } else { "Stop" };
        let body = format!("Code=VideoMotion;action={action};index={index}");
        self.send(&format!(
            "--myboundary\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{body}\r\n",
            body.len()
        ))
        .await;
    }
}

fn authorization(request: &str) -> Option<String> {
    request.lines().find_map(|l| {
        let (name, value) = l.split_once(": ")?;
        name.eq_ignore_ascii_case("authorization")
            .then(|| value.to_owned())
    })
}
