//! Typed errors of the stream parser (ERR-6: each names the observed cause and never carries
//! the camera's bytes, SEC-6).

/// Why a `boundary` was refused (RFC 2046 section 5.1.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum BoundaryError {
    /// The boundary is empty.
    #[error("the multipart boundary is empty")]
    Empty,
    /// The boundary is longer than 70 bytes.
    #[error("the multipart boundary is {len} bytes, more than the 70 RFC 2046 allows")]
    TooLong {
        /// Observed length in bytes (saturated at `usize::MAX`).
        len: usize,
    },
    /// The boundary holds a byte outside RFC 2046 `bchars`, or ends in a space.
    #[error("the multipart boundary holds a byte RFC 2046 does not allow, or ends in a space")]
    InvalidByte,
}

/// Why a `Content-Type` value did not give a usable boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ContentTypeError {
    /// The media type is not `multipart/x-mixed-replace`.
    #[error("the response is not multipart/x-mixed-replace")]
    NotMixedReplace,
    /// There is no `boundary` parameter, or it appears more than once.
    #[error("the Content-Type has no single boundary parameter")]
    BoundaryParameter,
    /// The boundary parameter is not acceptable.
    #[error(transparent)]
    Boundary(#[from] BoundaryError),
}

/// A framing failure. After one, the parser is finished: it returns the same error for every
/// later push and the caller closes the connection and reconnects (ADR 0012 section 5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// More than `MAX_PREAMBLE_BYTES` before the first boundary delimiter.
    #[error("no boundary delimiter within the first {max} bytes of the stream")]
    PreambleTooLong {
        /// The cap.
        max: usize,
    },
    /// More than `MAX_GAP_BYTES` between a part's body and the next delimiter.
    #[error(
        "no boundary delimiter within {max} bytes after a part body (Content-Length disagrees with the body, or the boundary is missing)"
    )]
    MissingBoundary {
        /// The cap.
        max: usize,
    },
    /// The boundary delimiter is followed by something other than a line end or `--`.
    #[error("the boundary delimiter is followed by an unexpected byte")]
    MalformedDelimiter,
    /// A part's header block is larger than `MAX_HEADER_BLOCK_BYTES`.
    #[error("a part header block exceeds {max} bytes")]
    HeaderBlockTooLarge {
        /// The cap.
        max: usize,
    },
    /// A part has more than `MAX_HEADERS` header lines.
    #[error("a part has more than {max} header lines")]
    TooManyHeaders {
        /// The cap.
        max: usize,
    },
    /// A header line has no colon, an empty name, or starts with whitespace (obsolete folding).
    #[error("a part header line is malformed")]
    MalformedHeader,
    /// `Content-Length` or `Content-Type` appears twice in one part.
    #[error("a part repeats a Content-Length or Content-Type header")]
    DuplicateHeader,
    /// The part has no `Content-Length`.
    #[error("a part has no Content-Length header")]
    MissingContentLength,
    /// The `Content-Length` is not a plain decimal number.
    #[error("a part Content-Length is not a decimal number")]
    InvalidContentLength,
    /// The claimed body is larger than `MAX_PART_BODY_BYTES`. Nothing was allocated for it.
    #[error("a part claims {claimed} body bytes, more than the {max} allowed")]
    PartTooLarge {
        /// The claimed length (saturated at `u64::MAX`).
        claimed: u64,
        /// The cap.
        max: usize,
    },
    /// The part has no `Content-Type`.
    #[error("a part has no Content-Type header")]
    MissingContentType,
    /// The part is not `text/plain`.
    #[error("a part is not text/plain")]
    UnexpectedContentType,
}
