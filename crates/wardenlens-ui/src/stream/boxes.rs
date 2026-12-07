//! The box reader of the HTTP live body (ADR 0008 section 4) and the sync-sample test of a fragment.
//!
//! HTTP chunks and h2 DATA frames do not align with fragments, so the reader reassembles boxes from whatever sizes
//! the network delivers and hands out whole [`Unit`]s: `ftyp`+`moov` as the init segment, `moof`+`mdat` as a fragment.
//! The final `wlnd` box carries the end reason and is **never** passed on to MSE.
//!
//! Every refusal ends the stream as `source_lost` (ADR 0008 section 4, "Unknown boxes and bounds"): a box of size 0
//! (to end of file), size 1 (a 64-bit `largesize`), any size from 2 to 7 (smaller than the header), a size above
//! [`MAX_BOX`], a `wlnd` of another size than 9 or with a code outside 1 to 5, a byte after `wlnd`, and boxes in an
//! order no server sends. A box of another type within the bound is skipped. A unit joins at most two boxes, so it is
//! at most [`MAX_UNIT`](super::MAX_UNIT) bytes, which the append queue holds twice over.

use super::{EndReason, MAX_BOX, Unit, UnitKind};

/// The size of a box header: a 32-bit size and a four-character type.
const HEADER: usize = 8;

/// The size of the final `wlnd` box: the header and one code byte.
const WLND_SIZE: usize = 9;

/// Why the reader gave up (the observed cause, for the diagnostics; the stream's end reason is `source_lost`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// A box of size 0: it would run to the end of the file.
    #[error("a box of size 0 (to the end of the file)")]
    ZeroSize,
    /// A box of size 1: a 64-bit `largesize` follows, which no live body carries.
    #[error("a box with a 64-bit size")]
    LargeSize,
    /// A size from 2 to 7: smaller than the box header itself.
    #[error("a box of size {0}, smaller than its own header")]
    ShortSize(u32),
    /// A size above the bound.
    #[error("a box of size {0}, above the bound")]
    TooBig(u32),
    /// A `wlnd` that is not 9 bytes.
    #[error("an end box of size {0}")]
    BadEndSize(u32),
    /// A `wlnd` whose code is outside 1 to 5.
    #[error("an end box with code {0}")]
    BadEndCode(u8),
    /// Bytes after the end box.
    #[error("bytes after the end box")]
    TrailingAfterEnd,
    /// A box that no stream has at this place: a fragment before the init segment, an `mdat` with no `moof`, a
    /// `moof` followed by another `moof`.
    #[error("a box out of order")]
    OutOfOrder,
}

/// How the stream ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ended {
    /// The reason to count and to act on.
    pub reason: EndReason,
    /// Why: the end box, or the refusal that made it `source_lost`, or an end of file with no end box.
    pub cause: EndCause,
}

/// The evidence behind an [`Ended`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndCause {
    /// A valid `wlnd` box, followed by the end of the body.
    EndBox,
    /// The body ended with no `wlnd` box (a connection abort or a crash): `source_lost`.
    NoEndBox,
    /// The reader refused the bytes.
    Refused(Refusal),
}

/// What a call to [`BoxReader::push`] produced.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Pushed {
    /// The units completed by this chunk, in order.
    pub units: Vec<Unit>,
    /// Set when the stream is over: stop reading and report it. A reader that has ended refuses everything.
    pub ended: Option<Ended>,
}

/// What the reader holds while it waits for the box that completes a unit.
#[derive(Debug)]
enum Held {
    Nothing,
    /// An `ftyp`, waiting for its `moov`.
    Ftyp(Vec<u8>),
    /// A `moof`, waiting for its `mdat`.
    Moof {
        bytes: Vec<u8>,
        keyframe: bool,
    },
}

/// Reassembles the units of an HTTP live body from chunks of any size.
#[derive(Debug)]
pub struct BoxReader {
    buf: Vec<u8>,
    held: Held,
    got_init: bool,
    /// The reason of a valid `wlnd` already read; the next byte makes it `source_lost`.
    end_box: Option<EndReason>,
    failed: Option<Refusal>,
}

