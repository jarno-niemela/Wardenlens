//! Message 33 to a motion level (note 7.3, ADR 0007 section 7).

use crate::alarm::parse_alarm_events;
use crate::cipher::Session;
use crate::counters::{BaichuanCounters, add};
use crate::extension::parse_extension;
use crate::frame::{Frame, Opened};
use crate::session_error::SessionError;

/// The motion level a push reports for `channel`: `Some(true)` when `MD` is among the `status`
/// tokens of any of its events, `Some(false)` when it has events without it, `None` when it says
/// nothing about the channel. `AItype` is never used (#78): what it holds beside `MD` or `none`
/// changes nothing here.
///
/// # Errors
/// A body that is not a bounded XML document, and [`SessionError::UnreadableEvent`] when the push
/// may have been a stop, so that the session cannot go on as if nothing was missed:
///
/// * it announces a binary payload, which is never read;
/// * no readable event of the channel says `MD`, and one that is or may be of the channel was
///   skipped, has a truncated or a repeated `status`, or has a repeated `channelId`.
///
/// A truncated `status` counts although `MD` is never dropped from it: a list over our limits is
/// nothing the note describes, and a needless reconnect costs less than a stop that was not one.
pub(crate) fn motion_level(
    frame: &Frame<'_>,
    session: &Session,
    channel: u16,
    counters: &mut BaichuanCounters,
) -> Result<Option<bool>, SessionError> {
    let Opened::Body(body) = frame.open(session)? else {
        return Ok(None);
    };
    // Binary mode is never entered (note 4), so what the payload says stays unknown.
    if !body.extension.is_empty() && parse_extension(&body.extension)?.binary_data {
        add(&mut counters.binary_messages, 1);
        return Err(SessionError::UnreadableEvent);
    }
    let alarms = parse_alarm_events(&body.payload)?;
    add(&mut counters.ignored_elements, alarms.ignored_elements);
    add(&mut counters.skipped_events, alarms.skipped_events);
    add(&mut counters.dropped_tokens, alarms.dropped_tokens);
    let mut level = None;
    let mut unreadable = alarms.skipped_event_of(channel);
    for event in &alarms.events {
        add(&mut counters.other_tokens, event.other_tokens());
        if event.channel_repeated || (event.channel_id == channel && event.status_repeated) {
            // It contradicts itself: whose event it is, or what it says, is not known.
            unreadable = true;
        } else if event.channel_id == channel {
            level = Some(level.unwrap_or(false) || event.is_motion());
            unreadable = unreadable || event.status_truncated;
        } else {
            add(&mut counters.other_channel_events, 1);
        }
    }
    if unreadable && level != Some(true) {
        return Err(SessionError::UnreadableEvent);
    }
    Ok(level)
}
