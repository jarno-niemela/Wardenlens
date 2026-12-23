//! What a source counts instead of failing.

use crate::frame::{Frame, MsgId};

/// What the source ignored, dropped or found weakened, since it was built. All saturate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct BaichuanCounters {
    /// Frames with a message id outside the subset, skipped undecrypted (note 10.1).
    pub unknown_messages: u64,
    /// Frames with a known id that answer no pending request, or came out of turn.
    pub unexpected_messages: u64,
    /// Frames over [`MAX_FRAMES_PER_SECOND`](crate::MAX_FRAMES_PER_SECOND), dropped unread.
    pub dropped_frames: u64,
    /// Nonce replies that chose less than AES ([`Encryption::is_downgrade`](crate::Encryption::is_downgrade)).
    pub downgraded_logins: u64,
    /// Pushes that announced a binary payload, not read (note 4).
    pub binary_messages: u64,
    /// Alarm events of other channels.
    pub other_channel_events: u64,
    /// Alarm events without a usable channel or status, or over the limit.
    pub skipped_events: u64,
    /// Elements of a push that are not modelled.
    pub ignored_elements: u64,
    /// `status` and `AItype` tokens of an unknown kind.
    pub other_tokens: u64,
    /// Tokens over the length or count limit.
    pub dropped_tokens: u64,
    /// Signals dropped because the wall clock was outside 2000 to 2099.
    pub unstamped_signals: u64,
    /// Attempts whose login got no answer and after which the next one waits
    /// [`UNCONFIRMED_LOGIN_WAIT`](crate::UNCONFIRMED_LOGIN_WAIT). Each may be a wrong password.
    pub slowed_logins: u64,
}

impl BaichuanCounters {
    /// Counts a frame nobody asked for.
    pub(crate) fn skip(&mut self, frame: &Frame<'_>) {
        match frame.msg_id() {
            MsgId::Unknown(_) => add(&mut self.unknown_messages, 1),
            _ => add(&mut self.unexpected_messages, 1),
        }
    }
}

pub(crate) fn add(counter: &mut u64, n: usize) {
    *counter = counter.saturating_add(u64::try_from(n).unwrap_or(u64::MAX));
}
