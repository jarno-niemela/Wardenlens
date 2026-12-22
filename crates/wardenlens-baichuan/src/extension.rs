//! The extension segment of a 24-byte-header message (note 3.5, 4) and the keep-alive reply
//! (note 7.6): the only two small documents that are read for what they say, not for fields.

use crate::body::{BodyError, parse_root};
use crate::xml::{Doc, trim_xml};

/// What the codec reads of an `<Extension>` segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Extension {
    /// `binaryData` is 1: later payloads of this message number would be binary. Wardenlens
    /// never starts a stream, so this is unexpected; the session counts it and never switches
    /// to binary mode (note 4).
    pub binary_data: bool,
    /// Children of `<Extension>` other than `binaryData`, ignored.
    pub ignored_elements: usize,
}

/// Reads a decrypted extension segment. An empty segment is no extension and not passed here.
///
/// # Errors
///
/// [`BodyError`] when the segment is not a bounded XML document with an `<Extension>` root.
pub fn parse_extension(segment: &[u8]) -> Result<Extension, BodyError> {
    let doc = parse_root(segment, "Extension")?;
    let mut binary_data = false;
    let mut ignored_elements = 0_usize;
    for c in doc.children(Doc::ROOT) {
        if doc.name(c) == "binaryData" {
            binary_data = binary_data || trim_xml(doc.text(c)) == "1";
        } else {
            ignored_elements = ignored_elements.saturating_add(1);
        }
    }
    Ok(Extension {
        binary_data,
        ignored_elements,
    })
}

/// The body of a keep-alive reply (note 7.6): `<LinkType><type>LAN</type></LinkType>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkType {
    /// The `type` text, at most the XML text limit.
    pub link_type: Option<String>,
}

/// Reads a keep-alive reply body. The reply is usually header-only, in which case the session
/// does not call this.
///
/// # Errors
///
/// [`BodyError`] when the payload is not a bounded XML document with a `<body>` root.
pub fn parse_link_type(payload: &[u8]) -> Result<LinkType, BodyError> {
    let doc = parse_root(payload, "body")?;
    let link_type = doc
        .children(Doc::ROOT)
        .find(|i| doc.name(*i) == "LinkType")
        .and_then(|lt| doc.children(lt).find(|i| doc.name(*i) == "type"))
        .map(|t| trim_xml(doc.text(t)).to_owned());
    Ok(LinkType { link_type })
}
