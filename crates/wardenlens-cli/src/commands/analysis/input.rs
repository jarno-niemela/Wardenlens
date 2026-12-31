//! What the user names: the recorded files of each camera.
//!
//! A report shows the camera names written here and nothing else of the input, so they are taken from a pass-list
//! that no path and no address fits into.

use std::collections::HashMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use wardenlens_core::recording::RelPath;
use wardenlens_core::time::UnixMs;

/// A month of ten cameras has about 40 MB of lines.
const MAX_INPUT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_NAME_BYTES: usize = 64;

#[derive(Debug, thiserror::Error)]
pub(crate) enum InputError {
    #[error("cannot read {what}")]
    Read {
        what: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error("{0} is larger than {MAX_INPUT_BYTES} bytes")]
    TooLarge(&'static str),
    #[error("line {line} of the file list: {why}")]
    Line { line: usize, why: &'static str },
    #[error("the file list names no file")]
    NoFiles,
    #[error("the labels are not a JSON array of at most 100000 entries")]
    NotLabels,
}

/// One recorded file and the wall clock of its first picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Segment {
    pub(crate) path: PathBuf,
    pub(crate) start: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CameraFiles {
    pub(super) name: String,
    /// In the order of time.
    pub(super) segments: Vec<Segment>,
}

/// Reads a file the user named, up to a limit.
pub(super) fn read(path: &Path, what: &'static str) -> Result<Vec<u8>, InputError> {
    let failed = |source| InputError::Read { what, source };
    let mut bytes = Vec::new();
    let file = std::fs::File::open(path).map_err(failed)?;
    let mut file = file.take(MAX_INPUT_BYTES.saturating_add(1));
    let read = file.read_to_end(&mut bytes).map_err(failed)?;
    if u64::try_from(read).is_ok_and(|n| n <= MAX_INPUT_BYTES) {
        Ok(bytes)
    } else {
        Err(InputError::TooLarge(what))
    }
}

pub(super) fn is_name(text: &str) -> bool {
    let is_plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
    (1..=MAX_NAME_BYTES).contains(&text.len()) && text.bytes().all(is_plain)
}

/// The start in the name that the recorder gave the file.
pub(super) fn recorder_start(path: &str) -> Option<i64> {
    let mut parts = path.rsplitn(4, '/');
    let (file, day, camera) = (parts.next()?, parts.next()?, parts.next()?);
    let name: RelPath = format!("{camera}/{day}/{file}").parse().ok()?;
    Some(name.started_at().as_i64())
}

pub(super) fn file_list(bytes: &[u8]) -> Result<Vec<CameraFiles>, InputError> {
    let mut cameras: Vec<CameraFiles> = Vec::new();
    let mut places = HashMap::new();
    for (line, text) in (1..).zip(bytes.split(|&b| b == b'\n')) {
        let wrong = |why| InputError::Line { line, why };
        let text = std::str::from_utf8(text).map_err(|_| wrong("not UTF-8"))?;
        let text = text.strip_suffix('\r').unwrap_or(text);
        if text.trim().is_empty() {
            continue;
        }
        let mut fields = text.splitn(3, [' ', '\t']);
        let (Some(name), Some(start), Some(path)) = (fields.next(), fields.next(), fields.next())
        else {
            return Err(wrong("expected CAMERA START PATH"));
        };
        if !is_name(name) {
            return Err(wrong("a camera name is 1 to 64 letters, digits, - and _"));
        }
        let start = if start == "-" {
            recorder_start(path).ok_or_else(|| wrong("the path is not one of the recorder"))?
        } else {
            let start = start.parse().ok().and_then(|ms| UnixMs::new(ms).ok());
            let start = start.ok_or_else(|| wrong("the start is not a time in milliseconds"))?;
            start.as_i64()
        };
        let segment = Segment {
            path: PathBuf::from(path),
            start,
        };
        let place = *places.entry(name).or_insert(cameras.len());
        match cameras.get_mut(place) {
            Some(camera) if camera.segments.last().is_some_and(|s| s.start >= start) => {
                return Err(wrong("the file does not start after the one before it"));
            }
            Some(camera) => camera.segments.push(segment),
            None => cameras.push(CameraFiles {
                name: name.to_owned(),
                segments: vec![segment],
            }),
        }
    }
    if cameras.is_empty() {
        return Err(InputError::NoFiles);
    }
    Ok(cameras)
}
