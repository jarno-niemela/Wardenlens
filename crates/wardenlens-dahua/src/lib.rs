//! Dahua CGI `eventManager` client (ADR 0002 section 3, ADR 0012 section 5.2): the parser of the
//! event stream ([`Parser`]; pure and incremental, no I/O, no clock) and [`DahuaSource`], the
//! motion event source over an injected connector and clocks. The crate opens no socket itself.
//!
//! Protocol facts: `docs/protocols/dahua-cgi.md` (`note N.N`); what this crate implements of
//! them: `docs/drivers/wardenlens-dahua.md`.
//!
//! Everything the camera sends is untrusted (SEC-2, SEC-3). The caps are checked before anything
//! is buffered or waited for; see the constants below. No error or `Debug` output holds a
//! password, user name, nonce, digest or host (SEC-6).
//!
//! What ends the stream: a framing failure is an [`Error`] (close and reconnect). A part whose
//! body is not an event line is counted in [`Stats::malformed_parts`] and skipped; a code or an
//! action the parser does not know is [`Code::Other`] or [`Action::Other`], counted in
//! [`Stats::other_codes`] and [`Stats::other_actions`].
//!
//! Tolerated framing quirks (the delimiter decides where a part ends; `Content-Length` and the
//! blank line after the headers are optional) are counted, not fatal: see
//! [`Stats::length_mismatches`] and the module docs of the parser.

mod attach;
mod boundary;
mod challenge;
mod counters;
mod digest;
mod error;
mod event;
mod http;
mod logins;
mod parser;
mod session_error;
mod source;
mod stamp;

pub use attach::{CONNECT_TIMEOUT, RESPONSE_TIMEOUT};
pub use boundary::{Boundary, MAX_BOUNDARY_BYTES};
pub use challenge::{ChallengeError, MAX_CHALLENGE_BYTES};
pub use counters::DahuaCounters;
pub use error::{BoundaryError, ContentTypeError, Error};
pub use event::{Action, Code, Event};
pub use http::{MAX_HEAD_BYTES, MAX_HEAD_HEADERS};
pub use logins::{MAX_QUICK_UNCONFIRMED_LOGINS, UNCONFIRMED_LOGIN_WAIT};
pub use parser::{
    MAX_BUFFERED_BYTES, MAX_HEADER_BLOCK_BYTES, MAX_HEADERS, MAX_PART_BODY_BYTES,
    MAX_PREAMBLE_BYTES, Parser, Stats,
};
pub use session_error::{SessionError, Step};
pub use source::{DahuaSource, IDLE_TIMEOUT, MAX_PARTS_PER_SECOND, MIN_STABLE, Target};
