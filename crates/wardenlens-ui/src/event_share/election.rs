//! The role of one connection of one tab (S1, S8, S11, S13).

use super::{LEADER_SILENCE_MS, PING_DEADLINE_MS};

/// The role of one connection of one tab (S1, S8, S11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The lock has been asked for and not answered.
    Electing,
    /// The tab holds the lock and owns the real socket.
    Leader,
    /// Another tab holds the lock; the tab listens on the channel.
    Following,
    /// The queued lock request was granted (the leader's tab is gone): the page's close waits out the grace period for the
    /// leader's own `close` (S8). The channel is still open.
    LeaderGone,
    /// The tab has its own socket, as before the amendment (S11).
    Direct,
    /// The connection is over (or the instance dropped).
    Ended,
}

/// What the glue does after an [`Election`] event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    /// Nothing.
    None,
    /// Open the real socket (leader).
    StartSocket,
    /// Open the channel, queue the lock request, send `join` and start the join timer (follower).
    Join,
    /// Open a socket of the tab's own and forget the channel and the queued request.
    OpenDirect,
    /// The leader is gone: release the grant and, after the grace period, hand the page the close
    /// [`CLOSE_LEADER_GONE`](super::CLOSE_LEADER_GONE).
    LeaderGone,
    /// The leader has been silent for [`LEADER_SILENCE_MS`] (S13): post a `ping` and wait [`PING_DEADLINE_MS`] for any message
    /// of the leader. The follower stays joined meanwhile.
    Probe,
    /// The leader did not answer the `ping` in [`PING_DEADLINE_MS`] (S13): close the channel and hand the page the close now.
    Silent,
    /// Close the channel and release the held lock (leader), telling the followers.
    ReleaseLock,
    /// Abort the lock request and close the channel.
    Abort,
}

/// The role of one connection and the events that change it. Pure; `shared_socket` drives it.
#[derive(Debug, Clone)]
pub struct Election {
    mode: Mode,
    acked: bool,
    /// When a message of the leader last came (the caller's monotonic milliseconds); `None` until the first tick after the ack.
    heard_at: Option<u64>,
    /// When the `ping` of the silence check was posted (monotonic milliseconds); `None` while no ping is waiting for an answer.
    probed_at: Option<u64>,
}

impl Election {
    /// A connection that starts. `apis` says the browser has Web Locks and `BroadcastChannel`; `token` that the page has a
    /// session token. Without either the tab opens its own socket (S11).
    pub const fn start(apis: bool, token: bool) -> (Self, Act) {
        if apis && token {
            (
                Self {
                    mode: Mode::Electing,
                    acked: false,
                    heard_at: None,
                    probed_at: None,
                },
                Act::None,
            )
        } else {
            (
                Self {
                    mode: Mode::Direct,
                    acked: false,
                    heard_at: None,
                    probed_at: None,
                },
                Act::OpenDirect,
            )
        }
    }

    /// An election in `mode`, for tests.
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub const fn in_mode(mode: Mode) -> Self {
        Self {
            mode,
            acked: false,
            heard_at: None,
            probed_at: None,
        }
    }

    /// The role now.
    pub const fn mode(&self) -> Mode {
        self.mode
    }

    /// The `ifAvailable` lock request answered: `granted` or not.
    pub fn on_lock_answer(&mut self, granted: bool) -> Act {
        if self.mode != Mode::Electing {
            return Act::None;
        }
        if granted {
            self.mode = Mode::Leader;
            Act::StartSocket
        } else {
            self.mode = Mode::Following;
            Act::Join
        }
    }

    /// The lock request was rejected or threw: the tab has its own socket.
    pub fn on_lock_failed(&mut self) -> Act {
        if self.mode != Mode::Electing {
            return Act::None;
        }
        self.mode = Mode::Direct;
        Act::OpenDirect
    }

    /// The leader answered the join.
    pub fn on_ack(&mut self) {
        if self.mode == Mode::Following {
            self.acked = true;
        }
    }

