//! From an open connection to a live subscription: nonce, login, subscribe (note 6.1, 7.2).
//!
//! The login request is sent at most once per connection, and never after a refusal: any reply
//! status other than 200 is [`SessionError::LoginRefused`], which ends the source (ADR 0012 5.1
//! and 5.4). Every wait has one absolute deadline, so a peer that sends bytes, or whole frames
//! that are not the reply, does not extend it.

use secrecy::ExposeSecret as _;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::timeout;
use wardenlens_core::camera::Credential;
use wardenlens_core::time::{Clock, DurationMs, MonotonicClock};
use zeroize::{Zeroize as _, Zeroizing};

use crate::cipher::{Level03Policy, Protection, Session};
use crate::frame::{Frame, MsgId, Opened};
use crate::header::{ShortClass, Variant};
use crate::link::{Clocks, Link, Stamp, Taken, WRITE_TIMEOUT, duration};
use crate::login::{
    DEFAULT_REFUSAL_STATUSES, LoginStatus, Nonce, aes_key, classify_login_status,
    parse_nonce_reply, password_digest, user_digest,
};
use crate::motion::motion_level;
use crate::request::Request;
use crate::session_error::{SessionError, Step};
use crate::source::BaichuanCounters;

/// How long the camera has to answer the nonce request, the login and the subscription, each
/// (ADR 0012 5.1: login reply 10 s, operation reply 10 s).
pub const REPLY_TIMEOUT: DurationMs = DurationMs::from_secs(10);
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
    /// A level the camera pushed before it answered the subscription.
    pub(crate) early: Option<(bool, Stamp)>,
}

/// What a session writes down as it goes, kept across connections.
pub(crate) struct Record<'a> {
    pub(crate) counters: &'a mut BaichuanCounters,
    pub(crate) encryption: &'a mut Option<Encryption>,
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
    } = record;
    let (protection, nonce) = nonce(&mut link, clocks, counters, encryption).await?;
    let session = authenticate(&mut link, login, protection, &nonce, clocks, counters).await?;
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
            Taken::NeedMore => {
                // Checked here because `timeout` never fires while data is always ready.
                let left = deadline.saturating_duration_since(clocks.now());
                if left.as_millis() == 0 {
                    return Err(SessionError::Timeout(step));
                }
                timeout(duration(left), link.fill(clocks))
                    .await
                    .map_err(|_| SessionError::Timeout(step))??;
            }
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
            if !Link::<S>::answers(frame, MsgId::Login, tag) {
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

async fn authenticate<S, W, M>(
    link: &mut Link<S>,
    login: Login,
    protection: Protection,
    nonce: &Nonce,
    clocks: &Clocks<W, M>,
    counters: &mut BaichuanCounters,
) -> Result<Session, SessionError>
where
    S: AsyncRead + AsyncWrite + Unpin,
    W: Clock,
    M: MonotonicClock,
{
    let (session, request) = {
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
    };
    // The credential is not needed again: wipe it before the first await.
    drop(login);
    let tag = link.send(&request, &session, WRITE_TIMEOUT).await?;
    drop(request);
    wait_for(
        link,
        clocks,
        counters,
        Step::LoginReply,
        |frame, _, counters| {
            if !Link::<S>::answers(frame, MsgId::Login, tag) {
                counters.skip(frame);
                return Ok(None);
            }
            match classify_login_status(status(frame)?, &DEFAULT_REFUSAL_STATUSES) {
                LoginStatus::Accepted => Ok(Some(())),
                // Which statuses mean "wrong password" is open (note Q4), so every one stops.
                LoginStatus::Refused(s) | LoginStatus::Unexpected(s) => {
                    Err(SessionError::LoginRefused(s))
                }
            }
        },
    )
    .await?;
    Ok(session)
}

async fn subscribe<S, W, M>(
    link: &mut Link<S>,
    session: &Session,
    channel: u16,
    clocks: &Clocks<W, M>,
    counters: &mut BaichuanCounters,
) -> Result<Option<(bool, Stamp)>, SessionError>
where
    S: AsyncRead + AsyncWrite + Unpin,
    W: Clock,
    M: MonotonicClock,
{
    let tag = link
        .send(&Request::Subscribe, session, WRITE_TIMEOUT)
        .await?;
    let mut early = None;
    wait_for(
        link,
        clocks,
        counters,
        Step::SubscribeReply,
        |frame, at, counters| {
            if Link::<S>::answers(frame, MsgId::Subscribe, tag) {
                return accepted(frame).map(Some);
            }
            // Some cameras push without a subscription (note 7.2): the level must not be lost.
            if frame.msg_id() == MsgId::Push {
                if let Some(level) = motion_level(frame, session, channel, counters)? {
                    early = Some((level, at));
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
