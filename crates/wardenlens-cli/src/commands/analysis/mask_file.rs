//! Learned masks in a file of their own, so that learning and judging can be two runs.
//!
//! The first line names the format. Each other line is a check sum and one mask in the form in which the index stores it, in hex, with the
//! time it learned from: without that, a later run could judge an event with a mask that saw it. The sum is over all of the line. It finds
//! damage, not a forger: the file is the user's own.

use std::fmt::Write as _;
use std::fs::File;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use wardenlens_core::motion::{MaskBytesError, MotionMask};

use super::input::{CameraFiles, InputError, read, recorder_start};
use super::taught::{Ranges, Taught};

const FORMAT: &str = "wardenlens replay masks 1";

#[derive(Debug, thiserror::Error)]
pub(crate) enum MaskFileError {
    #[error("the mask file cannot be put among the recordings")]
    AmongRecordings,
    #[error("cannot create the mask file")]
    Create(#[source] std::io::Error),
    #[error("cannot write the mask file")]
    Write(#[source] std::io::Error),
    #[error(transparent)]
    Read(#[from] InputError),
    #[error("this is no mask file of this program")]
    Format,
    #[error("line {0} of the mask file is damaged")]
    Line(usize),
    #[error("line {line} of the mask file has a mask that cannot be used")]
    Mask {
        line: usize,
        #[source]
        source: MaskBytesError,
    },
}

/// Creates the file, before the run starts: days of work must not be lost to a wrong path. Never replaces a file.
///
/// A file among the recordings would be foreign to the recorder, so their directories are refused.
pub(super) fn create(path: &Path, cameras: &[CameraFiles]) -> Result<File, MaskFileError> {
    let target = directory(path).canonicalize();
    let target = target.map_err(MaskFileError::Create)?;
    let mut last = PathBuf::new();
    for segment in cameras.iter().flat_map(|camera| &camera.segments) {
        let day = directory(&segment.path);
        if day == last {
            continue;
        }
        let as_listed = day;
        // One that cannot be found has no recordings.
        let Ok(day) = day.canonicalize() else {
            continue;
        };
        // The recorder has `camera/day/file` below its root. Of another file only the directory is known. The list can write the path in
        // another way, or begin it in the middle.
        let file = day.join(segment.path.file_name().unwrap_or_default());
        let is_recorders = recorder_start(&file.to_string_lossy()).is_some();
        // A file of another name says nothing about the next one in the same directory.
        if is_recorders {
            as_listed.clone_into(&mut last);
        }
        let root = day.ancestors().nth(if is_recorders { 2 } else { 0 });
        if target.starts_with(root.unwrap_or(&day)) {
            return Err(MaskFileError::AmongRecordings);
        }
    }
    let mut options = File::options();
    options.write(true).create_new(true).mode(0o600);
    let mut file = options.open(path).map_err(MaskFileError::Create)?;
    writeln!(file, "{FORMAT}").map_err(MaskFileError::Write)?;
    Ok(file)
}

fn directory(path: &Path) -> &Path {
    let parent = path.parent();
    let parent = parent.filter(|parent| !parent.as_os_str().is_empty());
    parent.unwrap_or(Path::new("."))
}

/// Adds the masks of a camera.
pub(super) fn append(file: &mut File, camera: &str, masks: &[Taught]) -> Result<(), MaskFileError> {
    let mut lines = String::new();
    for taught in masks {
        let (bytes, saw) = taught.to_keep();
        let mut hex = String::with_capacity(bytes.len().saturating_mul(2));
        for byte in bytes {
            // Writing to a string cannot fail.
            let _ = write!(hex, "{byte:02x}");
        }
        let is_complete = !taught.is_partial;
        let text = json!({"camera": camera, "saw": saw.0, "complete": is_complete, "mask": hex});
        lines.push_str(&line(&text.to_string()));
        lines.push('\n');
    }
    let written = file.write_all(lines.as_bytes());
    written
        .and_then(|()| file.sync_all())
        .map_err(MaskFileError::Write)
}

/// A line of the file.
pub(super) fn line(text: &str) -> String {
    format!("{:016x} {text}", check_sum(text.as_bytes()))
}

/// FNV-1a, as in the stored form of a mask.
fn check_sum(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |sum, byte| {
        (sum ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The masks of each camera, in the order of the file.
pub(super) fn load(path: &Path) -> Result<Vec<(String, Taught)>, MaskFileError> {
    let bytes = read(path, "the mask file")?;
    let mut lines = (1..).zip(bytes.split(|&byte| byte == b'\n'));
    if lines
        .next()
        .is_none_or(|(_, first)| first != FORMAT.as_bytes())
    {
        return Err(MaskFileError::Format);
    }
    let lines = lines.filter(|(_, text)| !text.is_empty());
    let masks = lines.map(|(line, text)| {
        let kept = parse(text).ok_or(MaskFileError::Line(line))?;
        let mask = MotionMask::from_bytes(&kept.mask);
        let mask = mask.map_err(|source| MaskFileError::Mask { line, source })?;
        // It could judge what it learned from. An empty mask of an older version has other bytes than a new one, so the masks are compared.
        if kept.saw.0.is_empty() && mask.to_bytes() != MotionMask::new().to_bytes() {
            return Err(MaskFileError::Line(line));
        }
        let mut taught = Taught::restored(mask, kept.saw);
        taught.is_partial = !kept.is_complete;
        Ok((kept.camera, taught))
    });
    masks.collect()
}

struct Kept {
    camera: String,
    saw: Ranges,
    is_complete: bool,
    mask: Vec<u8>,
}

fn parse(text: &[u8]) -> Option<Kept> {
    let text = std::str::from_utf8(text).ok()?;
    let (_, json) = text.split_once(' ')?;
    if line(json) != text {
        return None;
    }
    let value: Value = serde_json::from_str(json).ok()?;
    let camera = value.get("camera")?.as_str()?.to_owned();
    let saw = value.get("saw")?.as_array()?.iter().map(|range| {
        let [from, to] = range.as_array()?.as_slice() else {
            return None;
        };
        let (from, to) = (from.as_i64()?, to.as_i64()?);
        (from <= to).then_some((from, to))
    });
    let saw = saw.collect::<Option<_>>()?;
    Some(Kept {
        camera,
        saw: Ranges(saw),
        is_complete: value.get("complete")?.as_bool()?,
        mask: from_hex(value.get("mask")?.as_str()?)?,
    })
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    let digit = |byte: u8| char::from(byte).to_digit(16);
    let (pairs, []) = text.as_bytes().as_chunks::<2>() else {
        return None;
    };
    let byte = |[high, low]: &[u8; 2]| {
        let value = digit(*high)?.checked_mul(16)?.checked_add(digit(*low)?)?;
        u8::try_from(value).ok()
    };
    pairs.iter().map(byte).collect()
}
