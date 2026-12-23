//! The incremental `multipart/x-mixed-replace` parser (ADR 0002 section 3, ADR 0012 section 5.2
//! as amended by #282; framing facts are cited as `note N.N` = `docs/protocols/dahua-cgi.md`).
//!
//! The stream the camera sends after its HTTP header is: an optional preamble (the camera echoes
//! its own response header into the body, about 190 bytes, note 3.3), then for each part a
//! delimiter line (`--boundary`, or the `-- boundary` variant, note 4.1), a header block
//! (`Content-Type: text/plain` and usually `Content-Length: n`, note 4.2), a blank line and the
//! body holding `Code=..;action=..;index=..` (note 5).
//!
//! **The delimiter is authoritative** for where a part ends (the #282 tolerance ruling on note
//! Q4). `Content-Length` is optional and only an early-emit hint:
//!
//! * the camera writes the delimiter of the next part only when that part is ready (note 4.1), so
//!   a part is emitted before its delimiter, but only when `Content-Length` body bytes have
//!   arrived **and the byte right after them is a line end** (CRLF or LF; a lone CR waits for one
//!   more byte). If that byte is anything else the length is wrong: no early emit, the part ends
//!   at the delimiter, its delimiter-delimited body is used and the mismatch is counted in
//!   [`Stats::length_mismatches`], not fatal;
//! * without `Content-Length`, or when the delimiter shows up before `Content-Length` bytes, the
//!   part ends at the delimiter and the delimiter-delimited body is used (note 4.3);
//! * one rule decides what a line is in every state (preamble, header block, body): a line that
//!   is the boundary exactly (`--b` or `-- b`, optionally closed by `--`) is a delimiter, a line
//!   that starts with those bytes and goes on is `MalformedDelimiter`, anything else is text;
//! * the blank line after the headers is optional: the header block ends at the first line that
//!   is not a `Name: value` line, and the search for its end never crosses a delimiter line
//!   (note 4.3, the truncation of an event to a heartbeat's length);
//! * the header block is bounded by [`MAX_HEADER_BLOCK_BYTES`] and the body by
//!   [`MAX_PART_BODY_BYTES`], whatever `Content-Length` says.
//!
//! Bytes are fed in any split with [`Parser::push`]. The parser never holds more than
//! [`MAX_BUFFERED_BYTES`]: one buffer of that size is allocated when the parser is built and is
//! used for either the current header line or the current body, never for both, and a claimed
//! length is checked against the cap before a single byte is waited for.

use crate::boundary::Boundary;
use crate::error::Error;
use crate::event::{Action, Code, Event, Malformed, parse_body};

/// Bytes the preamble (the echoed response header) may take before the first delimiter.
pub const MAX_PREAMBLE_BYTES: usize = 8192;
/// Largest header block of one part, in bytes, including its blank line.
pub const MAX_HEADER_BLOCK_BYTES: usize = 8192;
/// Most header lines of one part.
pub const MAX_HEADERS: usize = 32;
/// Largest part body, in bytes: the bytes from the end of the headers to the line end before the
/// next delimiter, whatever the part's `Content-Length` says.
pub const MAX_PART_BODY_BYTES: usize = 8192;
/// A body is followed by its line end (CRLF) before the delimiter; the buffer holds it too.
const LINE_END_SLACK: usize = 2;
const BODY_WITH_LINE_END: usize = MAX_PART_BODY_BYTES.saturating_add(LINE_END_SLACK);
/// The parser never buffers more than this: the larger of the header block cap and the body cap
/// plus its line end.
pub const MAX_BUFFERED_BYTES: usize = if MAX_HEADER_BLOCK_BYTES > BODY_WITH_LINE_END {
    MAX_HEADER_BLOCK_BYTES
} else {
    BODY_WITH_LINE_END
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
    /// Parts whose `Content-Length` disagreed with the delimiter-delimited body (note 4.3):
    /// shorter, longer, or counting the line end that precedes the delimiter. Not fatal.
    pub length_mismatches: u64,
}

/// A delimiter candidate: how many bytes of `--boundary` (or `-- boundary`) matched at a line
/// start. Only counters are kept; the matched bytes are re-derived if the candidate fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cand {
    matched: usize,
    spaced: bool,
}

