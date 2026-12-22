//! The multipart boundary (RFC 2046 section 5.1.1), validated before any stream byte is read.

use crate::error::{BoundaryError, ContentTypeError};

/// Longest boundary RFC 2046 allows, in bytes.
pub const MAX_BOUNDARY_BYTES: usize = 70;

/// A validated multipart boundary: 1 to 70 RFC 2046 `bchars`, not ending in a space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Boundary(Vec<u8>);

fn is_bchar(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'\''
                | b'('
                | b')'
                | b'+'
                | b'_'
                | b','
                | b'-'
                | b'.'
                | b'/'
                | b':'
                | b'='
                | b'?'
                | b' '
        )
}

impl Boundary {
    /// Validate `raw`. The length is checked before anything is copied, so a hostile value costs
    /// no allocation.
    ///
    /// # Errors
    /// [`BoundaryError::Empty`], [`BoundaryError::TooLong`] or [`BoundaryError::InvalidByte`].
    pub fn new(raw: impl AsRef<[u8]>) -> Result<Self, BoundaryError> {
        let raw = raw.as_ref();
        if raw.is_empty() {
            return Err(BoundaryError::Empty);
        }
        if raw.len() > MAX_BOUNDARY_BYTES {
            return Err(BoundaryError::TooLong { len: raw.len() });
        }
        if !raw.iter().copied().all(is_bchar) || raw.last() == Some(&b' ') {
            return Err(BoundaryError::InvalidByte);
        }
        Ok(Self(raw.to_vec()))
    }

    /// Read the boundary out of a response `Content-Type` value such as
    /// `multipart/x-mixed-replace; boundary=myboundary` (a quoted value is accepted).
    ///
    /// # Errors
    /// [`ContentTypeError`] when the type is not `multipart/x-mixed-replace`, the `boundary`
    /// parameter is absent or repeated, or the boundary itself is refused.
    pub fn from_content_type(value: &str) -> Result<Self, ContentTypeError> {
        let mut parts = value.split(';');
        let media = parts.next().unwrap_or_default().trim();
        if !media.eq_ignore_ascii_case("multipart/x-mixed-replace") {
            return Err(ContentTypeError::NotMixedReplace);
        }
        let mut found: Option<&str> = None;
        for param in parts {
            let Some((name, val)) = param.split_once('=') else {
                continue;
            };
            if name.trim().eq_ignore_ascii_case("boundary") {
                if found.is_some() {
                    return Err(ContentTypeError::BoundaryParameter);
                }
                found = Some(val.trim());
            }
        }
        let raw = found.ok_or(ContentTypeError::BoundaryParameter)?;
        let unquoted = raw
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(raw);
        Ok(Self::new(unquoted)?)
    }

    /// The boundary bytes, without the leading `--`.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_the_camera_boundary() {
        assert_eq!(
            Boundary::new("myboundary").unwrap().as_bytes(),
            b"myboundary"
        );
    }

    #[test]
    fn boundary_length_is_checked_at_minus_one_exact_and_plus_one() {
        assert!(Boundary::new("a".repeat(69)).is_ok());
        assert!(Boundary::new("a".repeat(70)).is_ok());
        assert_eq!(
            Boundary::new("a".repeat(71)),
            Err(BoundaryError::TooLong { len: 71 })
        );
        assert_eq!(Boundary::new(""), Err(BoundaryError::Empty));
    }

    #[test]
    fn rejects_bytes_outside_bchars_and_a_trailing_space() {
        for bad in ["a\r\nb", "a;b", "a\"b", "a\u{e9}b", "a\0b", "a<b", "ab "] {
            assert_eq!(
                Boundary::new(bad),
                Err(BoundaryError::InvalidByte),
                "{bad:?}"
            );
        }
        assert!(Boundary::new("a b").is_ok());
    }

    #[test]
    fn reads_the_boundary_from_the_content_type() {
        let ok = [
            "multipart/x-mixed-replace; boundary=myboundary",
            "Multipart/X-Mixed-Replace;boundary=myboundary",
            "multipart/x-mixed-replace; charset=x; BOUNDARY=\"myboundary\"",
        ];
        for v in ok {
            assert_eq!(
                Boundary::from_content_type(v).unwrap().as_bytes(),
                b"myboundary",
                "{v}"
            );
        }
    }

    #[test]
    fn content_type_errors_are_distinct() {
        assert_eq!(
            Boundary::from_content_type("text/plain; boundary=x"),
            Err(ContentTypeError::NotMixedReplace)
        );
        assert_eq!(
            Boundary::from_content_type("multipart/x-mixed-replace"),
            Err(ContentTypeError::BoundaryParameter)
        );
        assert_eq!(
            Boundary::from_content_type("multipart/x-mixed-replace; boundary=a; boundary=b"),
            Err(ContentTypeError::BoundaryParameter)
        );
        let long = format!("multipart/x-mixed-replace; boundary={}", "a".repeat(71));
        assert_eq!(
            Boundary::from_content_type(&long),
            Err(ContentTypeError::Boundary(BoundaryError::TooLong {
                len: 71
            }))
        );
    }
}
