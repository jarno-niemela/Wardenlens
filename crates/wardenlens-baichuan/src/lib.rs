//! Baichuan client (Reolink "media port", TCP 9000): the codec (frame header, body ciphers, login
//! digest, typed XML bodies; pure, no I/O, no clock, no randomness) and [`BaichuanSource`], the
//! motion event source over an injected connector and clocks (ADR 0012 5.1). The crate opens no
//! socket itself.
//!
//! The protocol facts are in `docs/protocols/baichuan.md` (the note); this crate was written from
//! that note alone (ADR 0012 5.1). Section numbers in the rustdoc refer to the note. What the
//! crate implements is in `docs/drivers/wardenlens-baichuan.md`.
//!
//! # Hostile input (SEC-2, SEC-3)
//!
//! * [`parse_frame`] validates the header before waiting for the body: magic, class, `body_len`
//!   against the cap of the [`Stage`] ([`MAX_BODY_PRE_LOGIN`], [`MAX_BODY_POST_LOGIN`]) and
//!   `payload_offset` against `body_len`. The `total` it asks for never exceeds the header plus
//!   the cap. No allocation is proportional to an unchecked number.
//! * A message id outside the subset is framed and then skipped: [`Frame::open`] returns
//!   [`Opened::Skipped`] without decrypting the body.
//! * XML is bounded by [`xml`] limits (depth 64, 4,096 elements, 4,096 text bytes, 256 attribute
//!   bytes, no DOCTYPE). Unknown elements are ignored and counted, never fatal.
//! * No error or `Debug` output holds a password, digest, nonce or key (SEC-6, ERR-5).
//!
//! # Choices the codec leaves to the session layer
//!
//! Where the note records a disagreement between sources the codec keeps the raw value and takes
//! the choice as a parameter (what [`BaichuanSource`] chose is in the driver doc): bytes 13 to 15 ([`Tag`], note 3.3, Q1), the channel byte
//! (`channel` of [`encode_request`], note 3.3, Q3), reply level `03` ([`Level03Policy`], note 5.1,
//! Q2), the statuses that mean a refused login ([`classify_login_status`], note 3.4, Q4) and the
//! form of message 36 ([`SetPortsForm`], note 7.5).

mod alarm;
mod body;
mod cipher;
mod counters;
mod extension;
mod frame;
mod handshake;
mod header;
mod link;
mod login;
mod logins;
mod motion;
mod ports;
mod request;
mod session_error;
mod source;
pub mod xml;

pub use alarm::{
    AiToken, AlarmEvent, AlarmEvents, MAX_EVENTS, MAX_TOKEN_BYTES, MAX_TOKENS, StatusToken,
    parse_alarm_events,
};
pub use body::BodyError;
pub use cipher::{AesKey, BodyCipher, CipherError, Level03Policy, Protection, Session};
pub use counters::BaichuanCounters;
pub use extension::{Extension, LinkType, parse_extension, parse_link_type};
pub use frame::{Frame, FrameParse, MsgId, OpenBody, Opened, parse_frame, parse_frame_final};
pub use handshake::{Encryption, REPLY_TIMEOUT, REQUESTED_LEVEL};
pub use header::{
    Header, HeaderError, HeaderParse, LONG_HEADER_LEN, LongClass, MAGIC, MAX_BODY_POST_LOGIN,
    MAX_BODY_PRE_LOGIN, SHORT_HEADER_LEN, ShortClass, Stage, Tag, Variant, parse_header,
};
pub use link::{MAX_FRAMES_PER_SECOND, WRITE_TIMEOUT};
pub use login::{
    DEFAULT_REFUSAL_STATUSES, LoginDigest, LoginReply, LoginStatus, Nonce, aes_key,
    classify_login_status, login_body, parse_login_reply, parse_nonce_reply, password_digest,
    user_digest,
};
pub use logins::{
    LOGIN_WINDOW, MAX_LOGINS_PER_WINDOW, MAX_QUICK_UNCONFIRMED_LOGINS, UNCONFIRMED_LOGIN_WAIT,
};
pub use ports::{
    ServiceEntry, ServiceKind, ServicePorts, SetPortsForm, parse_service_ports, set_ports_body,
};
pub use request::{EncodeError, MAX_OUTGOING_MESSAGE, Request, encode_request};
pub use session_error::{SessionError, Step};
pub use source::{
    BaichuanSource, CLOSE_TIMEOUT, CONNECT_TIMEOUT, IDLE_BEFORE_KEEP_ALIVE,
    KEEP_ALIVE_REPLY_TIMEOUT, Target,
};
