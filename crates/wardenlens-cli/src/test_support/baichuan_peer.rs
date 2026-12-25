//! The camera's side of a Baichuan session, built from the codec of `wardenlens-baichuan`
//! (`docs/protocols/baichuan.md` 3, 6.1, 7.2, 7.3, 7.7). Synthetic values only.

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use wardenlens_baichuan::{
    FrameParse, Header, LongClass, Nonce, Opened, Protection, Session, ShortClass, Stage, Tag,
    Variant, aes_key, parse_frame, password_digest, user_digest,
};

const NONCE: &str = "WLTESTNONCE00001";

/// AES, the level the driver asks for.
pub(crate) const AES: u8 = 0x12;
/// The fixed-key XOR: a downgrade.
pub(crate) const XOR: u8 = 0x01;

/// A request the camera read.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Request {
    pub(crate) id: u32,
    channel: u8,
    tag: Tag,
}

/// The camera's end of one connection.
pub(crate) struct Peer<S> {
    wire: S,
    level: u8,
    session: Session,
    buf: Vec<u8>,
}

fn xml(inner: &str) -> String {
    format!("<?xml version=\"1.0\" encoding=\"UTF-8\" ?>\n<body>\n{inner}</body>\n")
}

fn long(to: Request, status: u16, len: usize) -> Header {
    Header {
        msg_id: to.id,
        body_len: u32::try_from(len).unwrap(),
        channel: to.channel,
        tag: to.tag,
        variant: Variant::Long {
            class: LongClass::Camera,
            status,
            payload_offset: 0,
        },
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> Peer<S> {
    /// A camera that answers with encryption `level` and whose account has `password`.
    pub(crate) fn new(wire: S, level: u8, password: &str) -> Self {
        let session = if level == AES {
            let nonce = Nonce::new(NONCE).unwrap();
            Session::new(Protection::Aes).with_key(aes_key(&nonce, password))
        } else {
            Session::new(Protection::Xor)
        };
        Self {
            wire,
            level,
            session,
            buf: Vec::new(),
        }
    }

    /// The next request and its body, or `None` when the other side closed the connection.
    pub(crate) async fn read(&mut self) -> Option<(Request, String)> {
        loop {
            if let FrameParse::Frame { frame, consumed } =
                parse_frame(&self.buf, Stage::PostLogin).unwrap()
            {
                let request = Request {
                    id: frame.header.msg_id,
                    channel: frame.header.channel,
                    tag: frame.header.tag,
                };
                let Opened::Body(body) = frame.open(&self.session).unwrap() else {
                    panic!("message {} is outside the subset", request.id);
                };
                self.buf.drain(..consumed);
                return Some((request, String::from_utf8(body.payload).unwrap()));
            }
            let mut chunk = [0_u8; 1024];
            match self.wire.read(&mut chunk).await {
                Ok(n) if n > 0 => self.buf.extend_from_slice(&chunk[..n]),
                _ => return None,
            }
        }
    }

    async fn expect(&mut self, id: u32) -> (Request, String) {
        let (request, body) = self.read().await.expect("a request, not a close");
        assert_eq!(request.id, id);
        (request, body)
    }

    async fn send(&mut self, header: Header, body: &str) {
        let mut out = header.to_bytes();
        if !body.is_empty() {
            let cipher = self
                .session
                .cipher_for(header.msg_id, header.channel)
                .unwrap();
            out.extend(cipher.seal(body.as_bytes()).unwrap());
        }
        self.wire.write_all(&out).await.unwrap();
    }

    /// Answers the nonce request and reads the login, which must be the one of `user` and
    /// `password`. The login stays unanswered.
    pub(crate) async fn login_of(&mut self, user: &str, password: &str) -> Request {
        let (nonce, _) = self.expect(1).await;
        let body = xml(&format!(
            "<Encryption version=\"1.1\">\n<type>md5</type>\n<nonce>{NONCE}</nonce>\n</Encryption>\n"
        ));
        let header = Header {
            variant: Variant::Short {
                class: ShortClass::NonceReply,
                level: self.level,
                marker: 0xdd,
            },
            ..long(nonce, 0, body.len())
        };
        self.send(header, &body).await;
        let (login, body) = self.expect(1).await;
        let nonce = Nonce::new(NONCE).unwrap();
        assert!(body.contains(user_digest(user, &nonce).as_str()), "user");
        assert!(
            body.contains(password_digest(password, &nonce).as_str()),
            "password"
        );
        login
    }

    pub(crate) async fn refuse(&mut self, login: Request) {
        self.send(long(login, 401, 0), "").await;
    }

    pub(crate) async fn accept_login(&mut self, login: Request) {
        let body = xml("<DeviceInfo version=\"1.1\">\n</DeviceInfo>\n");
        self.send(long(login, 200, body.len()), &body).await;
    }

    /// Accepts the login and the subscription.
    pub(crate) async fn accept(&mut self, login: Request) {
        self.accept_login(login).await;
        let (subscribe, _) = self.expect(31).await;
        self.send(long(subscribe, 200, 0), "").await;
    }

    pub(crate) async fn motion(&mut self, on: bool) {
        let status = if on { "MD" } else { "none" };
        let body = xml(&format!(
            "<AlarmEventList version=\"1.1\">\n<AlarmEvent version=\"1.1\">\n<channelId>0</channelId>\n\
             <status>{status}</status>\n<AItype>none</AItype>\n<recording>0</recording>\n\
             <timeStamp>0</timeStamp>\n</AlarmEvent>\n</AlarmEventList>\n"
        ));
        let push = Request {
            id: 33,
            channel: 0,
            tag: Tag::default(),
        };
        self.send(long(push, 200, body.len()), &body).await;
    }
}
