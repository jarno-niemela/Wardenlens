//! How often this source may send a credential without a clear answer (ADR 0012 5.2, amended by
//! #318; the rule of 5.1 for Baichuan).
//!
//! A camera locks out after some number of failed logins (note 10.5, Q11). A refusal the camera
//! spells out ends the source; this module bounds the rest. A login is **unconfirmed** when its
//! request started and neither a 200 nor a refusal came: that may be a wrong password or a flaky
//! link, so the source slows down instead of ending. Accepted logins are not limited here: the
//! backoff, which only a stable stream resets, spaces them.

use wardenlens_core::time::{DurationMs, MonoMs};

/// Unconfirmed logins in a row after which the source waits [`UNCONFIRMED_LOGIN_WAIT`] (our
/// choice, the same as for Baichuan).
pub const MAX_QUICK_UNCONFIRMED_LOGINS: u32 = 3;
/// Shortest time from an unconfirmed login to the next one, from the
/// [`MAX_QUICK_UNCONFIRMED_LOGINS`]th in a row on (our choice).
pub const UNCONFIRMED_LOGIN_WAIT: DurationMs = DurationMs::from_secs(15 * 60);

/// How far the latest connection attempt came; it stays until its connection fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Attempt {
    /// No byte that depends on the credential was written.
    BeforeLogin,
    /// A request with an `Authorization` header started.
    Sent,
    /// The camera answered 200.
    Accepted,
}

/// The logins of one source, across its connections.
#[derive(Debug, Default)]
pub(crate) struct Logins {
    attempt: Option<Attempt>,
    /// Attempts in a row that sent a login and got no 200, the one in flight included.
    unconfirmed: u32,
    last: Option<MonoMs>,
}

impl Logins {
    /// A connection attempt begins.
    pub(crate) fn begin(&mut self) {
        self.attempt = Some(Attempt::BeforeLogin);
    }

    /// Call right before the request with the credential is written: an attempt that is cancelled
    /// during the write has sent it for all we know. The second answer of one attempt (after
    /// `stale=true`) is not counted again.
    pub(crate) fn sending(&mut self, now: MonoMs) {
        if self.attempt != Some(Attempt::Sent) {
            self.unconfirmed = self.unconfirmed.saturating_add(1);
        }
        self.attempt = Some(Attempt::Sent);
        self.last = Some(now);
    }

    /// The camera answered the login with 200.
    pub(crate) fn accepted(&mut self) {
        self.attempt = Some(Attempt::Accepted);
        self.unconfirmed = 0;
    }

    /// Whether an attempt has begun and its failure was not recorded. Without a live connection
    /// that means that `next` was dropped in the middle of the attempt.
    pub(crate) fn in_attempt(&self) -> bool {
        self.attempt.is_some()
    }

    /// The attempt, or the connection it made, failed. Returns whether its login is unconfirmed.
    pub(crate) fn end(&mut self) -> bool {
        self.attempt.take() == Some(Attempt::Sent)
    }

    pub(crate) fn unconfirmed(&self) -> u32 {
        self.unconfirmed
    }

    /// Whether the next login waits [`UNCONFIRMED_LOGIN_WAIT`].
    pub(crate) fn slowed(&self) -> bool {
        self.unconfirmed >= MAX_QUICK_UNCONFIRMED_LOGINS
    }

    /// No attempt may begin before this time. An attempt sends its login after it began, so the
    /// logins are at least that far apart.
    pub(crate) fn hold(&self) -> Option<MonoMs> {
        self.last
            .filter(|_| self.slowed())
            .map(|last| last.saturating_add(UNCONFIRMED_LOGIN_WAIT))
    }
}
