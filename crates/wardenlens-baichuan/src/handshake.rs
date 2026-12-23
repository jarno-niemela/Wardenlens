//! From an open connection to a live subscription: nonce, login, subscribe (note 6.1, 7.2).
//!
//! The login request is sent at most once per connection, and never after a refusal: any reply
//! to it but a 24-byte header with status 200 ends the source (ADR 0012 5.1 and 5.4; see
//! `judge`). How often it is sent across connections is bounded by [`crate::logins`]. Every wait
//! has one absolute deadline, so a peer that sends bytes, or whole frames that are not the reply,
//! does not extend it.

use secrecy::ExposeSecret as _;
use tokio::io::{AsyncRead, AsyncWrite};
use wardenlens_core::camera::Credential;
use wardenlens_core::connection::FailureKind;
use wardenlens_core::time::{Clock, DurationMs, MonotonicClock};
use zeroize::{Zeroize as _, Zeroizing};

use crate::cipher::{Level03Policy, Protection, Session};
use crate::counters::BaichuanCounters;
use crate::frame::{Frame, MsgId, Opened};
use crate::header::{Front, ShortClass, Tag, Variant};
use crate::link::{Clocks, Link, Stamp, Taken, WRITE_TIMEOUT, reply_id};
use crate::login::{
    DEFAULT_REFUSAL_STATUSES, LoginStatus, Nonce, aes_key, classify_login_status,
    parse_nonce_reply, password_digest, user_digest,
};
use crate::logins::Logins;
use crate::motion::motion_level;
use crate::request::Request;
use crate::session_error::{SessionError, Step};

/// How long the camera has to answer the nonce request, the login and the subscription, each
/// (ADR 0012 5.1: login reply 10 s, operation reply 10 s).
pub const REPLY_TIMEOUT: DurationMs = DurationMs::from_secs(10);
/// Longest the one read after a failed login write waits (our choice): it is for an answer that
/// has already arrived, and a socket may need a moment to say so.
const LATE_ANSWER_TIMEOUT: DurationMs = DurationMs::from_millis(100);
/// The encryption level asked for: AES (note 5.1).
pub const REQUESTED_LEVEL: u8 = 0x12;

/// The encryption level asked for and the one the camera chose (note 5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Encryption {
    /// The level byte of the nonce request.
    pub requested: u8,
    /// The level byte of the nonce reply, as received; it may be one the source refuses.
    pub received: u8,
}

impl Encryption {
    /// The camera (or someone who altered its reply) chose less than AES: no encryption (`00`)
    /// or the public-key XOR (`01`). Level `02` is AES like the `12` asked for.
    #[must_use]
    pub fn is_downgrade(self) -> bool {
        matches!(self.received, 0x00 | 0x01)
    }
}

/// The credential of one attempt; the user name is wiped too (the password wipes itself).
pub(crate) struct Login(pub(crate) Credential);

impl Drop for Login {
    fn drop(&mut self) {
        self.0.user.zeroize();
    }
}

/// A subscribed connection.
pub(crate) struct Subscribed<S> {
    pub(crate) link: Link<S>,
    pub(crate) session: Session,
    pub(crate) early: Early,
}

/// What the camera pushed before it answered the subscription: the first motion, which must not
/// vanish behind a later stop, and the latest level. A bounded summary, not a queue.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Early {
    pub(crate) first_active: Option<Stamp>,
    pub(crate) last: Option<(bool, Stamp)>,
}

impl Early {
    fn note(&mut self, level: bool, at: Stamp) {
        if level {
            self.first_active.get_or_insert(at);
        }
        self.last = Some((level, at));
    }
}

/// What a session writes down as it goes, kept across connections.
pub(crate) struct Record<'a> {
    pub(crate) counters: &'a mut BaichuanCounters,
    pub(crate) encryption: &'a mut Option<Encryption>,
    pub(crate) logins: &'a mut Logins,
}

/// Runs the handshake. Dropping `link` on an error closes the connection.
pub(crate) async fn run<S, W, M>(
    mut link: Link<S>,
    login: Login,
    channel: u16,
    clocks: &Clocks<W, M>,
    record: Record<'_>,
) -> Result<Subscribed<S>, SessionError>
where
    S: AsyncRead + AsyncWrite + Unpin,
    W: Clock,
    M: MonotonicClock,
{
    let Record {
        counters,
        encryption,
        logins,
    } = record;
    let (protection, nonce) = nonce(&mut link, clocks, counters, encryption).await?;
    let (session, request) = login_request(&login, protection, &nonce);
    // The credential is not needed again: wipe it before the next await.
    drop(login);
    authenticate(&mut link, request, &session, clocks, counters, logins).await?;
    link.logged_in();
    let early = subscribe(&mut link, &session, channel, clocks, counters).await?;
    Ok(Subscribed {
        link,
        session,
        early,
    })
}