impl Cand {
    const NONE: Self = Self {
        matched: 0,
        spaced: false,
    };
    const FIRST_DASH: Self = Self {
        matched: 1,
        spaced: false,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tail {
    /// The boundary was read; a line end or `--` must follow.
    Start,
    /// A CR of the line end was read.
    Cr,
    /// The first dash of `--` was read.
    Dash,
    /// `--` was read: the closing delimiter's line end must follow.
    CloseStart,
    /// The closing delimiter's CR was read.
    CloseCr,
}

/// Where a delimiter candidate is: matching `--boundary`, or reading what follows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DState {
    Prefix(Cand),
    Tail(Tail),
}

/// The outcome of one byte of the delimiter rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Delim {
    Prefix(Cand),
    Tail(Tail),
    /// A delimiter line, line end read.
    Delimiter,
    /// A closing delimiter line (`--b--`), line end read.
    Close,
    /// The line starts with the boundary and goes on: an error in every state.
    Malformed,
    /// Not a delimiter: the bytes read so far are text.
    Text,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Head {
    block_len: usize,
    headers: usize,
    content_length: Option<usize>,
    /// `Some(is_text_plain)` once a `Content-Type` was seen.
    content_type: Option<bool>,
    /// The current line has a colon after a token name so far.
    colon_seen: bool,
    /// The current line began like a delimiter line and has held a byte no header name may hold.
    bad_name: bool,
}

impl Head {
    const NEW: Self = Self {
        block_len: 0,
        headers: 0,
        content_length: None,
        content_type: None,
        colon_seen: false,
        bad_name: false,
    };
}

/// A part body being read (or, after the early emit, being skipped to its delimiter).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Body {
    /// The declared `Content-Length`, if any.
    want: Option<usize>,
    cand: Cand,
    line_start: bool,
    /// Body bytes consumed so far, line ends included, a pending delimiter candidate excluded.
    consumed: usize,
    /// Length of the line end (0, 1 or 2) the consumed bytes end with.
    nl: usize,
    /// The consumed bytes end with a lone CR.
    cr: bool,
    /// `Some(len)` once the part was emitted before its delimiter: `len` is the body length
    /// emitted. Later bytes are counted, not buffered.
    emitted: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// The preamble: looking for the first delimiter at a line start.
    Seek {
        cand: Cand,
        skipped: usize,
        line_start: bool,
    },
    AfterDelimiter(Tail),
    Headers(Head),
    Body(Body),
    Closed,
    Failed(Error),
}

const SEEK_START: State = State::Seek {
    cand: Cand::NONE,
    skipped: 0,
    line_start: true,
};

/// The incremental parser. One per connection; build a new one on reconnect.
#[derive(Debug)]
pub struct Parser {
    /// The boundary, without the leading `--`.
    boundary: Vec<u8>,
    buf: Vec<u8>,
    state: State,
    stats: Stats,
}

/// RFC 9110 `tchar`: the bytes a header name may hold.
fn is_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

/// The line end the bytes finish with: (length 0..=2, ends with a lone CR).
fn line_end_of(bytes: &[u8]) -> (usize, bool) {
    if bytes.ends_with(b"\r\n") {
        (2, false)
    } else if bytes.ends_with(b"\n") {
        (1, false)
    } else {
        (0, bytes.ends_with(b"\r"))
    }
}