impl Default for BoxReader {
    fn default() -> Self {
        Self::new()
    }
}

impl BoxReader {
    /// A reader at the start of a body.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            buf: Vec::new(),
            held: Held::Nothing,
            got_init: false,
            end_box: None,
            failed: None,
        }
    }

    /// Feeds the next chunk of the body.
    pub fn push(&mut self, chunk: &[u8]) -> Pushed {
        if let Some(refusal) = self.failed {
            return refused(refusal, Vec::new());
        }
        if self.end_box.is_some() {
            if chunk.is_empty() {
                return Pushed::default();
            }
            return self.fail(Refusal::TrailingAfterEnd, Vec::new());
        }
        self.buf.extend_from_slice(chunk);
        let mut units = Vec::new();
        // A cursor into the buffer: each box costs its own size, and the consumed bytes leave the buffer once per chunk
        // (draining the front per box would move the rest of the chunk every time, quadratic in the box count).
        let mut at = 0_usize;
        let mut failure = None;
        while let Some((size, kind)) = self.header(at) {
            let size = match Self::check_size(size, kind) {
                Ok(size) => size,
                Err(refusal) => {
                    failure = Some(refusal);
                    break;
                }
            };
            let Some(end) = at.checked_add(size).filter(|&end| end <= self.buf.len()) else {
                break;
            };
            // A box this player does not know is skipped without a copy; the others are copied once.
            let body = if is_known(kind) {
                self.buf.get(at..end).unwrap_or_default().to_vec()
            } else {
                Vec::new()
            };
            at = end;
            match self.take_box(kind, body) {
                Ok(Some(unit)) => units.push(unit),
                Ok(None) => {}
                Err(refusal) => {
                    failure = Some(refusal);
                    break;
                }
            }
            if self.end_box.is_some() {
                // The end box must be the last bytes of the body: anything buffered after it is trailing.
                if at < self.buf.len() {
                    failure = Some(Refusal::TrailingAfterEnd);
                }
                break;
            }
        }
        if let Some(refusal) = failure {
            return self.fail(refusal, units);
        }
        self.buf.drain(..at.min(self.buf.len()));
        Pushed { units, ended: None }
    }

    /// The body ended (EOF). The reason is the end box's, or `source_lost` for an end with no end box.
    #[must_use]
    pub fn finish(&self) -> Ended {
        if let Some(refusal) = self.failed {
            return Ended {
                reason: EndReason::SourceLost,
                cause: EndCause::Refused(refusal),
            };
        }
        match self.end_box {
            Some(reason) => Ended {
                reason,
                cause: EndCause::EndBox,
            },
            None => Ended {
                reason: EndReason::SourceLost,
                cause: EndCause::NoEndBox,
            },
        }
    }

    fn fail(&mut self, refusal: Refusal, units: Vec<Unit>) -> Pushed {
        self.failed = Some(refusal);
        self.buf = Vec::new();
        self.held = Held::Nothing;
        refused(refusal, units)
    }

    /// The size and type of the box at `at` in the buffer, once its header is complete.
    fn header(&self, at: usize) -> Option<(u32, [u8; 4])> {
        let head = self.buf.get(at..at.checked_add(HEADER)?)?;
        let size = u32::from_be_bytes(head.get(..4)?.try_into().ok()?);
        let kind: [u8; 4] = head.get(4..8)?.try_into().ok()?;
        Some((size, kind))
    }

    /// The size as a length, or the refusal for a size no live box has.
    fn check_size(size: u32, kind: [u8; 4]) -> Result<usize, Refusal> {
        match size {
            0 => return Err(Refusal::ZeroSize),
            1 => return Err(Refusal::LargeSize),
            2..=7 => return Err(Refusal::ShortSize(size)),
            _ => {}
        }
        let len = usize::try_from(size).unwrap_or(usize::MAX);
        if len > MAX_BOX {
            return Err(Refusal::TooBig(size));
        }
        if &kind == b"wlnd" && len != WLND_SIZE {
            return Err(Refusal::BadEndSize(size));
        }
        Ok(len)
    }

    /// Takes one whole box. `Ok(Some(unit))` when it completes a unit.
    fn take_box(&mut self, kind: [u8; 4], body: Vec<u8>) -> Result<Option<Unit>, Refusal> {
        match &kind {
            b"ftyp" => {
                if !matches!(self.held, Held::Nothing) {
                    return Err(Refusal::OutOfOrder);
                }
                self.held = Held::Ftyp(body);
                Ok(None)
            }
            b"moov" => {
                let mut bytes = match std::mem::replace(&mut self.held, Held::Nothing) {
                    Held::Ftyp(ftyp) => ftyp,
                    Held::Nothing => Vec::new(),
                    Held::Moof { .. } => return Err(Refusal::OutOfOrder),
                };
                bytes.extend_from_slice(&body);
                self.got_init = true;
                Ok(Some(Unit {
                    kind: UnitKind::Init,
                    bytes,
                }))
            }
            b"moof" => {
                if !self.got_init || !matches!(self.held, Held::Nothing) {
                    return Err(Refusal::OutOfOrder);
                }
                let keyframe = fragment_is_keyframe(&body);
                self.held = Held::Moof {
                    bytes: body,
                    keyframe,
                };
                Ok(None)
            }
            b"mdat" => match std::mem::replace(&mut self.held, Held::Nothing) {
                Held::Moof {
                    mut bytes,
                    keyframe,
                } => {
                    bytes.extend_from_slice(&body);
                    Ok(Some(Unit {
                        kind: UnitKind::Fragment { keyframe },
                        bytes,
                    }))
                }
                Held::Nothing | Held::Ftyp(_) => Err(Refusal::OutOfOrder),
            },
            b"wlnd" => {
                // The size was checked to be 9, so the code byte is there.
                let code = body.get(HEADER).copied().unwrap_or(0);
                match EndReason::from_code(code) {
                    Some(reason) => {
                        self.end_box = Some(reason);
                        Ok(None)
                    }
                    None => Err(Refusal::BadEndCode(code)),
                }
            }
            // A box this player does not know, within the bound: skipped, never passed to MSE.
            _ => Ok(None),
        }
    }
}

