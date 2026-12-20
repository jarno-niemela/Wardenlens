//! The incremental `multipart/x-mixed-replace` parser (ADR 0002 section 3, ADR 0012 section 5.2).
//!
//! The stream the camera sends after its HTTP header is: an optional preamble (the camera echoes
//! its own response header into the body, about 190 bytes), then for each part
//! `--boundary CRLF`, a header block (`Content-Type: text/plain`, `Content-Length: n`), a blank
//! line and exactly `n` body bytes holding `Code=..;action=..;index=..`.
//!
//! Bytes are fed in any split with [`Parser::push`]. The parser never holds more than
//! [`MAX_BUFFERED_BYTES`]: one buffer of that size is allocated when the parser is built and is
//! used for either the current header line or the current body, never for both, and a claimed
//! length is checked against the cap before a single byte is waited for.

use crate::boundary::Boundary;
use crate::error::Error;
use crate::event::{Event, Malformed, parse_body};

/// Bytes the preamble (the echoed response header) may take before the first delimiter.
pub const MAX_PREAMBLE_BYTES: usize = 8192;
/// Bytes other than a delimiter allowed between a part body and the next delimiter (the CRLF
/// that ends a body is 2).
pub const MAX_GAP_BYTES: usize = 16;
/// Largest header block of one part, in bytes, including its blank line.
pub const MAX_HEADER_BLOCK_BYTES: usize = 8192;
/// Most header lines of one part.
pub const MAX_HEADERS: usize = 32;
/// Largest part body, in bytes.
pub const MAX_PART_BODY_BYTES: usize = 8192;
/// The parser never buffers more than this: the larger of the header block and the body caps.
pub const MAX_BUFFERED_BYTES: usize = if MAX_HEADER_BLOCK_BYTES > MAX_PART_BODY_BYTES {
    MAX_HEADER_BLOCK_BYTES
} else {
    MAX_PART_BODY_BYTES
};

