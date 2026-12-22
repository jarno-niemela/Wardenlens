//! A bounded XML reader (note section 8; ADR 0012 5.1).
//!
//! A document is read into a flat list of at most [`MAX_ELEMENTS`] elements nested at most
//! [`MAX_DEPTH`] deep. DOCTYPE is refused, and so is any entity but the five predefined ones and
//! numeric character references, which need no declaration. A text over [`MAX_TEXT_BYTES`] or an
//! attribute value over [`MAX_ATTR_BYTES`] is refused. The caller bounds the byte length first
//! (the frame cap), so every allocation here is bounded by it.
//!
//! Each element keeps the list of its children, built while reading, so a lookup costs the number
//! of children and the total work is linear in the document (SEC-3). Whitespace-only text beside
//! child elements is indentation (note 8): it is neither stored nor counted toward
//! [`MAX_TEXT_BYTES`]. A leaf's whitespace is its text and counts. A character XML does not allow
//! is malformed in text, in CDATA and in attribute values alike.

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
    pub(crate) text: String,
    /// Direct children, in document order, built once while parsing so a lookup costs the
    /// number of children and not the number of elements (SEC-3).
    pub(crate) kids: Vec<usize>,
    /// Whether `text` holds nothing but XML whitespace so far.
    text_is_ws: bool,
}

/// A parsed document: the elements in document order, the root first.
#[derive(Debug)]
pub(crate) struct Doc {
    elems: Vec<Elem>,
}

/// XML whitespace (XML 1.0 production 3): space, tab, CR and LF, and nothing else. Not
/// `char::is_whitespace`, which also takes U+00A0, U+0085, U+3000 and more.
pub(crate) fn is_xml_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n')
}

/// `text` without leading and trailing XML whitespace.
pub(crate) fn trim_xml(text: &str) -> &str {
    text.trim_matches(is_xml_space)
}

fn is_xml_char(c: char) -> bool {
    matches!(u32::from(c), 0x9 | 0xA | 0xD | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x1_0000..=0x10_FFFF)
}

impl Doc {
    /// Reads `bytes`, applying every limit.
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, XmlError> {
        if bytes.iter().all(|b| is_xml_space(char::from(*b))) {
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
            .get(i)
            .map_or(&[][..], |e| e.kids.as_slice())
            .iter()
            .copied()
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
        let parent = self.open.last().copied();
        let index = self.elems.len();
        if let Some(p) = parent.and_then(|p| self.elems.get_mut(p)) {
            p.kids.push(index);
            // Whitespace before the first child is indentation, not content (note 8).
            if p.text_is_ws {
                p.text.clear();
            }
        }
        self.elems.push(Elem {
            name: name.as_ref().to_owned(),
            text: String::new(),
            kids: Vec::new(),
            text_is_ws: true,
        });
        self.open.push(index);
        Ok(())
    }

    fn end(&mut self) -> Result<(), XmlError> {
        if let Some(e) = self.open.pop().and_then(|i| self.elems.get(i))
            && e.kids.is_empty()
            && e.text.len() > MAX_TEXT_BYTES
        {
            // Whitespace-only text is exempt while it is read (it may turn out to be
            // indentation before a child); a leaf is judged here.
            return Err(XmlError::TextTooLong);
        }
        if self.open.is_empty() {
            self.root_done = true;
        }
        Ok(())
    }

    fn push_text(&mut self, piece: &str) -> Result<(), XmlError> {
        let Some(e) = self.open.last().and_then(|i| self.elems.get_mut(*i)) else {
            return Ok(());
        };
        let blank = piece.chars().all(is_xml_space);
        if blank && !e.kids.is_empty() {
            // Whitespace between or after child elements is not significant (note 8): it is
            // neither stored nor counted.
            return Ok(());
        }
        if blank && e.text_is_ws {
            e.text.push_str(piece);
            return Ok(());
        }
        if e.text.len().saturating_add(piece.len()) > MAX_TEXT_BYTES {
            return Err(XmlError::TextTooLong);
        }
        e.text_is_ws = e.text_is_ws && blank;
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
        // The declaration is only accepted at byte 0 (XML 1.0 section 2.8): any event before it,
        // a whitespace text included, rules it out.
        at_start = false;
        match event {
            Event::Start(e) => match b.start(&e) {
                Ok(()) => {}
                Err(StartError::Limit(err)) => return Err(err),
                Err(StartError::Malformed) => return Err(malformed(&reader)),
            },
            Event::End(_) => b.end()?,
            Event::Text(t) => {
                let s = t.xml10_content();
                if b.open.is_empty() && !trim_xml(&s).is_empty() {
                    return Err(malformed(&reader));
                }
                if !s.chars().all(is_xml_char) {
                    return Err(malformed(&reader));
                }
                b.push_text(&s)?;
            }
            Event::CData(c) => {
                let s = c.xml10_content();
                if b.open.is_empty() || !s.chars().all(is_xml_char) {
                    return Err(malformed(&reader));
                }
                b.push_text(&s)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    // Indentation around children is not stored (note 8): not even a byte of it is kept, so a
    // heavily indented body costs no memory beyond the frame itself.
    #[test]
    fn whitespace_around_children_is_not_stored() {
        let doc = Doc::parse(b"<a>\n  <b> x </b>\n  <c/>\n</a>").unwrap();
        assert_eq!(doc.text(Doc::ROOT), "");
        let kids: Vec<usize> = doc.children(Doc::ROOT).collect();
        assert_eq!(kids.len(), 2);
        // A leaf keeps its text exactly, whitespace included.
        assert_eq!(doc.text(kids[0]), " x ");
        // Text beside children is kept.
        let doc = Doc::parse(b"<a> t <b/> u </a>").unwrap();
        assert_eq!(doc.text(Doc::ROOT), " t  u ");
    }

    #[test]
    fn xml_space_is_only_the_four_characters() {
        for c in [' ', '\t', '\r', '\n'] {
            assert!(is_xml_space(c));
        }
        for c in ['\u{a0}', '\u{85}', '\u{2028}', '\u{3000}', '\u{b}', '\u{c}'] {
            assert!(!is_xml_space(c), "{c:?}");
        }
        assert_eq!(trim_xml(" \t\u{a0}8 \r\n"), "\u{a0}8");
    }
}
