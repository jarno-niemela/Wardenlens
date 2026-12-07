//! One live video socket's task (ADR 0008 section 5): the `init` message, the init segment, one
//! binary message per fragment, the `end` message and the close, with the ping schedule and the
//! inbound rules of the event socket. The socket is behind [`Wire`], so the whole loop runs in a
//! test with a channel-backed fake and a paused clock, no socket and no HTTP.
//!
//! * **One send at a time, each under `live.write_timeout_secs`.** The task awaits every send
//!   (write and flush) before it takes the next fragment from the [`LiveFeed`]. A send that does
//!   not finish, or fails, drops the socket **without** a close frame (the peer is not reading: a
//!   close frame would only queue behind the stuck data) and with it the subscription and the
//!   slots, in that order.
//! * **Inbound.** The client sends nothing: any data frame is `1008`, a frame over the library's
//!   4 KiB ceiling `1009` (the event socket's rules, [`on_inbound`]).
//! * **Ends.** A hub end, the idle bound (`source_lost`) and the service stop each send an `end`
//!   message and then the close of [`close_for`]. The stop is watched between sends, not during
//!   one: a send is bounded by the write timeout, and a half-written message cannot be followed
//!   by anything.
//! * **Credential re-validation (#522).** The 30 s check of ADR 0008 section 6 is one more way for
//!   the loop to stop, like the service stop: a task of its own (`crate::revalidation`, never
//!   this loop; its ticks count from the upgrade's lookup) tells the loop through [`Watch`]. A
//!   revoke ends with [`LiveEndReason::Auth`] (`end` `auth`, then `4401`); the third failed
//!   period closes `1011` with no `end` message. Both release the subscription first, and both
//!   are sends under the write timeout. Like the stop it is watched between sends, so a verdict
//!   that arrives during one waits for it (bounded by the write timeout), and the service stop
//!   wins a tie with it.

use std::time::Duration;

use axum::body::Bytes;
use axum::extract::ws::{Message, Utf8Bytes, close_code};
use tokio::time::Instant;
use wardenlens_core::live::{LiveEndReason, LiveLimits, LiveSubscription};

use super::message::{MAX_BINARY, Outbound, close_for, encode};
use crate::ShutdownSignal;
use crate::events_ws::{
    Action, Flow, Liveness, PING_EVERY, PONG_WITHIN, Wire, close_within, drain_ready, on_inbound,
    send_within,
};
use crate::live::feed::{Feed, LiveFeed};
use crate::live::secs;
use crate::revalidation::{self, Ended, Revalidation, Watch};
use crate::slots::Slot;

/// What the task needs besides the socket and the subscription.
pub(super) struct Ends {
    /// The encoded `init` message, sent first.
    pub(super) init: String,
    /// `live.write_timeout_secs`: the bound of every send, and so the drop of a peer that does
    /// not take one.
    pub(super) write_timeout: Duration,
    /// `live.idle_media_secs`: no fragment for this long ends the stream `source_lost`.
    pub(super) idle: Duration,
    pub(super) shutdown: ShutdownSignal,
}

impl Ends {
    /// The bounds of `limits` (each its own key) and the stop signal, for a socket that starts
    /// with `init`.
    pub(super) fn of(init: String, limits: &LiveLimits, shutdown: ShutdownSignal) -> Self {
        Self {
            init,
            write_timeout: secs(limits.write_timeout_secs()),
            idle: secs(limits.idle_media_secs()),
            shutdown,
        }
    }
}

/// Runs the socket until it ends. The slots are held for the whole life of the task (the
/// hand-off of ADR 0008 section 5: the upgraded task owns them; the connection permit lives in
/// the upgraded IO itself). The subscription goes before the slots, which are the cap the next
/// request sees.
pub(super) async fn run<W: Wire, S: LiveSubscription>(
    mut wire: W,
    sub: S,
    ends: Ends,
    slots: Vec<Slot>,
    revalidation: Revalidation,
) {
    // The feed, and with it the idle bound, starts when the upgrade has completed.
    let mut feed = LiveFeed::new(sub, ends.idle);
    // The re-validation's ticks count from `L`, carried in `revalidation`; its task stops when
    // this one ends (the `Watch` is dropped).
    let watch = revalidation::spawn(revalidation);
    drive(&mut wire, &mut feed, ends, watch).await;
    drop(feed);
    drop(slots);
}