/// Counters a caller can export. Every part that gave no event is counted here, none is dropped
/// silently.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Stats {
    /// Parts whose framing completed.
    pub parts: u64,
    /// Events emitted (`parts - malformed_parts`).
    pub events: u64,
    /// Events whose code is [`crate::Code::Other`].
    pub other_codes: u64,
    /// Events whose action is [`crate::Action::Other`].
    pub other_actions: u64,
    /// Parts whose body held no usable `Code=..;action=..` line. The framing was sound, so the
    /// stream goes on.
    pub malformed_parts: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Gap {
    Preamble,
    BetweenParts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tail {
    Start,
    Cr,
    Dash,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Head {
    block_len: usize,
    headers: usize,
    content_length: Option<usize>,
    /// `Some(is_text_plain)` once a `Content-Type` was seen.
    content_type: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Seek {
        gap: Gap,
        matched: usize,
        skipped: usize,
        line_start: bool,
    },
    AfterDelimiter(Tail),
    Headers(Head),
    Body {
        want: usize,
    },
    Closed,
    Failed(Error),
}

const SEEK_START: State = State::Seek {
    gap: Gap::Preamble,
    matched: 0,
    skipped: 0,
    line_start: true,
};

/// The incremental parser. One per connection; build a new one on reconnect.
#[derive(Debug)]
pub struct Parser {
    /// `--` followed by the boundary.
    delimiter: Vec<u8>,
    buf: Vec<u8>,
    state: State,
    stats: Stats,
}

impl Parser {
    /// A parser for a stream that uses `boundary`.
    #[must_use]
    pub fn new(boundary: &Boundary) -> Self {
        let mut delimiter = Vec::with_capacity(boundary.as_bytes().len().saturating_add(2));
        delimiter.extend_from_slice(b"--");
        delimiter.extend_from_slice(boundary.as_bytes());
        Self {
            delimiter,
            buf: Vec::with_capacity(MAX_BUFFERED_BYTES),
            state: SEEK_START,
            stats: Stats::default(),
        }
    }

    /// Feed the next bytes of the stream, in any split. Events are appended to `out`; at most
    /// one per part, so `out` grows by less than `input.len()` entries.
    ///
    /// # Errors
    /// An [`Error`] for a framing failure. The parser is then finished and returns the same
    /// error for every later call; close the connection and reconnect.
    pub fn push(&mut self, mut input: &[u8], out: &mut Vec<Event>) -> Result<(), Error> {
        if let State::Failed(e) = self.state {
            return Err(e);
        }
        while !input.is_empty() {
            if let Err(e) = self.step(&mut input, out) {
                self.state = State::Failed(e);
                self.buf.clear();
                return Err(e);
            }
        }
        Ok(())
    }

    /// Bytes held in the parser's buffer now. Never more than [`MAX_BUFFERED_BYTES`].
    #[must_use]
    pub fn buffered_len(&self) -> usize {
        self.buf.len()
    }

    /// The buffer's allocated capacity, fixed at [`MAX_BUFFERED_BYTES`] for the parser's life.
    #[must_use]
    pub fn buffer_capacity(&self) -> usize {
        self.buf.capacity()
    }

    /// The counters.
    #[must_use]
    pub fn stats(&self) -> Stats {
        self.stats
    }

    /// True after the closing delimiter (`--boundary--`). Later bytes are discarded unread, not
    /// buffered.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.state == State::Closed
    }

    /// Consume some of `input` in the current state.
    fn step(&mut self, input: &mut &[u8], out: &mut Vec<Event>) -> Result<(), Error> {
        let state = self.state;
        self.state = match state {
            State::Closed => {
                *input = &[];
                State::Closed
            }
            State::Failed(e) => return Err(e),
            State::Body { want } => {
                let need = want.saturating_sub(self.buf.len());
                let take = need.min(input.len());
                let (now, rest) = input.split_at_checked(take).unwrap_or((&[], &[]));
                self.buf.extend_from_slice(now);
                *input = rest;
                if self.buf.len() >= want {
                    self.finish_part(out);
                    State::Seek {
                        gap: Gap::BetweenParts,
                        matched: 0,
                        skipped: 0,
                        line_start: true,
                    }
                } else {
                    state
                }
            }
            State::Seek {
                gap,
                matched,
                skipped,
                line_start,
            } => {
                let Some((&b, rest)) = input.split_first() else {
                    return Ok(());
                };
                *input = rest;
                self.seek(gap, matched, skipped, line_start, b)?
            }
            State::AfterDelimiter(tail) => {
                let Some((&b, rest)) = input.split_first() else {
                    return Ok(());
                };
                *input = rest;
                match (tail, b) {
                    (Tail::Start | Tail::Cr, b'\n') => State::Headers(Head {
                        block_len: 0,
                        headers: 0,
                        content_length: None,
                        content_type: None,
                    }),
                    (Tail::Start, b'\r') => State::AfterDelimiter(Tail::Cr),
                    (Tail::Start, b'-') => State::AfterDelimiter(Tail::Dash),
                    (Tail::Dash, b'-') => State::Closed,
                    _ => return Err(Error::MalformedDelimiter),
                }
            }
            State::Headers(head) => {
                let Some((&b, rest)) = input.split_first() else {
                    return Ok(());
                };
                *input = rest;
                self.header_byte(head, b)?
            }
        };
        Ok(())
    }

    /// One byte of the delimiter search. Only counters are kept, nothing is buffered.
    fn seek(
        &self,
        gap: Gap,
        mut matched: usize,
        mut skipped: usize,
        mut line_start: bool,
        b: u8,
    ) -> Result<State, Error> {
        if matched > 0 {
            if self.delimiter.get(matched) == Some(&b) {
                matched = matched.saturating_add(1);
                if matched == self.delimiter.len() {
                    return Ok(State::AfterDelimiter(Tail::Start));
                }
                return Ok(State::Seek {
                    gap,
                    matched,
                    skipped,
                    line_start,
                });
            }
            // The prefix was not a delimiter after all. A delimiter must start a line and the
            // prefix holds no newline, so the next candidate start is `b` itself.
            skipped = skipped.saturating_add(matched);
            matched = 0;
            line_start = false;
        }
        if line_start && b == b'-' {
            matched = 1;
        } else {
            skipped = skipped.saturating_add(1);
            line_start = b == b'\n';
        }
        let max = match gap {
            Gap::Preamble => MAX_PREAMBLE_BYTES,
            Gap::BetweenParts => MAX_GAP_BYTES,
        };
        if skipped > max {
            return Err(match gap {
                Gap::Preamble => Error::PreambleTooLong { max },
                Gap::BetweenParts => Error::MissingBoundary { max },
            });
        }
        Ok(State::Seek {
            gap,
            matched,
            skipped,
            line_start,
        })
    }

    /// One byte of a part's header block. Only the current line is buffered.
    fn header_byte(&mut self, mut head: Head, b: u8) -> Result<State, Error> {
        head.block_len = head.block_len.saturating_add(1);
        if head.block_len > MAX_HEADER_BLOCK_BYTES {
            return Err(Error::HeaderBlockTooLarge {
                max: MAX_HEADER_BLOCK_BYTES,
            });
        }
        if b != b'\n' {
            // `block_len` bounds the line, and the buffer holds `MAX_BUFFERED_BYTES` >= that.
            self.buf.push(b);
            return Ok(State::Headers(head));
        }
        let line = self.buf.strip_suffix(b"\r").unwrap_or(&self.buf);
        if line.is_empty() {
            let length = head.content_length.ok_or(Error::MissingContentLength)?;
            match head.content_type {
                None => return Err(Error::MissingContentType),
                Some(false) => return Err(Error::UnexpectedContentType),
                Some(true) => {}
            }
            self.buf.clear();
            if length == 0 {
                self.finish_part_empty();
                return Ok(State::Seek {
                    gap: Gap::BetweenParts,
                    matched: 0,
                    skipped: 0,
                    line_start: true,
                });
            }
            return Ok(State::Body { want: length });
        }
        head.headers = head.headers.saturating_add(1);
        if head.headers > MAX_HEADERS {
            return Err(Error::TooManyHeaders { max: MAX_HEADERS });
        }
        apply_header(&mut head, line)?;
        self.buf.clear();
        Ok(State::Headers(head))
    }

    fn finish_part_empty(&mut self) {
        self.buf.clear();
        self.count(&parse_body(&[]));
    }

    fn finish_part(&mut self, out: &mut Vec<Event>) {
        let result = parse_body(&self.buf);
        self.buf.clear();
        self.count(&result);
        if let Ok(event) = result {
            out.push(event);
        }
    }

    fn count(&mut self, result: &Result<Event, Malformed>) {
        use crate::event::{Action, Code};
        self.stats.parts = self.stats.parts.saturating_add(1);
        match result {
            Ok(e) => {
                self.stats.events = self.stats.events.saturating_add(1);
                if e.code == Code::Other {
                    self.stats.other_codes = self.stats.other_codes.saturating_add(1);
                }
                if e.action == Action::Other {
                    self.stats.other_actions = self.stats.other_actions.saturating_add(1);
                }
            }
            Err(_) => {
                self.stats.malformed_parts = self.stats.malformed_parts.saturating_add(1);
            }
        }
    }
}

fn trim_ws(mut s: &[u8]) -> &[u8] {
    while let [first, rest @ ..] = s {
        if *first == b' ' || *first == b'\t' {
            s = rest;
        } else {
            break;
        }
    }
    while let [rest @ .., last] = s {
        if *last == b' ' || *last == b'\t' {
            s = rest;
        } else {
            break;
        }
    }
    s
}

/// Parse a `Content-Length` value with checked arithmetic. A value too large for `u64` counts
/// as `u64::MAX`; the cap check then refuses it without allocating.
fn parse_content_length(v: &[u8]) -> Result<usize, Error> {
    let v = trim_ws(v);
    if v.is_empty() || !v.iter().all(u8::is_ascii_digit) {
        return Err(Error::InvalidContentLength);
    }
    let mut n: u64 = 0;
    for d in v {
        let digit = u64::from(d.saturating_sub(b'0'));
        n = n
            .checked_mul(10)
            .and_then(|n| n.checked_add(digit))
            .unwrap_or(u64::MAX);
        if n == u64::MAX {
            break;
        }
    }
    let max = u64::try_from(MAX_PART_BODY_BYTES).unwrap_or(u64::MAX);
    match usize::try_from(n) {
        Ok(len) if n <= max => Ok(len),
        _ => Err(Error::PartTooLarge {
            claimed: n,
            max: MAX_PART_BODY_BYTES,
        }),
    }
}

fn apply_header(head: &mut Head, line: &[u8]) -> Result<(), Error> {
    if matches!(line.first(), Some(b' ' | b'\t')) {
        return Err(Error::MalformedHeader);
    }
    let colon = line
        .iter()
        .position(|b| *b == b':')
        .ok_or(Error::MalformedHeader)?;
    let name = line.get(..colon).unwrap_or_default();
    let value = colon
        .checked_add(1)
        .and_then(|i| line.get(i..))
        .unwrap_or_default();
    if name.is_empty() {
        return Err(Error::MalformedHeader);
    }
    if name.eq_ignore_ascii_case(b"content-length") {
        if head.content_length.is_some() {
            return Err(Error::DuplicateHeader);
        }
        head.content_length = Some(parse_content_length(value)?);
    } else if name.eq_ignore_ascii_case(b"content-type") {
        if head.content_type.is_some() {
            return Err(Error::DuplicateHeader);
        }
        let media = value.split(|b| *b == b';').next().unwrap_or_default();
        head.content_type = Some(trim_ws(media).eq_ignore_ascii_case(b"text/plain"));
    }
    Ok(())
}