/// Waits for the frame `read` accepts (`Some`), skipping the others, until one deadline.
async fn wait_for<S, W, M, R>(
    link: &mut Link<S>,
    clocks: &Clocks<W, M>,
    counters: &mut BaichuanCounters,
    step: Step,
    mut read: impl FnMut(&Frame<'_>, Stamp, &mut BaichuanCounters) -> Result<Option<R>, SessionError>,
) -> Result<R, SessionError>
where
    S: AsyncRead + AsyncWrite + Unpin,
    W: Clock,
    M: MonotonicClock,
{
    let deadline = clocks.now().saturating_add(REPLY_TIMEOUT);
    loop {
        match link.take(counters, &mut read)? {
            Taken::Frame(found) => {
                if let Some(r) = found? {
                    return Ok(r);
                }
            }
            Taken::Dropped => {}
            Taken::NeedMore => link.fill_until(clocks, deadline, step).await?,
        }
    }
}

/// The status of a 24-byte-header reply.
pub(crate) fn status(frame: &Frame<'_>) -> Result<u16, SessionError> {
    match frame.header.variant {
        Variant::Long { status, .. } => Ok(status),
        Variant::Short { .. } => Err(SessionError::UnexpectedReply(frame.header.msg_id)),
    }
}

/// [`SessionError::Rejected`] unless the reply's status is 200.
pub(crate) fn accepted(frame: &Frame<'_>) -> Result<(), SessionError> {
    match status(frame)? {
        200 => Ok(()),
        status => Err(SessionError::Rejected {
            message: frame.header.msg_id,
            status,
        }),
    }
}

async fn nonce<S, W, M>(
    link: &mut Link<S>,
    clocks: &Clocks<W, M>,
    counters: &mut BaichuanCounters,
    encryption: &mut Option<Encryption>,
) -> Result<(Protection, Nonce), SessionError>
where
    S: AsyncRead + AsyncWrite + Unpin,
    W: Clock,
    M: MonotonicClock,
{
    let request = Request::NonceRequest {
        level: REQUESTED_LEVEL,
    };
    let tag = link
        .send(&request, &Session::new(Protection::None), WRITE_TIMEOUT)
        .await?;
    wait_for(
        link,
        clocks,
        counters,
        Step::NonceReply,
        |frame, _, counters| {
            if frame.header.reply_id() != reply_id(MsgId::Login, tag) {
                counters.skip(frame);
                return Ok(None);
            }
            let Variant::Short {
                class: ShortClass::NonceReply,
                level,
                ..
            } = frame.header.variant
            else {
                // No credential has been sent, so a status here is not a refused login.
                return Err(SessionError::UnexpectedReply(frame.header.msg_id));
            };
            let chosen = Encryption {
                requested: REQUESTED_LEVEL,
                received: level,
            };
            *encryption = Some(chosen);
            let protection = Protection::from_level(level, Level03Policy::Reject)?;
            if chosen.is_downgrade() {
                counters.downgraded_logins = counters.downgraded_logins.saturating_add(1);
            }
            let Opened::Body(body) = frame.open(&Session::new(protection))? else {
                return Err(SessionError::UnexpectedReply(frame.header.msg_id));
            };
            let payload = Zeroizing::new(body.payload);
            Ok(Some((protection, parse_nonce_reply(&payload)?)))
        },
    )
    .await
}

/// The session cipher and the login request.
fn login_request(login: &Login, protection: Protection, nonce: &Nonce) -> (Session, Request) {
    let password = login.0.password.expose_secret();
    let session = match protection {
        Protection::Aes => Session::new(protection).with_key(aes_key(nonce, password)),
        Protection::None | Protection::Xor => Session::new(protection),
    };
    let request = Request::Login {
        user: user_digest(&login.0.user, nonce),
        password: password_digest(password, nonce),
    };
    (session, request)
}

/// Judges the frame at the start of the buffer while the login sent under `tag` is unanswered.
/// Its first 20 bytes are enough, so a refusal counts even if the rest never comes.
///
/// * A message 1 that echoes the login must be a 24-byte header with status 200. Which statuses
///   mean "wrong password" is open (note Q4), so everything else is final.
/// * A message 1 with another status that does not echo it is noted: which bytes a camera echoes
///   on a refusal is not measured, so it is a refusal unless an echoed 200 follows. The header of
///   that 200 is enough, as it is for a refusal.
fn judge(front: Front, tag: Tag, logins: &mut Logins) -> Result<(), SessionError> {
    let refusal = match front.status {
        None => Some(SessionError::LoginNotAccepted),
        Some(status) => match classify_login_status(status, &DEFAULT_REFUSAL_STATUSES) {
            LoginStatus::Accepted => None,
            LoginStatus::Refused(s) | LoginStatus::Unexpected(s) => {
                Some(SessionError::LoginRefused(s))
            }
        },
    };
    if front.id == reply_id(MsgId::Login, tag) {
        if let Some(refusal) = refusal {
            return Err(refusal);
        }
        logins.forget_stray_refusal();
        return Ok(());
    }
    if front.id.0 == MsgId::Login.as_u32()
        && let Some(SessionError::LoginRefused(status)) = refusal
    {
        logins.stray_refusal(status);
    }
    Ok(())
}

/// Judges and takes the frames in the buffer; `true` when one is the whole 200 of the login sent
/// under `tag`.
fn answered<S: AsyncRead + AsyncWrite + Unpin>(
    link: &mut Link<S>,
    tag: Tag,
    counters: &mut BaichuanCounters,
    logins: &mut Logins,
) -> Result<bool, SessionError> {
    loop {
        if let Some(front) = link.front() {
            judge(front, tag, logins)?;
        }
        let taken = link.take(counters, |frame, _, counters| {
            // `judge` has refused every echoed reply but a 200.
            let accepted = frame.header.reply_id() == reply_id(MsgId::Login, tag);
            if !accepted {
                counters.skip(frame);
            }
            accepted
        })?;
        match taken {
            Taken::Frame(true) => {
                logins.accepted();
                return Ok(true);
            }
            Taken::Frame(false) | Taken::Dropped => {}
            Taken::NeedMore => return Ok(false),
        }
    }
}

/// Sends the login once and waits for its 200.
async fn authenticate<S, W, M>(
    link: &mut Link<S>,
    request: Request,
    session: &Session,
    clocks: &Clocks<W, M>,
    counters: &mut BaichuanCounters,
    logins: &mut Logins,
) -> Result<(), SessionError>
where
    S: AsyncRead + AsyncWrite + Unpin,
    W: Clock,
    M: MonotonicClock,
{
    let (tag, bytes) = link.encode(&request, session)?;
    drop(request);
    logins.sending(clocks.now());
    let written = link.write(&bytes, WRITE_TIMEOUT).await;
    drop(bytes);
    if let Err(e) = written {
        // The camera may have refused before it had read the whole login. One read keeps the
        // buffer bounded, and if it fails the write's error stays the cause.
        let deadline = clocks.now().saturating_add(LATE_ANSWER_TIMEOUT);
        let _ = link.fill_until(clocks, deadline, Step::LoginReply).await;
        return Err(match answered(link, tag, counters, logins) {
            Err(refusal) if refusal.failure_kind() == FailureKind::Auth => refusal,
            _ => e,
        });
    }
    let deadline = clocks.now().saturating_add(REPLY_TIMEOUT);
    while !answered(link, tag, counters, logins)? {
        link.fill_until(clocks, deadline, Step::LoginReply).await?;
    }
    Ok(())
}

async fn subscribe<S, W, M>(
    link: &mut Link<S>,
    session: &Session,
    channel: u16,
    clocks: &Clocks<W, M>,
    counters: &mut BaichuanCounters,
) -> Result<Early, SessionError>
where
    S: AsyncRead + AsyncWrite + Unpin,
    W: Clock,
    M: MonotonicClock,
{
    let tag = link
        .send(&Request::Subscribe, session, WRITE_TIMEOUT)
        .await?;
    let mut early = Early::default();
    wait_for(
        link,
        clocks,
        counters,
        Step::SubscribeReply,
        |frame, at, counters| {
            if frame.header.reply_id() == reply_id(MsgId::Subscribe, tag) {
                return accepted(frame).map(Some);
            }
            // Some cameras push without a subscription (note 7.2).
            if frame.msg_id() == MsgId::Push {
                if let Some(level) = motion_level(frame, session, channel, counters)? {
                    early.note(level, at);
                }
            } else {
                counters.skip(frame);
            }
            Ok(None)
        },
    )
    .await?;
    Ok(early)
}