impl Parser {
    /// A parser for a stream that uses `boundary`.
    #[must_use]
    pub fn new(boundary: &Boundary) -> Self {
        Self {
            boundary: boundary.as_bytes().to_vec(),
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

    /// Consume one byte of `input` in the current state.
    fn step(&mut self, input: &mut &[u8], out: &mut Vec<Event>) -> Result<(), Error> {
        let state = self.state;
        if let State::Closed = state {
            *input = &[];
            return Ok(());
        }
        if let State::Failed(e) = state {
            return Err(e);
        }
        let Some((&b, rest)) = input.split_first() else {
            return Ok(());
        };
        *input = rest;
        self.state = match state {
            State::Closed | State::Failed(_) => state,
            State::Seek {
                cand,
                skipped,
                line_start,
            } => self.seek_byte(cand, skipped, line_start, b)?,
            State::AfterDelimiter(tail) => match self.delim_step(DState::Tail(tail), b) {
                Delim::Tail(next) => State::AfterDelimiter(next),
                Delim::Delimiter => State::Headers(Head::NEW),
                Delim::Close => State::Closed,
                // A tail step never ends in a prefix or in text; both are refused all the same.
                Delim::Prefix(_) | Delim::Malformed | Delim::Text => {
                    return Err(Error::MalformedDelimiter);
                }
            },
            State::Headers(head) => self.header_byte(head, b, out)?,
            State::Body(body) => self.body_byte(body, b, out)?,
        };
        Ok(())
    }

    /// The one delimiter rule, one byte at a time; every state uses it (the preamble, the
    /// header block through [`Self::classify_line`], the body). A delimiter is `--` then the
    /// boundary, or `--`, one space, then the boundary (note 4.1), then a line end (CRLF or LF,
    /// note 4.4), or `--` and a line end for the closing form (the close is not documented, 4.1).
    /// A line that goes on after the boundary (`--bX`, `--b--X`, `--b `) is `Malformed`; a line
    /// that stops matching before the boundary is complete is `Text`.
    fn delim_step(&self, state: DState, b: u8) -> Delim {
        match state {
            DState::Prefix(cand) => self.prefix_step(cand, b),
            DState::Tail(tail) => match (tail, b) {
                (Tail::Start | Tail::Cr, b'\n') => Delim::Delimiter,
                (Tail::Start, b'\r') => Delim::Tail(Tail::Cr),
                (Tail::Start, b'-') => Delim::Tail(Tail::Dash),
                (Tail::Dash, b'-') => Delim::Tail(Tail::CloseStart),
                (Tail::CloseStart | Tail::CloseCr, b'\n') => Delim::Close,
                (Tail::CloseStart, b'\r') => Delim::Tail(Tail::CloseCr),
                _ => Delim::Malformed,
            },
        }
    }

    /// Advance the match of `--boundary` (or `-- boundary`) by `b`.
    fn prefix_step(&self, cand: Cand, b: u8) -> Delim {
        let m = cand.matched;
        let mut next = cand;
        if m < 2 {
            if b != b'-' {
                return Delim::Text;
            }
        } else if m == 2 && !cand.spaced && b == b' ' && self.boundary.first() != Some(&b' ') {
            next.spaced = true;
        } else {
            let j = m.saturating_sub(2).saturating_sub(usize::from(cand.spaced));
            if self.boundary.get(j) != Some(&b) {
                return Delim::Text;
            }
        }
        next.matched = m.saturating_add(1);
        let total = self
            .boundary
            .len()
            .saturating_add(2)
            .saturating_add(usize::from(next.spaced));
        if next.matched >= total {
            Delim::Tail(Tail::Start)
        } else {
            Delim::Prefix(next)
        }
    }

    /// What a whole line (no `\n`, an optional trailing CR) is, by the same rule: the line is run
    /// through [`Self::delim_step`] followed by its line end.
    fn classify_line(&self, line: &[u8]) -> Delim {
        let mut state = DState::Prefix(Cand::NONE);
        for &b in line.iter().chain(std::iter::once(&b'\n')) {
            match self.delim_step(state, b) {
                Delim::Prefix(c) => state = DState::Prefix(c),
                Delim::Tail(t) => state = DState::Tail(t),
                done => return done,
            }
        }
        Delim::Text
    }

    /// The `i`th byte of a failed candidate (the candidate holds no newline).
    fn prefix_byte(&self, cand: Cand, i: usize) -> u8 {
        if i < 2 {
            b'-'
        } else if cand.spaced && i == 2 {
            b' '
        } else {
            let j = i.saturating_sub(2).saturating_sub(usize::from(cand.spaced));
            self.boundary.get(j).copied().unwrap_or(b'-')
        }
    }

    /// One byte of the delimiter search in the preamble. Only counters are kept.
    fn seek_byte(
        &self,
        mut cand: Cand,
        mut skipped: usize,
        mut line_start: bool,
        b: u8,
    ) -> Result<State, Error> {
        if cand.matched > 0 {
            match self.delim_step(DState::Prefix(cand), b) {
                Delim::Tail(tail) => return Ok(State::AfterDelimiter(tail)),
                Delim::Prefix(next) => {
                    return Ok(State::Seek {
                        cand: next,
                        skipped,
                        line_start,
                    });
                }
                // A prefix step ends in a tail, a longer prefix or text; the rest is refused.
                Delim::Delimiter | Delim::Close | Delim::Malformed => {
                    return Err(Error::MalformedDelimiter);
                }
                Delim::Text => {
                    // The prefix was not a delimiter after all. A delimiter must start a line
                    // and the prefix holds no newline, so the next candidate start is `b` itself.
                    skipped = skipped.saturating_add(cand.matched);
                    cand = Cand::NONE;
                    line_start = false;
                }
            }
        }
        if line_start && b == b'-' {
            cand = Cand::FIRST_DASH;
        } else {
            skipped = skipped.saturating_add(1);
            line_start = b == b'\n';
        }
        if skipped > MAX_PREAMBLE_BYTES {
            return Err(Error::PreambleTooLong {
                max: MAX_PREAMBLE_BYTES,
            });
        }
        Ok(State::Seek {
            cand,
            skipped,
            line_start,
        })
    }

    /// One byte of a part's header block. Only the current line is buffered. A line that cannot
    /// be a `Name: value` header ends the block and starts the body (note 4.3).
    fn header_byte(&mut self, mut head: Head, b: u8, out: &mut Vec<Event>) -> Result<State, Error> {
        head.block_len = head.block_len.saturating_add(1);
        if head.block_len > MAX_HEADER_BLOCK_BYTES {
            return Err(Error::HeaderBlockTooLarge {
                max: MAX_HEADER_BLOCK_BYTES,
            });
        }
        if b == b'\n' {
            return self.header_line_end(head, out);
        }
        if !head.colon_seen {
            // A line that starts with `-` may be the next delimiter (`-- boundary` holds a
            // space), so it is judged at its line end, never early.
            let maybe_delimiter = self.buf.first() == Some(&b'-');
            if b == b':' {
                if self.buf.is_empty() {
                    return self.line_becomes_body(&head, b, out);
                }
                head.colon_seen = true;
            } else if !is_tchar(b) && b != b'\r' {
                if !maybe_delimiter {
                    return self.line_becomes_body(&head, b, out);
                }
                head.bad_name = true;
            }
        }
        // `block_len` bounds the line, and the buffer holds `MAX_BUFFERED_BYTES` >= that.
        self.buf.push(b);
        Ok(State::Headers(head))
    }

    /// The current header line is complete (its `\n` was just read).
    fn header_line_end(&mut self, mut head: Head, out: &mut Vec<Event>) -> Result<State, Error> {
        enum Line {
            Blank,
            Delimiter { close: bool },
            Header,
            Other,
        }
        let line = self.buf.strip_suffix(b"\r").unwrap_or(&self.buf);
        let kind = if line.is_empty() {
            Line::Blank
        } else {
            match self.classify_line(&self.buf) {
                Delim::Delimiter => Line::Delimiter { close: false },
                Delim::Close => Line::Delimiter { close: true },
                Delim::Malformed => return Err(Error::MalformedDelimiter),
                Delim::Text | Delim::Prefix(_) | Delim::Tail(_) => {
                    if head.colon_seen && !head.bad_name {
                        Line::Header
                    } else {
                        Line::Other
                    }
                }
            }
        };
        match kind {
            Line::Blank => {
                Self::finish_headers(&head)?;
                self.buf.clear();
                Ok(Self::start_body(&head))
            }
            Line::Delimiter { close } => {
                // The headers ran into the next delimiter: the part has no body. The search for
                // the end of the headers never crosses it (note 4.3).
                Self::finish_headers(&head)?;
                self.buf.clear();
                self.count(&parse_body(&[]));
                if head.content_length.is_some_and(|n| n > 0) {
                    self.stats.length_mismatches = self.stats.length_mismatches.saturating_add(1);
                }
                Ok(if close {
                    State::Closed
                } else {
                    State::Headers(Head::NEW)
                })
            }
            Line::Header => {
                head.headers = head.headers.saturating_add(1);
                if head.headers > MAX_HEADERS {
                    return Err(Error::TooManyHeaders { max: MAX_HEADERS });
                }
                let line = self.buf.strip_suffix(b"\r").unwrap_or(&self.buf);
                apply_header(&mut head, line)?;
                self.buf.clear();
                head.colon_seen = false;
                head.bad_name = false;
                Ok(State::Headers(head))
            }
            Line::Other => self.line_becomes_body(&head, b'\n', out),
        }
    }

    /// The current line is not a header: it is the first line of the body (the blank line was
    /// missing, note 4.3). `b` is the byte just read and is not yet in the buffer.
    fn line_becomes_body(
        &mut self,
        head: &Head,
        b: u8,
        out: &mut Vec<Event>,
    ) -> Result<State, Error> {
        Self::finish_headers(head)?;
        // `block_len` bounds the line, and the buffer holds `MAX_BUFFERED_BYTES` >= that.
        self.buf.push(b);
        let (nl, cr) = line_end_of(&self.buf);
        let mut body = Body {
            want: head.content_length,
            cand: Cand::NONE,
            line_start: nl > 0,
            consumed: self.buf.len(),
            nl,
            cr,
            emitted: None,
        };
        self.maybe_emit(&mut body, out);
        Ok(State::Body(body))
    }

    /// The header block is over: `Content-Type: text/plain` is required.
    fn finish_headers(head: &Head) -> Result<(), Error> {
        match head.content_type {
            None => Err(Error::MissingContentType),
            Some(false) => Err(Error::UnexpectedContentType),
            Some(true) => Ok(()),
        }
    }

    /// The blank line after the headers was read: the body starts.
    fn start_body(head: &Head) -> State {
        let body = Body {
            want: head.content_length,
            cand: Cand::NONE,
            line_start: true,
            consumed: 0,
            nl: 0,
            cr: false,
            emitted: None,
        };
        State::Body(body)
    }

    /// Emit the part now when `Content-Length` body bytes have arrived **and a line end follows
    /// them**: the camera sends nothing after a body until the next part is ready (note 4.1), so
    /// waiting for the delimiter would hold the event back. A lone CR at the end waits for one
    /// more byte. If the byte after the `Content-Length` bytes is anything else, the length is
    /// wrong: nothing is emitted here and the delimiter-delimited body is used (note 4.3).
    ///
    /// Called right after a body byte was consumed; a part is emitted at most once.
    fn maybe_emit(&mut self, body: &mut Body, out: &mut Vec<Event>) {
        if body.emitted.is_some() || body.nl == 0 {
            return;
        }
        let len = body.consumed.saturating_sub(body.nl);
        if body.want != Some(len) {
            return;
        }
        self.buf.truncate(len);
        self.finish_part(out);
        body.emitted = Some(len);
    }

    /// Account one body byte. Refuses a body past the cap before anything is buffered.
    fn body_literal(&mut self, body: &mut Body, b: u8) -> Result<(), Error> {
        let consumed = body.consumed.saturating_add(1);
        let (nl, cr) = if b == b'\n' {
            (if body.cr { 2 } else { 1 }, false)
        } else {
            (0, b == b'\r')
        };
        let len = consumed.saturating_sub(nl).saturating_sub(usize::from(cr));
        if len > MAX_PART_BODY_BYTES {
            return Err(Error::MissingBoundary {
                max: MAX_PART_BODY_BYTES,
            });
        }
        body.consumed = consumed;
        body.nl = nl;
        body.cr = cr;
        body.line_start = b == b'\n';
        if body.emitted.is_none() {
            // `len` <= the cap and a line end is at most 2 bytes: within `MAX_BUFFERED_BYTES`.
            self.buf.push(b);
        }
        Ok(())
    }

    /// One byte of a part body: a delimiter at a line start ends the part.
    fn body_byte(&mut self, mut body: Body, b: u8, out: &mut Vec<Event>) -> Result<State, Error> {
        if body.cand.matched > 0 {
            match self.delim_step(DState::Prefix(body.cand), b) {
                Delim::Tail(tail) => return Ok(self.end_part(&body, tail, out)),
                Delim::Prefix(next) => {
                    body.cand = next;
                    return Ok(State::Body(body));
                }
                // A prefix step ends in a tail, a longer prefix or text; the rest is refused.
                Delim::Delimiter | Delim::Close | Delim::Malformed => {
                    return Err(Error::MalformedDelimiter);
                }
                Delim::Text => {
                    let cand = body.cand;
                    body.cand = Cand::NONE;
                    for i in 0..cand.matched {
                        let p = self.prefix_byte(cand, i);
                        self.body_literal(&mut body, p)?;
                    }
                }
            }
        }
        if body.line_start && b == b'-' {
            body.cand = Cand::FIRST_DASH;
            return Ok(State::Body(body));
        }
        self.body_literal(&mut body, b)?;
        self.maybe_emit(&mut body, out);
        Ok(State::Body(body))
    }

    /// The delimiter that ends the part was read.
    fn end_part(&mut self, body: &Body, tail: Tail, out: &mut Vec<Event>) -> State {
        // A delimiter starts a line, so the consumed bytes end with a line end or are empty.
        let len = body.consumed.saturating_sub(body.nl);
        if let Some(emitted) = body.emitted {
            if len != emitted {
                self.stats.length_mismatches = self.stats.length_mismatches.saturating_add(1);
            }
        } else {
            self.buf.truncate(len);
            if body.want.is_some_and(|w| w != len) {
                self.stats.length_mismatches = self.stats.length_mismatches.saturating_add(1);
            }
            self.finish_part(out);
        }
        self.buf.clear();
        State::AfterDelimiter(tail)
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

/// Apply a header line that has a token name and a colon.
fn apply_header(head: &mut Head, line: &[u8]) -> Result<(), Error> {
    let Some(colon) = line.iter().position(|b| *b == b':') else {
        return Ok(());
    };
    let name = line.get(..colon).unwrap_or_default();
    let value = colon
        .checked_add(1)
        .and_then(|i| line.get(i..))
        .unwrap_or_default();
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
