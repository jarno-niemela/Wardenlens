//! A bounded XML reader (note section 8; ADR 0012 5.1).
//!
//! A document is read into a flat list of at most [`MAX_ELEMENTS`] elements nested at most
//! [`MAX_DEPTH`] deep. DOCTYPE is refused, and so is any entity but the five predefined ones and
//! numeric character references, which need no declaration. A text over [`MAX_TEXT_BYTES`] or an
//! attribute value over [`MAX_ATTR_BYTES`] is refused. The caller bounds the byte length first
//! (the frame cap), so every allocation here is bounded by it.

use std::borrow::Cow;

use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use thiserror::Error;

/// Deepest element nesting accepted (ADR 0012 5.1).
pub const MAX_DEPTH: usize = 64;
/// Most elements in one document (ADR 0012 5.1).
pub const MAX_ELEMENTS: usize = 4096;
/// Longest text of one element, in bytes (ADR 0012 5.1).
pub const MAX_TEXT_BYTES: usize = 4096;
/// Longest attribute value, in bytes (ADR 0012 5.1).
pub const MAX_ATTR_BYTES: usize = 256;

/// Why a document was refused. No variant carries document content.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum XmlError {
    /// The bytes are not UTF-8.
    #[error("xml body is not utf-8")]
    NotUtf8,
    /// The body holds nothing but whitespace.
    #[error("xml body is empty")]
    Empty,
    /// The text is not well-formed XML, near the given byte position.
    #[error("xml body is malformed near byte {position}")]
    Malformed {
        /// Byte offset of the first error.
        position: u64,
    },
    /// A DOCTYPE was present (refused, ADR 0012 5.1).
    #[error("xml body has a doctype")]
    DocType,
    /// The declaration names an encoding other than UTF-8.
    #[error("xml body declares an encoding other than utf-8")]
    UnsupportedEncoding,
    /// Nesting is deeper than [`MAX_DEPTH`].
    #[error("xml body is nested deeper than {MAX_DEPTH} elements")]
    TooDeep,
    /// More than [`MAX_ELEMENTS`] elements.
    #[error("xml body has more than {MAX_ELEMENTS} elements")]
    TooManyElements,
    /// An element text is longer than [`MAX_TEXT_BYTES`].
    #[error("xml element text is longer than {MAX_TEXT_BYTES} bytes")]
    TextTooLong,
    /// An attribute value is longer than [`MAX_ATTR_BYTES`].
    #[error("xml attribute is longer than {MAX_ATTR_BYTES} bytes")]
    AttributeTooLong,
}

#[derive(Debug)]
pub(crate) struct Elem {
    pub(crate) name: String,
    pub(crate) parent: Option<usize>,
    pub(crate) text: String,
}

/// A parsed document: the elements in document order, the root first.
#[derive(Debug)]
pub(crate) struct Doc {
    elems: Vec<Elem>,
}

fn is_xml_char(c: char) -> bool {
    matches!(u32::from(c), 0x9 | 0xA | 0xD | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x1_0000..=0x10_FFFF)
}

impl Doc {
    /// Reads `bytes`, applying every limit.
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, XmlError> {
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Err(XmlError::Empty);
        }
        let text = std::str::from_utf8(bytes).map_err(|_| XmlError::NotUtf8)?;
        read(text)
    }

    /// The root element's index.
    pub(crate) const ROOT: usize = 0;

    pub(crate) fn name(&self, i: usize) -> &str {
        self.elems.get(i).map_or("", |e| e.name.as_str())
    }

    pub(crate) fn text(&self, i: usize) -> &str {
        self.elems.get(i).map_or("", |e| e.text.as_str())
    }

    /// The direct children of `i`, in document order.
    pub(crate) fn children(&self, i: usize) -> impl Iterator<Item = usize> + '_ {
        self.elems
            .iter()
            .enumerate()
            .filter(move |(_, e)| e.parent == Some(i))
            .map(|(j, _)| j)
    }
}

struct Builder {
    elems: Vec<Elem>,
    open: Vec<usize>,
    root_done: bool,
}