async fn drive<W: Wire, S: LiveSubscription>(
    wire: &mut W,
    feed: &mut LiveFeed<S>,
    ends: Ends,
    mut watch: Watch,
) {
    let Ends {
        init,
        write_timeout: limit,
        mut shutdown,
        ..
    } = ends;
    if !send_within(wire, Message::Text(Utf8Bytes::from(init)), limit).await {
        return;
    }
    let start = Instant::now();
    let mut live = Liveness::new(PING_EVERY, PONG_WITHIN);
    loop {
        let due = start.checked_add(live.deadline()).unwrap_or(start);
        tokio::select! {
            biased;
            // The stop: the stream ends now, whatever media is ready.
            () = shutdown.fired() => {
                let _ = feed.finish(LiveEndReason::Shutdown);
                end(wire, LiveEndReason::Shutdown, limit).await;
                return;
            }
            // The credential re-validation (ADR 0008 section 6): a definite revoke ends the stream
            // `auth` (the `end` message, then `4401`), the third failed period closes `1011`.
            // After the service stop (which wins a tie) and before everything else.
            ended = watch.ended() => {
                match ended {
                    Ended::Revoked => {
                        let _ = feed.finish(LiveEndReason::Auth);
                        end(wire, LiveEndReason::Auth, limit).await;
                    }
                    Ended::Failed => {
                        let _ = feed.finish(LiveEndReason::SourceLost);
                        close_within(wire, ended.code(), ended.reason(), limit).await;
                    }
                }
                return;
            }
            () = tokio::time::sleep_until(due) => match live.on_time(start.elapsed()) {
                Action::Nothing => {}
                Action::SendPing => {
                    if !send_within(wire, Message::Ping(Bytes::new()), limit).await {
                        return;
                    }
                }
                Action::Close => {
                    // A pong that arrived while a send was finishing must count.
                    let (flow, answered) = drain_ready(wire, &mut live, limit).await;
                    if flow == Flow::Ended {
                        return;
                    }
                    if !answered {
                        close_within(wire, close_code::AWAY, "no pong", limit).await;
                        return;
                    }
                }
            },
            // Before the media, so a stream that always has a fragment ready still reads its
            // peer's pongs and close frames.
            inbound = wire.recv() => {
                if on_inbound(wire, &mut live, inbound, limit).await == Flow::Ended {
                    return;
                }
            },
            item = feed.next() => match item {
                None => return,
                Some(Feed::Chunk(bytes)) => {
                    if bytes.len() > MAX_BINARY {
                        tracing::error!(len = bytes.len(), "a live fragment is over the outbound bound");
                        close_within(wire, close_code::ERROR, "internal error", limit).await;
                        return;
                    }
                    if !send_within(wire, Message::Binary(bytes), limit).await {
                        return;
                    }
                }
                Some(Feed::End(reason)) => {
                    end(wire, reason, limit).await;
                    return;
                }
            },
        }
    }
}

/// The `end` message and then the close it names. A send that does not finish drops the socket
/// with no close frame.
async fn end<W: Wire>(wire: &mut W, reason: LiveEndReason, limit: Duration) {
    let Ok(text) = encode(&Outbound::end(reason)) else {
        // Two short constants always encode; if they ever did not, the close still tells why.
        close_within(wire, close_code::ERROR, "internal error", limit).await;
        return;
    };
    if !send_within(wire, Message::Text(Utf8Bytes::from(text)), limit).await {
        return;
    }
    let (code, why) = close_for(reason);
    close_within(wire, code, why, limit).await;
}
