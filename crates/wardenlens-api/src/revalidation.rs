//! What the credential re-validation of a long-lived response needs from the authentication side
//! (ADR 0007 section 9, #490; ADR 0008 section 6, #504), in a module that depends on none of them:
//! `auth` implements it, `sessions` answers it for a session and `events_ws` and `live` consume
//! it. The tick and failure logic they share is in [`watch`]. `auth` does not depend on
//! `events_ws` (ARCH-6).

pub(crate) mod watch;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use tokio::time::Instant;
use wardenlens_core::session::SessionId;

pub(crate) use self::watch::{Ended, Revalidation, Watch, spawn};

/// A boxed, sendable future: the shape of the object-safe async calls of `SessionAuth` and
/// [`Revalidate`].
pub(crate) type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The instant the authentication of a request began: ADR 0007's `L` for a socket with no
/// successful re-validation yet ("the start of the upgrade's own credential lookup"). The layer
/// puts it in the request's extensions; the event socket counts its re-validation ticks from it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LookupStart(pub(crate) Instant);

/// What a socket was admitted with: the handle to look up again (never the secret of a token).
#[derive(Clone)]
pub(crate) enum Credential {
    /// An API token, by its id.
    Token(String),
    /// A browser session, by its id (its digest is what the store sees).
    Session(SessionId),
}

/// A definite answer about a credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Still good.
    Valid,
    /// Revoked, expired, ended or its user gone: the socket closes `4401`.
    Revoked,
}

/// Why a lookup gave no answer; each is a failed period, none closes a socket by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum CheckError {
    /// The store failed (I/O, schema, a row that is not valid, a lookup that panicked).
    #[error("the credential store failed")]
    StoreFailed,
    /// The store did not answer before its own deadline (no lookup permit, the lock stayed held).
    #[error("the credential store did not answer in time")]
    StoreBusy,
}

/// What the re-validation needs from the authentication side. The future is `'static` because
/// the lookup outlives the wait for it.
pub(crate) trait Revalidate: Send + Sync {
    /// Looks `credential` up again.
    fn check(
        self: Arc<Self>,
        credential: Credential,
    ) -> BoxFuture<'static, Result<Verdict, CheckError>>;
}