impl Builder {
    fn start(&mut self, e: &BytesStart<'_>) -> Result<(), StartError> {
        if self.open.is_empty() && self.root_done {
            return Err(StartError::Malformed);
        }
        if self.open.len() >= MAX_DEPTH {
            return Err(StartError::Limit(XmlError::TooDeep));
        }
        if self.elems.len() >= MAX_ELEMENTS {
            return Err(StartError::Limit(XmlError::TooManyElements));
        }
        for attr in e.attributes() {
            let attr = attr.map_err(|_| StartError::Malformed)?;
            if attr.value.contains('<') {
                return Err(StartError::Malformed);
            }
            let v = value_of(&attr).ok_or(StartError::Malformed)?;
            if v.len() > MAX_ATTR_BYTES {
                return Err(StartError::Limit(XmlError::AttributeTooLong));
            }
        }
        let name = e.name();
        self.elems.push(Elem {
            name: name.as_ref().to_owned(),
            parent: self.open.last().copied(),
            text: String::new(),
        });
        self.open.push(self.elems.len().saturating_sub(1));
        Ok(())
    }

    fn end(&mut self) {
        self.open.pop();
        if self.open.is_empty() {
            self.root_done = true;
        }
    }

    fn push_text(&mut self, piece: &str) -> Result<(), XmlError> {
        let Some(e) = self.open.last().and_then(|i| self.elems.get_mut(*i)) else {
            return Ok(());
        };
        if e.text.len().saturating_add(piece.len()) > MAX_TEXT_BYTES {
            return Err(XmlError::TextTooLong);
        }
        e.text.push_str(piece);
        Ok(())
    }
}

enum StartError {
    Malformed,
    Limit(XmlError),
}

/// The attribute value with entities resolved. A character XML does not allow is malformed.
fn value_of<'a>(attr: &quick_xml::events::attributes::Attribute<'a>) -> Option<Cow<'a, str>> {
    let v = attr.normalized_value(XmlVersion::Implicit1_0).ok()?;
    v.chars().all(is_xml_char).then_some(v)
}

fn read(text: &str) -> Result<Doc, XmlError> {
    let mut reader = Reader::from_str(text);
    reader.config_mut().expand_empty_elements = true;
    let mut b = Builder {
        elems: Vec::new(),
        open: Vec::new(),
        root_done: false,
    };
    let mut at_start = true;
    loop {
        let malformed = |r: &Reader<&[u8]>| XmlError::Malformed {
            position: r.error_position(),
        };
        let Ok(event) = reader.read_event() else {
            return Err(malformed(&reader));
        };
        let was_at_start = at_start;
        at_start = at_start && matches!(event, Event::Text(_));
        match event {
            Event::Start(e) => match b.start(&e) {
                Ok(()) => {}
                Err(StartError::Limit(err)) => return Err(err),
                Err(StartError::Malformed) => return Err(malformed(&reader)),
            },
            Event::End(_) => b.end(),
            Event::Text(t) => {
                let s = t.xml10_content();
                if b.open.is_empty() && !s.trim().is_empty() {
                    return Err(malformed(&reader));
                }
                if !s.chars().all(is_xml_char) {
                    return Err(malformed(&reader));
                }
                b.push_text(&s)?;
            }
            Event::CData(c) => {
                if b.open.is_empty() {
                    return Err(malformed(&reader));
                }
                b.push_text(&c.xml10_content())?;
            }
            Event::GeneralRef(r) => {
                if b.open.is_empty() {
                    return Err(malformed(&reader));
                }
                let mut buf = [0_u8; 4];
                let resolved: Option<&str> = match r.resolve_char_ref() {
                    Ok(Some(c)) if is_xml_char(c) => Some(c.encode_utf8(&mut buf)),
                    Ok(Some(_)) | Err(_) => None,
                    Ok(None) => resolve_predefined_entity(&r),
                };
                match resolved {
                    Some(s) => b.push_text(s)?,
                    None => return Err(malformed(&reader)),
                }
            }
            Event::Decl(d) => {
                if !was_at_start {
                    return Err(malformed(&reader));
                }
                if let Some(enc) = d.encoding() {
                    match enc {
                        Ok(v) if v.eq_ignore_ascii_case("utf-8") => {}
                        Ok(_) => return Err(XmlError::UnsupportedEncoding),
                        Err(_) => return Err(malformed(&reader)),
                    }
                }
            }
            Event::DocType(_) => return Err(XmlError::DocType),
            Event::Comment(_) | Event::PI(_) | Event::Empty(_) => {}
            Event::Eof => {
                if !b.open.is_empty() || b.elems.is_empty() {
                    return Err(malformed(&reader));
                }
                return Ok(Doc { elems: b.elems });
            }
        }
    }
}
