//! Dahua CGI `eventManager` stream parser (ADR 0002 section 3, ADR 0012 section 5.2).
//!
//! Pure and incremental: no I/O, no clock, no dependency on another workspace crate. Feed the
//! response body of `GET /cgi-bin/eventManager.cgi?action=attach&codes=[All]` to [`Parser::push`]
//! in whatever pieces the socket delivers and collect typed [`Event`]s. The connection, HTTP
//! Digest and the `SignalSource` come with later tasks.
//!
//! Protocol facts: `docs/protocols/dahua-cgi.md`; what this crate implements of them:
//! `docs/drivers/wardenlens-dahua.md`.
//!
//! Everything the camera sends is untrusted (SEC-2, SEC-3). The caps below are checked before
//! anything is buffered or waited for; see the constants on [`Parser`]'s module.
//!
//! Out of scope here, left to the connection task: the 256 parts per second limit (it needs a
//! clock; [`Stats::parts`] is the counter to rate-limit on) and the read-idle and liveness checks.
//!
//! What ends the stream: a framing failure is an [`Error`] (close and reconnect). A part whose
//! body is not an event line is counted in [`Stats::malformed_parts`] and skipped; a code or an
//! action the parser does not know is [`Code::Other`] or [`Action::Other`], counted in
//! [`Stats::other_codes`] and [`Stats::other_actions`].
//!
//! Tolerated framing quirks (the delimiter decides where a part ends; `Content-Length` and the
//! blank line after the headers are optional) are counted, not fatal: see
//! [`Stats::length_mismatches`] and the module docs of the parser.

mod boundary;
mod error;
mod event;
mod parser;

pub use boundary::{Boundary, MAX_BOUNDARY_BYTES};
pub use error::{BoundaryError, ContentTypeError, Error};
pub use event::{Action, Code, Event};
pub use parser::{
    MAX_BUFFERED_BYTES, MAX_HEADER_BLOCK_BYTES, MAX_HEADERS, MAX_PART_BODY_BYTES,
    MAX_PREAMBLE_BYTES, Parser, Stats,
};
