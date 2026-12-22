//! Shared parts of the typed XML bodies: the error type, the declaration and the root check.

use thiserror::Error;

use crate::xml::{Doc, XmlError};

/// The declaration the camera and `reolink_aio` send (note 8, with the space before `?>`).
pub(crate) const DECL: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" ?>\n";

/// Why a body could not be read or written. No variant carries body content, a nonce or a
/// credential (ERR-5).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum BodyError {
    /// The payload is not a bounded, well-formed XML document.
    #[error("body xml refused: {0}")]
    Xml(#[from] XmlError),
    /// The root element is not the expected one.
    #[error("body root element is not {expected}")]
    WrongRoot {
        /// The root the message needs.
        expected: &'static str,
    },
    /// A required element is absent.
    #[error("body has no {0} element")]
    MissingElement(&'static str),
    /// An element that may appear once appeared twice.
    #[error("body has more than one {0} element")]
    DuplicateElement(&'static str),
    /// An element holds a value outside its type (a port above 65535, an `enable` that is not
    /// 0 or 1).
    #[error("body element {0} holds an invalid value")]
    InvalidValue(&'static str),
    /// The nonce is empty, longer than 64 bytes, or holds a byte outside printable ASCII or one
    /// of `<`, `>`, `&` (note 6.1).
    #[error("nonce is not a valid nonce")]
    InvalidNonce,
    /// A message 36 body was asked for with no value to write (see [`crate::SetPortsForm`]).
    #[error("set-ports body needs {0}")]
    NothingToWrite(&'static str),
    /// A message 36 body for the Baichuan service itself was asked for. A change must never
    /// touch the channel it is delivered over (ADR 0012 section 2).
    #[error("the baichuan service port is never written")]
    ServerPortNotWritable,
}

/// Parses `payload` and checks the root element's name.
pub(crate) fn parse_root(payload: &[u8], root: &'static str) -> Result<Doc, BodyError> {
    let doc = Doc::parse(payload)?;
    if doc.name(Doc::ROOT) == root {
        Ok(doc)
    } else {
        Err(BodyError::WrongRoot { expected: root })
    }
}

/// Reads an unsigned number written as ASCII digits and nothing else: no sign, no whitespace,
/// no separator. `str::parse` would accept a leading `+`, and a write-back of such a value would
/// not be the value as read (ADR 0012 section 9).
pub(crate) fn parse_digits<T: std::str::FromStr>(text: &str) -> Option<T> {
    // A leading zero is refused too: a write-back would send the number, not the text as read.
    if text.is_empty()
        || !text.bytes().all(|b| b.is_ascii_digit())
        || (text.len() > 1 && text.starts_with('0'))
    {
        return None;
    }
    text.parse().ok()
}
