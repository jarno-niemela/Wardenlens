//! How often this source may send a login, and what became of the last one (ADR 0012 5.1,
//! amended by #317).
//!
//! The camera locks the account after some number of failed logins that no source states. A
//! refusal the camera spells out ends the source; this module bounds the rest. A login is
//! **unconfirmed** when its write started and neither a 200 nor a refusal came: a camera with a
//! changed password may behave like that, and so may a flaky link, so the source slows down
//! instead of ending. [`Logins::hold`] is the one place that knows both limits.
//!
//! The limits hold for one source and start at zero in a new one, so an owner must not rebuild a
//! source freely: each new one may send [`MAX_QUICK_UNCONFIRMED_LOGINS`] quick logins again.

use std::collections::VecDeque;

use wardenlens_core::time::{DurationMs, MonoMs};

/// Unconfirmed logins in a row after which the source waits [`UNCONFIRMED_LOGIN_WAIT`] (our
/// choice: no source gives the camera's lock-out threshold).
pub const MAX_QUICK_UNCONFIRMED_LOGINS: u32 = 3;
/// Shortest time from an unconfirmed login to the next one, from the
/// [`MAX_QUICK_UNCONFIRMED_LOGINS`]th in a row on (our choice).
pub const UNCONFIRMED_LOGIN_WAIT: DurationMs = DurationMs::from_secs(15 * 60);
/// Most logins in any [`LOGIN_WINDOW`], accepted ones included (the budget ADR 0012 5.3 gives
/// Tapo for the same risk).
pub const MAX_LOGINS_PER_WINDOW: usize = 4;
/// See [`MAX_LOGINS_PER_WINDOW`].
pub const LOGIN_WINDOW: DurationMs = DurationMs::from_secs(60);

/// How far the latest connection attempt came; it stays until its connection fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Attempt {
    /// No login byte was written.
    BeforeLogin,
    /// The login write started. `stray_refusal` is the first status other than 200 of a message
    /// 1 that does not echo the request: a refusal unless the header of an echoed 200 follows.
    Sent { stray_refusal: Option<u16> },
    /// The camera answered 200.
    Accepted,
}

/// How an attempt ended, as far as its login is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ended {
    /// No attempt, no login written, or an accepted one.
    Settled,
    /// A stray refusal was seen and no echoed 200 after it.
    Refused(u16),
    /// Neither a 200 nor a refusal.
    Unconfirmed,
}

/// The logins of one source, across its connections.
#[derive(Debug, Default)]
pub(crate) struct Logins {
    attempt: Option<Attempt>,
    /// Logins in a row without a 200, the one in flight included.
    unconfirmed: u32,
    /// When the latest logins were sent, oldest first; at most [`MAX_LOGINS_PER_WINDOW`].
    recent: VecDeque<MonoMs>,
}

impl Logins {
    /// A connection attempt begins.
    pub(crate) fn begin(&mut self) {
        self.attempt = Some(Attempt::BeforeLogin);
    }

    /// Call right before the first byte of the login is written: an attempt that is cancelled
    /// during the write has sent it for all we know.
    pub(crate) fn sending(&mut self, now: MonoMs) {
        self.attempt = Some(Attempt::Sent {
            stray_refusal: None,
        });
        self.unconfirmed = self.unconfirmed.saturating_add(1);
        if self.recent.len() >= MAX_LOGINS_PER_WINDOW {
            self.recent.pop_front();
        }
        self.recent.push_back(now);
    }

    /// A message 1 with a status other than 200 that does not echo the login.
    pub(crate) fn stray_refusal(&mut self, status: u16) {
        if let Some(Attempt::Sent { stray_refusal }) = &mut self.attempt {
            stray_refusal.get_or_insert(status);
        }
    }

    /// The header of a 200 that echoes the login is there, so an earlier stray status was not
    /// about it. The login stays unconfirmed until the whole frame is there.
    pub(crate) fn forget_stray_refusal(&mut self) {
        if let Some(Attempt::Sent { stray_refusal }) = &mut self.attempt {
            *stray_refusal = None;
        }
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

    /// The attempt, or the connection it made, failed.
    pub(crate) fn end(&mut self) -> Ended {
        match self.attempt.take() {
            Some(Attempt::Sent {
                stray_refusal: Some(status),
            }) => Ended::Refused(status),
            Some(Attempt::Sent {
                stray_refusal: None,
            }) => Ended::Unconfirmed,
            None | Some(Attempt::BeforeLogin | Attempt::Accepted) => Ended::Settled,
        }
    }

    pub(crate) fn unconfirmed(&self) -> u32 {
        self.unconfirmed
    }

    /// Whether the next login waits [`UNCONFIRMED_LOGIN_WAIT`].
    pub(crate) fn slowed(&self) -> bool {
        self.unconfirmed >= MAX_QUICK_UNCONFIRMED_LOGINS
    }

    /// No attempt may begin before this time: the later of the two limits. An attempt sends its
    /// login after it began, so the logins are at least as far apart as the limits ask.
    pub(crate) fn hold(&self) -> Option<MonoMs> {
        let slowed = self
            .recent
            .back()
            .filter(|_| self.slowed())
            .map(|last| last.saturating_add(UNCONFIRMED_LOGIN_WAIT));
        let full = self
            .recent
            .front()
            .filter(|_| self.recent.len() >= MAX_LOGINS_PER_WINDOW)
            .map(|oldest| oldest.saturating_add(LOGIN_WINDOW));
        slowed.max(full)
    }
}
