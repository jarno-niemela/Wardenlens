//! The opaque listing cursor: lower-case hex of `v1:<started_at_ms>:<id>:<camera>`.
//!
//! Decoding is a pass-list: the text must be exactly what [`encode`] produces for the values it
//! contains (canonical hex, canonical numbers, a valid camera id), so a hand-edited or foreign
//! cursor is refused rather than interpreted. The camera is part of the cursor and must equal the
//! camera being listed, so a cursor can never move a listing to another camera.

use std::fmt::Write as _;

use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{EventCursor, EventFilter, EventKind, EventShow};
use wardenlens_core::storage::SegmentCursor;
use wardenlens_core::time::UnixMs;

use crate::error::{CursorFault, IndexError};

/// Longest cursor text accepted: 2 hex digits for every byte of the longest payload
/// (`v1:` + 20 + `:` + 20 + `:` + 32) with room to spare.
const MAX_TOKEN_LEN: usize = 192;

/// Where a listing resumes: after the row `(started_at_ms, id)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Position {
    pub(crate) started_at_ms: i64,
    pub(crate) id: i64,
}

pub(crate) fn encode(camera: &CameraId, position: Position) -> SegmentCursor {
    let payload = format!(
        "v1:{}:{}:{}",
        position.started_at_ms,
        position.id,
        camera.as_str()
    );
    let mut token = String::with_capacity(payload.len().saturating_mul(2));
    for b in payload.bytes() {
        // ERR-4: writing to a `String` cannot fail.
        let _ = write!(token, "{b:02x}");
    }
    SegmentCursor::from_token(token)
}

fn unhex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c.saturating_sub(b'0')),
        b'a'..=b'f' => Some(c.saturating_sub(b'a').saturating_add(10)),
        _ => None,
    }
}

fn malformed() -> IndexError {
    IndexError::InvalidCursor(CursorFault::Malformed)
}

/// Decodes `cursor` for a listing of `camera`.
pub(crate) fn decode(camera: &CameraId, cursor: &SegmentCursor) -> Result<Position, IndexError> {
    let token = cursor.as_token().as_bytes();
    if token.len() > MAX_TOKEN_LEN {
        return Err(IndexError::InvalidCursor(CursorFault::TooLong));
    }
    if !token.len().is_multiple_of(2) {
        return Err(malformed());
    }
    let mut payload = Vec::with_capacity(token.len() / 2);
    for pair in token.as_chunks::<2>().0 {
        let (Some(hi), Some(lo)) = (
            pair.first().and_then(|c| unhex(*c)),
            pair.get(1).and_then(|c| unhex(*c)),
        ) else {
            return Err(malformed());
        };
        payload.push(hi << 4 | lo);
    }
    let text = std::str::from_utf8(&payload).map_err(|_| malformed())?;
    let mut parts = text.splitn(4, ':');
    let (Some("v1"), Some(started), Some(id), Some(cursor_camera)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(malformed());
    };
    let started: i64 = started.parse().map_err(|_| malformed())?;
    let id: i64 = id.parse().map_err(|_| malformed())?;
    if UnixMs::new(started).is_err() || id < 1 {
        return Err(malformed());
    }
    if CameraId::new(cursor_camera).is_err() {
        return Err(malformed());
    }
    let position = Position {
        started_at_ms: started,
        id,
    };
    // Canonical form: re-encoding gives back the same text (rejects `+5`, leading zeros, upper
    // case hex, anything else that parses to the same numbers).
    let parsed_camera = CameraId::new(cursor_camera).map_err(|_| malformed())?;
    if encode(&parsed_camera, position).as_token().as_bytes() != token {
        return Err(malformed());
    }
    if parsed_camera != *camera {
        return Err(IndexError::InvalidCursor(CursorFault::WrongCamera));
    }
    Ok(position)
}

// The event listing cursor (ticket #312, ADR 0007 section 8): the same canonical hex of
// `<version>:<started_at_ms>:<id>:<kind mask>:<from>:<to>:<camera>`. The version tells which verdicts
// the listing has (ADR 0017 section 8): `e1` is every event, as before verdicts existed, `e2s` all but
// the filtered ones and `e2f` only those. It carries the filter fields
// themselves (never a hash of them, which would not be stable across builds), so a cursor of
// another filter is recognised by comparing values. An absent `from`, `to` or camera is the empty
// text, which no number and no camera id can be.

/// The most bytes an event cursor can have: `e2s:` + 13 + `:` + 19 + `:` + 3 + `:` + 13 + `:` + 13
/// + `:` + 32 bytes of payload, in hex (204), under the 256 of `EventCursor`.
const _: () = assert!(
    (4 + 13 + 1 + 19 + 1 + 3 + 1 + 13 + 1 + 13 + 1 + 32) * 2
        <= wardenlens_core::events::MAX_CURSOR_BYTES
);

/// Where an event listing resumes: before the row `(started_at_ms, id)`, as the listing is newest
/// first.
pub(crate) type EventPosition = Position;

/// The filter fields as the cursor carries them.
#[derive(Debug, Clone, PartialEq, Eq)]
struct EventFilterFields {
    show: EventShow,
    mask: u16,
    from: Option<i64>,
    to: Option<i64>,
    camera: Option<String>,
}

