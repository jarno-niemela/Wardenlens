//! Ping and pong timing (ADR 0007 section 9 "ping / pong"): the server pings every 20 s and
//! closes the socket when no pong arrives within 10 s. Pure: the caller supplies the elapsed
//! time since the socket opened and sleeps until [`Liveness::deadline`].

use std::time::Duration;

/// The server pings this often.
pub(crate) const PING_EVERY: Duration = Duration::from_secs(20);
/// A ping unanswered this long closes the socket.
pub(crate) const PONG_WITHIN: Duration = Duration::from_secs(10);

/// What the socket must do now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    /// Nothing is due.
    Nothing,
    /// Send a ping.
    SendPing,
    /// No pong in time: close with `1001`.
    Close,
}

/// The ping schedule of one socket. Times are offsets from the instant the socket opened.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Liveness {
    ping_every: Duration,
    pong_within: Duration,
    next_ping: Duration,
    /// When the outstanding ping must have been answered; `None` when none is outstanding.
    pong_due: Option<Duration>,
}

impl Liveness {
    pub(crate) fn new(ping_every: Duration, pong_within: Duration) -> Self {
        Self {
            ping_every,
            pong_within,
            next_ping: ping_every,
            pong_due: None,
        }
    }

    /// The offset at which the next thing falls due: the pong deadline while a ping is
    /// outstanding, else the next ping.
    pub(crate) fn deadline(&self) -> Duration {
        self.pong_due.unwrap_or(self.next_ping)
    }

    /// What is due at `now` (the offset since the socket opened). A ping is sent at most once at
    /// a time: while one is outstanding only its deadline matters.
    pub(crate) fn on_time(&mut self, now: Duration) -> Action {
        if now < self.deadline() {
            return Action::Nothing;
        }
        if self.pong_due.is_some() {
            return Action::Close;
        }
        self.pong_due = Some(now.saturating_add(self.pong_within));
        self.next_ping = now.saturating_add(self.ping_every);
        Action::SendPing
    }

    /// A pong arrived: the outstanding ping, if any, is answered.
    pub(crate) fn on_pong(&mut self) {
        self.pong_due = None;
    }
}
