//! Why a session failed, and what each cause means to core's connection state.

use std::fmt;
use std::io;

use thiserror::Error;
use wardenlens_core::connection::FailureKind;
use wardenlens_core::mode::EgressError;

use crate::challenge::ChallengeError;
use crate::error::{ContentTypeError, Error as StreamError};

/// The step of a session that ran out of time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Step {
    /// Opening a connection.
    Connect,
    /// Sending a request and waiting for the whole head of its response.
    ResponseHead,
    /// Waiting for the next byte of the event stream.
    StreamIdle,
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Connect => "connect",
            Self::ResponseHead => "response head",
            Self::StreamIdle => "event stream idle",
        })
    }
}

/// Why a session (or an attempt to open one) ended. No variant carries an address, a camera
/// name, a credential, a nonce or a payload (ERR-5, SEC-6).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum SessionError {
    /// The connector denied the request or could not connect.
    #[error("no connection to the camera: {0}")]
    Egress(#[source] EgressError),
    /// The credential source failed. Its own error is not kept: it is another component's text.
    #[error("the camera credential could not be read")]
    CredentialUnavailable,
    /// The camera has no stored credential.
    #[error("the camera has no stored credential")]
    NoCredential,
    /// The user name has a control character, or a colon where Basic is used. Nothing was sent.
    #[error("the camera's user name has a character this authentication method cannot carry")]
    CredentialNotSendable,
    /// The system gave no random bytes for the client nonce. No credential was sent.
    #[error("no random bytes for the client nonce")]
    NoRandomness,
    /// The camera asks for authentication in a way the source does not answer. No credential was
    /// sent, so this is not a refusal, and the source tries again.
    #[error("authentication not possible: {0}")]
    Challenge(#[from] ChallengeError),
    /// The camera answered the credential with 401 or 403. Final: a retry could lock the camera.
    #[error("login refused with status {0}")]
    LoginRefused(u16),
    /// The camera called the nonce of the latest login stale, and the login limit allows no second
    /// answer before [`DahuaSource::login_hold`](crate::DahuaSource::login_hold). Not a refusal:
    /// the source tries again then.
    #[error("the camera called the nonce stale and the login limit allows no second answer yet")]
    StaleNonce,
    /// The camera answered with another status than 200, 401 (or 403 to a credential).
    #[error("the event request was answered with status {0}")]
    Rejected(u16),
    /// A step did not finish in time.
    #[error("{0} timed out")]
    Timeout(Step),
    /// Reading or writing failed.
    #[error("connection failed: {0}")]
    Io(io::ErrorKind),
    /// The camera closed the connection.
    #[error("the camera closed the connection")]
    PeerClosed,
    /// The camera sent the closing delimiter of the event stream.
    #[error("the camera ended the event stream")]
    StreamEnded,
    /// The response is not HTTP/1, or its head is over [`MAX_HEAD_BYTES`](crate::MAX_HEAD_BYTES)
    /// or [`MAX_HEAD_HEADERS`](crate::MAX_HEAD_HEADERS); the HTTP library does not say which.
    #[error("the response head is not valid HTTP or is over the size or header limit")]
    BadResponse,
    /// The 200 does not carry an event stream.
    #[error("the response is not an event stream: {0}")]
    ContentType(#[from] ContentTypeError),
    /// The event stream broke its framing or a limit.
    #[error("event stream refused: {0}")]
    Stream(#[from] StreamError),
    /// More than [`MAX_PARTS_PER_SECOND`](crate::MAX_PARTS_PER_SECOND) parts in a second.
    #[error("the camera sends more event parts per second than the limit")]
    TooManyParts,
    /// `next` was dropped during the attempt, and called again.
    #[error("the connection attempt was abandoned before it finished")]
    Abandoned,
}

impl SessionError {
    /// The kind core's connection state records. Only a refused credential is
    /// [`FailureKind::Auth`]; an egress denial is [`FailureKind::Denied`]. Both end the source.
    #[must_use]
    pub fn failure_kind(&self) -> FailureKind {
        match self {
            Self::Egress(e) if e.is_denial() => FailureKind::Denied,
            Self::LoginRefused(_) => FailureKind::Auth,
            Self::Timeout(_) | Self::Io(io::ErrorKind::TimedOut) => FailureKind::Timeout,
            // The policy allowed the request (or the connector failed for a cause of its own).
            Self::Egress(_) | Self::Io(_) | Self::PeerClosed | Self::StreamEnded => {
                FailureKind::Refused
            }
            Self::Challenge(_)
            | Self::StaleNonce
            | Self::Rejected(_)
            | Self::BadResponse
            | Self::ContentType(_)
            | Self::Stream(_)
            | Self::TooManyParts => FailureKind::Protocol,
            Self::CredentialUnavailable
            | Self::NoCredential
            | Self::CredentialNotSendable
            | Self::NoRandomness
            | Self::Abandoned => FailureKind::Other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wardenlens_core::mode::{EgressPurpose, Mode};

    #[test]
    fn every_error_has_its_kind_and_names_its_cause() {
        use FailureKind::{Auth, Denied, Other, Protocol, Refused, Timeout};
        use SessionError as E;
        let (mode, purpose) = (Mode::Privacy, EgressPurpose::Camera);
        let needed = Mode::Full;
        let denied = EgressError::Denied {
            mode,
            purpose,
            needed,
        };
        let table = [
            (E::Egress(denied), Denied, "is denied in mode privacy"),
            (
                E::Egress(EgressError::Unreachable { mode, purpose }),
                Refused,
                "the connection failed",
            ),
            (E::CredentialUnavailable, Other, "could not be read"),
            (E::NoCredential, Other, "no stored credential"),
            (E::CredentialNotSendable, Other, "user name has a character"),
            (E::NoRandomness, Other, "no random bytes"),
            (
                E::Challenge(ChallengeError::Missing),
                Protocol,
                "without a challenge",
            ),
            (
                E::Challenge(ChallengeError::TooLong),
                Protocol,
                "longer than 1024 bytes",
            ),
            (
                E::Challenge(ChallengeError::BasicNotAllowed),
                Protocol,
                "only basic authentication, which is not allowed",
            ),
            (
                E::Challenge(ChallengeError::Unsupported),
                Protocol,
                "no authentication method this driver supports",
            ),
            (E::LoginRefused(403), Auth, "refused with status 403"),
            (E::StaleNonce, Protocol, "limit allows no second answer yet"),
            (E::Rejected(500), Protocol, "answered with status 500"),
            (E::Timeout(Step::Connect), Timeout, "connect timed out"),
            (
                E::Timeout(Step::ResponseHead),
                Timeout,
                "response head timed out",
            ),
            (E::Timeout(Step::StreamIdle), Timeout, "idle timed out"),
            (E::Io(io::ErrorKind::TimedOut), Timeout, "timed out"),
            (
                E::Io(io::ErrorKind::ConnectionReset),
                Refused,
                "connection reset",
            ),
            (E::PeerClosed, Refused, "closed the connection"),
            (E::StreamEnded, Refused, "ended the event stream"),
            (E::BadResponse, Protocol, "not valid HTTP or is over"),
            (
                E::ContentType(ContentTypeError::NotMixedReplace),
                Protocol,
                "not multipart",
            ),
            (
                E::Stream(StreamError::MalformedDelimiter),
                Protocol,
                "delimiter",
            ),
            (E::TooManyParts, Protocol, "parts per second"),
            (E::Abandoned, Other, "abandoned before it finished"),
        ];
        for (e, kind, text) in table {
            assert_eq!(e.failure_kind(), kind, "{e}");
            assert!(e.to_string().contains(text), "{e}");
        }
    }
}