/// The kind mask of a filter: bit `code` for every selected kind; every event kind when none.
pub(crate) fn kind_mask(filter: &EventFilter) -> u16 {
    let kinds = filter.kinds();
    if kinds.is_empty() {
        return EventKind::ALL
            .iter()
            .filter_map(|k| k.event_code())
            .fold(0u16, |m, c| m | (1u16 << c));
    }
    kinds
        .iter()
        .filter_map(|k| k.event_code())
        .fold(0u16, |m, c| m | (1u16 << c))
}

fn fields_of(filter: &EventFilter) -> EventFilterFields {
    EventFilterFields {
        show: filter.show(),
        mask: kind_mask(filter),
        from: filter.from().map(UnixMs::as_i64),
        to: filter.to().map(UnixMs::as_i64),
        camera: filter.camera().map(|c| c.as_str().to_owned()),
    }
}

/// The cursor version of a choice of verdicts.
fn version(show: EventShow) -> &'static str {
    match show {
        EventShow::All => "e1",
        EventShow::Shown => "e2s",
        EventShow::Filtered => "e2f",
    }
}

fn opt_num(n: Option<i64>) -> String {
    n.map_or_else(String::new, |v| v.to_string())
}

fn event_payload(fields: &EventFilterFields, position: Position) -> String {
    format!(
        "{}:{}:{}:{}:{}:{}:{}",
        version(fields.show),
        position.started_at_ms,
        position.id,
        fields.mask,
        opt_num(fields.from),
        opt_num(fields.to),
        fields.camera.as_deref().unwrap_or("")
    )
}

fn hex(payload: &str) -> String {
    let mut token = String::with_capacity(payload.len().saturating_mul(2));
    for b in payload.bytes() {
        // ERR-4: writing to a `String` cannot fail.
        let _ = write!(token, "{b:02x}");
    }
    token
}

/// The cursor that continues `filter`'s listing before `position`.
///
/// # Errors
/// [`IndexError::InvalidRecord`] if the token exceeds the cursor bound (cannot happen: the fields
/// are bounded, and a compile-time check pins it).
pub(crate) fn encode_event(
    filter: &EventFilter,
    position: Position,
) -> Result<EventCursor, IndexError> {
    EventCursor::from_token(hex(&event_payload(&fields_of(filter), position)))
        .map_err(|_| IndexError::InvalidRecord { field: "cursor" })
}

fn unhex_all(token: &[u8]) -> Option<Vec<u8>> {
    if !token.len().is_multiple_of(2) {
        return None;
    }
    let mut payload = Vec::with_capacity(token.len() / 2);
    for pair in token.as_chunks::<2>().0 {
        let hi = pair.first().and_then(|c| unhex(*c))?;
        let lo = pair.get(1).and_then(|c| unhex(*c))?;
        payload.push(hi << 4 | lo);
    }
    Some(payload)
}

fn parse_opt(text: &str) -> Result<Option<i64>, IndexError> {
    if text.is_empty() {
        return Ok(None);
    }
    let v: i64 = text.parse().map_err(|_| malformed())?;
    UnixMs::new(v).map_err(|_| malformed())?;
    Ok(Some(v))
}

/// Decodes `cursor` for a listing of `filter`.
///
/// # Errors
/// [`CursorFault::Malformed`] for anything that is not exactly what [`encode_event`] produces
/// (bad hex, version, number, camera or a non-canonical spelling), [`CursorFault::WrongFilter`]
/// for a well-formed cursor whose camera, kinds, range or choice of verdicts differ from `filter`'s.
pub(crate) fn decode_event(
    filter: &EventFilter,
    cursor: &EventCursor,
) -> Result<EventPosition, IndexError> {
    let token = cursor.as_token().as_bytes();
    let payload = unhex_all(token).ok_or_else(malformed)?;
    let text = std::str::from_utf8(&payload).map_err(|_| malformed())?;
    let mut parts = text.splitn(7, ':');
    let (Some(tag), Some(started), Some(id), Some(mask), Some(from), Some(to), Some(camera)) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return Err(malformed());
    };
    let show = EventShow::ALL
        .into_iter()
        .find(|s| version(*s) == tag)
        .ok_or_else(malformed)?;
    let started: i64 = started.parse().map_err(|_| malformed())?;
    let id: i64 = id.parse().map_err(|_| malformed())?;
    if UnixMs::new(started).is_err() || id < 1 {
        return Err(malformed());
    }
    let mask: u16 = mask.parse().map_err(|_| malformed())?;
    let camera = if camera.is_empty() {
        None
    } else {
        CameraId::new(camera).map_err(|_| malformed())?;
        Some(camera.to_owned())
    };
    let fields = EventFilterFields {
        show,
        mask,
        from: parse_opt(from)?,
        to: parse_opt(to)?,
        camera,
    };
    let position = Position {
        started_at_ms: started,
        id,
    };
    // Canonical form: re-encoding the parsed values gives back the same text (rejects `+5`,
    // leading zeros, `-0`, upper-case hex and anything else that parses to the same numbers).
    if hex(&event_payload(&fields, position)).as_bytes() != token {
        return Err(malformed());
    }
    if fields != fields_of(filter) {
        return Err(IndexError::InvalidCursor(CursorFault::WrongFilter));
    }
    Ok(position)
}