/// The box types the reader acts on; every other type is skipped.
const fn is_known(kind: [u8; 4]) -> bool {
    matches!(&kind, b"ftyp" | b"moov" | b"moof" | b"mdat" | b"wlnd")
}

fn refused(refusal: Refusal, units: Vec<Unit>) -> Pushed {
    Pushed {
        units,
        ended: Some(Ended {
            reason: EndReason::SourceLost,
            cause: EndCause::Refused(refusal),
        }),
    }
}

/// The bit of a sample's flags that says it is **not** a sync sample (ISO/IEC 14496-12, `sample_is_non_sync_sample`).
const NON_SYNC: u32 = 0x0001_0000;

/// Iterates the boxes of `data`: `(type, payload)`. Stops at the first box that does not fit.
fn boxes(data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    let mut rest = data;
    std::iter::from_fn(move || {
        let size = usize::try_from(u32::from_be_bytes(rest.get(..4)?.try_into().ok()?)).ok()?;
        let kind: [u8; 4] = rest.get(4..8)?.try_into().ok()?;
        if size < HEADER {
            return None;
        }
        let payload = rest.get(HEADER..size)?;
        rest = rest.get(size..)?;
        Some((kind, payload))
    })
}

fn be32(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        data.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

/// Whether the first sample of the fragment whose `moof` box (or `moof` and `mdat`) is `data` is a sync sample.
///
/// The first sample's flags come, in this order, from the `trun`'s first-sample flags, the first sample's own
/// flags, the `tfhd`'s default sample flags; with none of them present the flags are 0, which is a sync sample
/// (ISO/IEC 14496-12 8.8.8). A fragment that cannot be parsed, a `trun` cut short before the flags it announces
/// included, is **not** a keyframe: the append queue then waits for the next one rather than feeding a decoder a
/// fragment it may not start from.
///
/// **Limits.** Only the first `traf` is read (the hub writes one track per fragment). The `trex` defaults of the
/// `moov` are not consulted: a `tfhd` that carries no default flags and a `trun` that carries no flags are read as flags
/// 0, a sync sample, as the `tfhd` rule above says. A muxer that relies on `trex` defaults for non-sync samples (ffmpeg
/// with `default_base_moof` and no per-sample flags) would read as all keyframes, so the queue could start on a delta.
/// The hub always writes per-sample flags (`trun` 0x701), which is the only producer of these bodies.
#[must_use]
pub fn fragment_is_keyframe(data: &[u8]) -> bool {
    let Some(moof) = boxes(data)
        .find(|(kind, _)| kind == b"moof")
        .map(|(_, p)| p)
    else {
        return false;
    };
    for (kind, traf) in boxes(moof) {
        if &kind == b"traf" {
            return traf_is_keyframe(traf).unwrap_or(false);
        }
    }
    false
}

fn traf_is_keyframe(traf: &[u8]) -> Option<bool> {
    let mut default_flags = 0_u32;
    let mut first = None;
    for (kind, payload) in boxes(traf) {
        match &kind {
            b"tfhd" => default_flags = tfhd_default_flags(payload)?,
            b"trun" if first.is_none() => first = Some(trun_first_flags(payload)),
            _ => {}
        }
    }
    let flags = match first? {
        FirstFlags::Says(flags) => flags,
        FirstFlags::Silent => default_flags,
        FirstFlags::Cut => return Some(false),
    };
    Some(flags & NON_SYNC == 0)
}

/// The default sample flags of a `tfhd` payload (version and flags, track id, then the optional fields in order).
fn tfhd_default_flags(payload: &[u8]) -> Option<u32> {
    let flags = be32(payload, 0)? & 0x00ff_ffff;
    let mut at = 8_usize;
    if flags & 0x01 != 0 {
        at = at.checked_add(8)?;
    }
    if flags & 0x02 != 0 {
        at = at.checked_add(4)?;
    }
    if flags & 0x08 != 0 {
        at = at.checked_add(4)?;
    }
    if flags & 0x10 != 0 {
        at = at.checked_add(4)?;
    }
    if flags & 0x20 != 0 {
        return be32(payload, at);
    }
    Some(0)
}

/// What a `trun` says about its first sample's flags.
enum FirstFlags {
    /// The flags.
    Says(u32),
    /// Nothing (the `tfhd` default then applies).
    Silent,
    /// The `trun` is cut short before the flags it announces, or is not even a `trun` header: not a keyframe.
    Cut,
}

fn trun_first_flags(payload: &[u8]) -> FirstFlags {
    let says = |at: Option<usize>| {
        at.and_then(|at| be32(payload, at))
            .map_or(FirstFlags::Cut, FirstFlags::Says)
    };
    let Some(flags) = be32(payload, 0).map(|f| f & 0x00ff_ffff) else {
        return FirstFlags::Cut;
    };
    // Version and flags, then the sample count: a `trun` shorter than that is not one.
    if be32(payload, 4).is_none() {
        return FirstFlags::Cut;
    }
    let mut at = Some(8_usize);
    if flags & 0x01 != 0 {
        at = at.and_then(|a| a.checked_add(4));
    }
    if flags & 0x04 != 0 {
        return says(at);
    }
    if flags & 0x400 != 0 {
        // The first sample's own record: duration, size, flags, composition offset, each if present.
        if flags & 0x100 != 0 {
            at = at.and_then(|a| a.checked_add(4));
        }
        if flags & 0x200 != 0 {
            at = at.and_then(|a| a.checked_add(4));
        }
        return says(at);
    }
    FirstFlags::Silent
}

#[cfg(test)]
#[path = "boxes_tests.rs"]
mod tests;