    /// A message of the bound leader came at `now` (monotonic milliseconds): it is alive (S13), and a `ping` waiting for an
    /// answer has got it.
    pub fn on_heard(&mut self, now: u64) {
        if self.mode == Mode::Following && self.acked {
            self.heard_at = Some(now);
            self.probed_at = None;
        }
    }

    /// Whether a `ping` is waiting for an answer: the next check is due [`PING_DEADLINE_MS`] after the ping, not at the beat
    /// interval.
    pub const fn probing(&self) -> bool {
        self.probed_at.is_some()
    }

    /// The silence check at `now` (S13), for an acked follower. After [`LEADER_SILENCE_MS`] without a message of the leader the
    /// answer is [`Act::Probe`], once: the leader's beat timer alone proves nothing (a hidden tab's timers run late, a leader
    /// that has no events sends nothing else), so the follower asks and the leader answers from its message handler. Only a
    /// `ping` that has had no message back for [`PING_DEADLINE_MS`] makes the leader gone ([`Act::Silent`], the same way out as
    /// after a `close`). Before the first message is timed the check starts the clock.
    pub fn on_tick(&mut self, now: u64) -> Act {
        if self.mode != Mode::Following || !self.acked {
            return Act::None;
        }
        if let Some(probed) = self.probed_at {
            let deadline = u64::try_from(PING_DEADLINE_MS).unwrap_or(u64::MAX);
            return if now.saturating_sub(probed) >= deadline {
                self.mode = Mode::Ended;
                Act::Silent
            } else {
                Act::None
            };
        }
        let since = *self.heard_at.get_or_insert(now);
        if now.saturating_sub(since) >= LEADER_SILENCE_MS {
            self.probed_at = Some(now);
            Act::Probe
        } else {
            Act::None
        }
    }

    /// The page is frozen (or leaves for the back-forward cache): a leader that keeps the lock and the socket would blind its
    /// followers (S13), so it ends like a leader whose socket closed. Nobody else is affected.
    pub fn on_freeze(&mut self) -> Act {
        self.on_socket_closed()
    }

    /// The join timer ran out.
    pub fn on_join_timeout(&mut self) -> Act {
        if self.mode == Mode::Following && !self.acked {
            self.mode = Mode::Direct;
            Act::OpenDirect
        } else {
            Act::None
        }
    }

    /// The queued lock request was granted: the leader's tab is gone. Only a follower cares; its channel stays open for the
    /// grace period (the leader's own `close` may still come, S8).
    pub fn on_queued_grant(&mut self) -> Act {
        if self.mode == Mode::Following {
            self.mode = Mode::LeaderGone;
            Act::LeaderGone
        } else {
            Act::None
        }
    }

    /// The leader's `close` reached the follower, before or after the grant: the connection is over and the channel goes
    /// (S12: whichever order the browser delivers them in, the channel is released).
    pub fn on_leader_close(&mut self) -> Act {
        if matches!(self.mode, Mode::Following | Mode::LeaderGone) {
            self.mode = Mode::Ended;
            Act::Abort
        } else {
            Act::None
        }
    }

    /// The grace period after the grant ran out without a `close`: the page gets the close 1001 and the channel goes.
    pub fn on_grace_over(&mut self) -> Act {
        if self.mode == Mode::LeaderGone {
            self.mode = Mode::Ended;
            Act::Abort
        } else {
            Act::None
        }
    }

    /// The real socket closed. Only a leader has one that matters here: it releases the lock.
    pub fn on_socket_closed(&mut self) -> Act {
        if self.mode == Mode::Leader {
            self.mode = Mode::Ended;
            Act::ReleaseLock
        } else {
            Act::None
        }
    }

    /// The instance is dropped: release what the role holds.
    pub fn on_drop(&mut self) -> Act {
        let act = match self.mode {
            Mode::Electing | Mode::Following | Mode::LeaderGone => Act::Abort,
            Mode::Leader => Act::ReleaseLock,
            Mode::Direct | Mode::Ended => Act::None,
        };
        self.mode = Mode::Ended;
        act
    }
}
