//! Why a session failed, and what each cause means to core's connection state.

use std::fmt;
use std::io;

use thiserror::Error;
use wardenlens_core::connection::FailureKind;
use wardenlens_core::mode::EgressError;

use crate::body::BodyError;
use crate::cipher::CipherError;
use crate::header::HeaderError;
use crate::request::EncodeError;

/// The step of a session that ran out of time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Step {
    /// Opening the connection.
    Connect,
    /// Waiting for the nonce reply (note 6.1 step 2).
    NonceReply,
    /// Waiting for the login reply (note 6.1 step 4).
    LoginReply,
    /// Waiting for the reply to message 31 (note 7.2).
    SubscribeReply,
    /// Waiting for any whole frame after a keep-alive was sent (note 7.6).
    KeepAliveReply,
    /// Writing a request.
    Write,
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Connect => "connect",
            Self::NonceReply => "nonce reply",
            Self::LoginReply => "login reply",
            Self::SubscribeReply => "subscribe reply",
            Self::KeepAliveReply => "keep-alive reply",
            Self::Write => "write",
        })
    }
}

/// Why a session (or an attempt to open one) ended. No variant carries an address, a camera
/// name, a credential or a payload (ERR-5, SEC-6).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum SessionError {
    /// The connector denied the request or could not connect.
    #[error("no connection to the camera: {0}")]
    Egress(#[source] EgressError),
    /// The credential source failed. Its own error is not kept: it is another component's text.
    #[error("the camera credential could not be read")]
    CredentialUnavailable,
    /// The camera has no stored credential, and the protocol has no anonymous login.
    #[error("the camera has no stored credential")]
    NoCredential,
    /// A step did not finish in time.
    #[error("{0} timed out")]
    Timeout(Step),
    /// Reading or writing failed.
    #[error("connection failed: {0}")]
    Io(io::ErrorKind),
    /// The camera closed the connection between two frames.
    #[error("the camera closed the connection")]
    PeerClosed,
    /// A frame header was refused, or the stream ended inside a frame.
    #[error("frame refused: {0}")]
    Header(#[from] HeaderError),
    /// The encryption level was refused, or a cipher failed.
    #[error("cipher refused: {0}")]
    Cipher(#[from] CipherError),
    /// A request could not be built.
    #[error("request not built: {0}")]
    Encode(#[from] EncodeError),
    /// A body the session needs was refused.
    #[error("message body refused: {0}")]
    Body(#[from] BodyError),
    /// The login reply carried a status other than 200. Final: a retry could lock the account.
    #[error("login refused with status {0}")]
    LoginRefused(u16),
    /// Another request was answered with a status other than 200.
    #[error("message {message} answered with status {status}")]
    Rejected {
        /// The message id.
        message: u32,
        /// The status.
        status: u16,
    },
    /// A reply has the wrong header form, for example a legacy-only camera that answers the
    /// nonce request with a device description (note 6.1 step 2).
    #[error("message {0} answered in an unexpected form")]
    UnexpectedReply(u32),
}

impl SessionError {
    /// The kind core's connection state records. Only a refused login is
    /// [`FailureKind::Auth`]; an egress denial is [`FailureKind::Denied`].
    #[must_use]
    pub fn failure_kind(&self) -> FailureKind {
        match self {
            Self::Egress(EgressError::Denied { .. } | EgressError::DeniedAddress { .. }) => {
                FailureKind::Denied
            }
            Self::Timeout(_) | Self::Io(io::ErrorKind::TimedOut) => FailureKind::Timeout,
            // The policy allowed the request (or the connector failed for a cause of its own).
            Self::Egress(_) | Self::Io(_) | Self::PeerClosed => FailureKind::Refused,
            Self::LoginRefused(_) => FailureKind::Auth,
            Self::Header(_)
            | Self::Cipher(_)
            | Self::Body(_)
            | Self::Rejected { .. }
            | Self::UnexpectedReply(_) => FailureKind::Protocol,
            Self::CredentialUnavailable | Self::NoCredential | Self::Encode(_) => {
                FailureKind::Other
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wardenlens_core::config::bind::BindClass;
    use wardenlens_core::mode::{EgressPurpose, Mode};

    fn check(table: &[(SessionError, FailureKind, &str)]) {
        for (e, kind, text) in table {
            assert_eq!(e.failure_kind(), *kind, "{e}");
            assert!(e.to_string().contains(text), "{e}");
        }
    }

    #[test]
    fn every_connection_error_has_its_kind_and_names_its_cause() {
        let (mode, purpose) = (Mode::Privacy, EgressPurpose::Camera);
        check(&[
            (
                SessionError::Egress(EgressError::Denied {
                    mode,
                    purpose,
                    needed: Mode::Full,
                }),
                FailureKind::Denied,
                "is denied in mode privacy",
            ),
            (
                SessionError::Egress(EgressError::DeniedAddress {
                    mode,
                    purpose,
                    class: BindClass::Public,
                }),
                FailureKind::Denied,
                "no row allows",
            ),
            (
                SessionError::Egress(EgressError::Unreachable { mode, purpose }),
                FailureKind::Refused,
                "the connection failed",
            ),
            (
                SessionError::CredentialUnavailable,
                FailureKind::Other,
                "could not be read",
            ),
            (
                SessionError::NoCredential,
                FailureKind::Other,
                "no stored credential",
            ),
            (
                SessionError::Timeout(Step::LoginReply),
                FailureKind::Timeout,
                "login reply timed out",
            ),
            (
                SessionError::Io(io::ErrorKind::TimedOut),
                FailureKind::Timeout,
                "timed out",
            ),
            (
                SessionError::Io(io::ErrorKind::ConnectionReset),
                FailureKind::Refused,
                "connection reset",
            ),
            (
                SessionError::PeerClosed,
                FailureKind::Refused,
                "closed the connection",
            ),
        ]);
    }

    #[test]
    fn every_protocol_error_has_its_kind_and_names_its_cause() {
        check(&[
            (
                SessionError::Header(HeaderError::BadMagic),
                FailureKind::Protocol,
                "magic",
            ),
            (
                SessionError::Cipher(CipherError::UnsupportedLevel(3)),
                FailureKind::Protocol,
                "level 0x03",
            ),
            (
                SessionError::Encode(EncodeError::TooLarge { len: 1 }),
                FailureKind::Other,
                "request not built",
            ),
            (
                SessionError::Body(BodyError::InvalidNonce),
                FailureKind::Protocol,
                "nonce",
            ),
            (
                SessionError::LoginRefused(401),
                FailureKind::Auth,
                "status 401",
            ),
            (
                SessionError::Rejected {
                    message: 31,
                    status: 400,
                },
                FailureKind::Protocol,
                "message 31 answered with status 400",
            ),
            (
                SessionError::UnexpectedReply(1),
                FailureKind::Protocol,
                "message 1 answered in an unexpected form",
            ),
        ]);
    }
}
