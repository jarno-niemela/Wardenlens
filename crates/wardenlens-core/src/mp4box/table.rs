//! The fragment table of one segment file and the init-segment field locator (ADR 0008 section 10).
//!
//! [`fragment_table`] is the adoption walk's sibling: the same bounds (file length, payload cap,
//! fragment cap, box cap), but it records one [`FragmentEntry`] per `moof`+`mdat` pair instead of
//! a summary, so a clip can be cut at fragment boundaries. [`init_fields`] finds the two duration
//! fields of an init segment so that the clip cutter can patch them.
//!
//! Stricter than the summary walk, because the cutter patches bytes in place: a `moof` holds
//! exactly one `mfhd`, one `traf`, one `tfhd` and one `tfdt`; a `tfhd` with a base data offset is
//! refused (the offsets of a copied fragment would no longer point at its `mdat`).

use super::error::Mp4BoxError;
use super::header::{BoxHeader, HEADER_LEN, parse_header};
use super::moof::{
    TFHD_BASE_DATA_OFFSET, TFHD_DEFAULT_DURATION, TFHD_SAMPLE_DESC_INDEX, TRUN_DATA_OFFSET,
    TRUN_FIRST_SAMPLE_FLAGS, TRUN_SAMPLE_CTO, TRUN_SAMPLE_DURATION, TRUN_SAMPLE_FLAGS,
    TRUN_SAMPLE_SIZE, parse_trun,
};
use super::source::ByteSource;
use super::tree::{Children, Reader, find_path, u32_at};
use super::walk::{
    MAX_FILE_LEN, MAX_FRAGMENTS, MAX_PAYLOAD_LEN, MAX_TOP_LEVEL_BOXES, parse_mdhd_timescale,
    read_payload,
};

const TFHD_DEFAULT_SIZE: u32 = 0x10;
const TFHD_DEFAULT_FLAGS: u32 = 0x20;
/// In a sample's flags word: the sample is not a sync sample.
const SAMPLE_IS_NON_SYNC: u32 = 0x0001_0000;

/// One `moof`+`mdat` pair of a segment file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FragmentEntry {
    /// File offset of the `moof` box.
    pub offset: u64,
    /// Size of the `moof` box.
    pub moof_len: u64,
    /// Size of the `mdat` box that directly follows, header included.
    pub mdat_len: u64,
    /// `tfdt` base media decode time, in the track timescale.
    pub tfdt: u64,
    /// Sum of the `trun` sample durations, in the track timescale.
    pub duration_ticks: u64,
    /// Number of samples.
    pub sample_count: u64,
    /// Whether the first sample is a sync sample. A fragment whose flags cannot be determined
    /// (no `trun` first-sample flags, per-sample flags or `tfhd` default) is **not** sync.
    pub first_sample_sync: bool,
    /// Offset of the 32-bit `mfhd` sequence number within the `moof`.
    pub seq_offset: u32,
    /// Offset of the `tfdt` value within the `moof`.
    pub tfdt_offset: u32,
    /// Whether the `tfdt` value is 64 bits wide (version 1); else 32 bits (version 0).
    pub tfdt_wide: bool,
}

impl FragmentEntry {
    /// `moof_len + mdat_len`, the bytes a copy of this fragment takes.
    ///
    /// # Errors
    /// [`Mp4BoxError::Overflow`] (not reachable for an entry from [`fragment_table`]).
    pub fn total_len(&self) -> Result<u64, Mp4BoxError> {
        self.moof_len
            .checked_add(self.mdat_len)
            .ok_or(Mp4BoxError::Overflow)
    }
}

/// What [`fragment_table`] learns about a segment file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FragmentTable {
    /// Length of the init segment: the file offset of the first `moof` (`ftyp` + `moov`, and any
    /// other box before it). At most [`MAX_PAYLOAD_LEN`].
    pub init_len: u64,
    /// The `mdhd` timescale.
    pub timescale: u32,
    /// The payload of the `avcC` box: the codec configuration (SPS and PPS).
    pub avcc: Vec<u8>,
    /// The fragments in file order, at least one. Truncated where [`fragment_table`] stopped.
    pub fragments: Vec<FragmentEntry>,
}

/// Walk a segment file and list its fragments.
///
/// `stop_at_ticks` is an offset from the first fragment's `tfdt`: the walk stops at the first
/// fragment that starts at or after it, so a long segment is not walked past the end of a clip.
/// `None` walks the whole file. The first fragment is always recorded.
///
/// Reads one 8-byte header at a time, skips `mdat` by offset and reads `moov` and `moof`
/// payloads only when at most [`MAX_PAYLOAD_LEN`] bytes.
///
/// # Errors
/// A typed [`Mp4BoxError`] for a malformed, oversized or incomplete file, or a source failure.
/// Never panics.
pub fn fragment_table<S: ByteSource>(
    source: &mut S,
    stop_at_ticks: Option<u64>,
) -> Result<FragmentTable, Mp4BoxError> {
    let len = source.byte_len();
    if len > MAX_FILE_LEN {
        return Err(Mp4BoxError::FileTooLarge { len });
    }
    let mut state = TableWalk::default();
    let mut offset = 0u64;
    let mut boxes = 0u64;
    while offset < len {
        boxes = boxes.checked_add(1).ok_or(Mp4BoxError::Overflow)?;
        if boxes > MAX_TOP_LEVEL_BOXES {
            return Err(Mp4BoxError::TooManyBoxes);
        }
        let header = read_header_at(source, offset, len)?;
        if !state.seen_ftyp && &header.fourcc() != b"ftyp" {
            return Err(Mp4BoxError::MissingBox("ftyp"));
        }
        match &header.fourcc() {
            b"ftyp" => state.visit_ftyp()?,
            b"moov" => state.visit_moov(source, offset, &header)?,
            b"moof" => {
                let next = offset
                    .checked_add(header.size())
                    .ok_or(Mp4BoxError::Overflow)?;
                if next >= len {
                    return Err(Mp4BoxError::IncompleteFragment);
                }
                let mdat = read_header_at(source, next, len)?;
                if &mdat.fourcc() != b"mdat" {
                    return Err(Mp4BoxError::IncompleteFragment);
                }
                if !state.visit_moof(source, offset, &header, mdat.size(), stop_at_ticks)? {
                    break;
                }
                offset = next.checked_add(mdat.size()).ok_or(Mp4BoxError::Overflow)?;
                continue;
            }
            b"mdat" => return Err(Mp4BoxError::MisplacedBox("mdat")),
            _ => {}
        }
        offset = offset
            .checked_add(header.size())
            .ok_or(Mp4BoxError::Overflow)?;
    }
    state.finish()
}

fn read_header_at<S: ByteSource>(
    source: &mut S,
    offset: u64,
    len: u64,
) -> Result<BoxHeader, Mp4BoxError> {
    let remaining = len.checked_sub(offset).ok_or(Mp4BoxError::Overflow)?;
    if remaining < HEADER_LEN {
        return Err(Mp4BoxError::TrailingPartialBox);
    }
    let mut head = [0u8; 8];
    source.read_exact_at(offset, &mut head)?;
    parse_header(&head, remaining)
}

#[derive(Default)]
struct TableWalk {
    seen_ftyp: bool,
    moov: Option<(u32, Vec<u8>)>,
    init_len: Option<u64>,
    fragments: Vec<FragmentEntry>,
    first_tfdt: Option<u64>,
}

impl TableWalk {
    fn visit_ftyp(&mut self) -> Result<(), Mp4BoxError> {
        if self.seen_ftyp {
            return Err(Mp4BoxError::DuplicateBox("ftyp"));
        }
        self.seen_ftyp = true;
        Ok(())
    }

    fn visit_moov<S: ByteSource>(
        &mut self,
        source: &mut S,
        offset: u64,
        header: &BoxHeader,
    ) -> Result<(), Mp4BoxError> {
        if self.moov.is_some() {
            return Err(Mp4BoxError::DuplicateBox("moov"));
        }
        let payload = read_payload(source, offset, header)?;
        let mut trak = None;
        let mut children = Children::new(&payload);
        while let Some(child) = children.next_child()? {
            if &child.header.fourcc() != b"trak" {
                continue;
            }
            if trak.is_some() {
                return Err(Mp4BoxError::DuplicateBox("trak"));
            }
            trak = Some(child.body);
        }
        let trak = trak.ok_or(Mp4BoxError::MissingBox("trak"))?;
        let mdhd =
            find_path(trak, &[*b"mdia", *b"mdhd"], 2)?.ok_or(Mp4BoxError::MissingBox("mdhd"))?;
        let timescale = parse_mdhd_timescale(mdhd)?;
        let stsd = find_path(trak, &[*b"mdia", *b"minf", *b"stbl", *b"stsd"], 2)?
            .ok_or(Mp4BoxError::MissingBox("stsd"))?;
        self.moov = Some((timescale, find_avcc(stsd)?));
        Ok(())
    }

    /// Record one fragment. Returns `false` when the walk should stop before it.
    fn visit_moof<S: ByteSource>(
        &mut self,
        source: &mut S,
        offset: u64,
        header: &BoxHeader,
        mdat_len: u64,
        stop_at_ticks: Option<u64>,
    ) -> Result<bool, Mp4BoxError> {
        if self.moov.is_none() {
            return Err(Mp4BoxError::FragmentBeforeMoov);
        }
        if self.init_len.is_none() {
            if offset > MAX_PAYLOAD_LEN {
                return Err(Mp4BoxError::PayloadTooLarge { len: offset });
            }
            self.init_len = Some(offset);
        }
        let count = u64::try_from(self.fragments.len()).map_err(|_| Mp4BoxError::Overflow)?;
        if count >= MAX_FRAGMENTS {
            return Err(Mp4BoxError::TooManyFragments);
        }
        let payload = read_payload(source, offset, header)?;
        let m = parse_moof_table(&payload, header.size(), mdat_len)?;
        if let (Some(first), Some(stop)) = (self.first_tfdt, stop_at_ticks)
            && m.tfdt.saturating_sub(first) >= stop
        {
            return Ok(false);
        }
        self.first_tfdt.get_or_insert(m.tfdt);
        self.fragments.push(FragmentEntry {
            offset,
            moof_len: header.size(),
            mdat_len,
            tfdt: m.tfdt,
            duration_ticks: m.ticks,
            sample_count: m.frames,
            first_sample_sync: m.first_sample_sync,
            seq_offset: m.seq_offset,
            tfdt_offset: m.tfdt_offset,
            tfdt_wide: m.tfdt_wide,
        });
        Ok(true)
    }

    fn finish(self) -> Result<FragmentTable, Mp4BoxError> {
        if !self.seen_ftyp {
            return Err(Mp4BoxError::MissingBox("ftyp"));
        }
        let (timescale, avcc) = self.moov.ok_or(Mp4BoxError::MissingBox("moov"))?;
        let init_len = self.init_len.ok_or(Mp4BoxError::MissingBox("moof+mdat"))?;
        Ok(FragmentTable {
            init_len,
            timescale,
            avcc,
            fragments: self.fragments,
        })
    }
}

/// `stsd` payload: version and flags, an entry count, then the sample entries; the first must be
/// `avc1`, whose 78-byte visual sample entry header is followed by child boxes including `avcC`.
fn find_avcc(stsd: &[u8]) -> Result<Vec<u8>, Mp4BoxError> {
    let entries = stsd.get(8..).ok_or(Mp4BoxError::TruncatedBox("stsd"))?;
    let mut children = Children::new(entries);
    while let Some(entry) = children.next_child()? {
        if &entry.header.fourcc() != b"avc1" {
            continue;
        }
        let inner = entry
            .body
            .get(78..)
            .ok_or(Mp4BoxError::TruncatedBox("avc1"))?;
        let mut kids = Children::new(inner);
        while let Some(kid) = kids.next_child()? {
            if &kid.header.fourcc() == b"avcC" {
                return Ok(kid.body.to_vec());
            }
        }
    }
    Err(Mp4BoxError::MissingBox("avcC"))
}

struct MoofTable {
    seq_offset: u32,
    tfdt: u64,
    tfdt_offset: u32,
    tfdt_wide: bool,
    frames: u64,
    ticks: u64,
    first_sample_sync: bool,
}

fn offset_u32(parts: &[usize]) -> Result<u32, Mp4BoxError> {
    let mut sum = 0usize;
    for p in parts {
        sum = sum.checked_add(*p).ok_or(Mp4BoxError::Overflow)?;
    }
    u32::try_from(sum).map_err(|_| Mp4BoxError::Overflow)
}

fn parse_moof_table(
    payload: &[u8],
    moof_len: u64,
    mdat_len: u64,
) -> Result<MoofTable, Mp4BoxError> {
    let moof_head = usize::try_from(HEADER_LEN).map_err(|_| Mp4BoxError::Overflow)?;
    let mut seq_offset = None;
    let mut traf = None;
    let mut children = Children::new(payload);
    while let Some(child) = children.next_child()? {
        let head = usize::try_from(child.header.header_len()).map_err(|_| Mp4BoxError::Overflow)?;
        match &child.header.fourcc() {
            b"mfhd" => {
                if seq_offset.is_some() {
                    return Err(Mp4BoxError::DuplicateBox("mfhd"));
                }
                if child.body.len() < 8 {
                    return Err(Mp4BoxError::TruncatedBox("mfhd"));
                }
                // version and flags (4), then the sequence number.
                seq_offset = Some(offset_u32(&[moof_head, child.start, head, 4])?);
            }
            b"traf" => {
                if traf.is_some() {
                    return Err(Mp4BoxError::DuplicateBox("traf"));
                }
                traf = Some((
                    child.body,
                    moof_head
                        .checked_add(child.start)
                        .and_then(|n| n.checked_add(head))
                        .ok_or(Mp4BoxError::Overflow)?,
                ));
            }
            _ => {}
        }
    }
    let seq_offset = seq_offset.ok_or(Mp4BoxError::MissingBox("mfhd"))?;
    let (traf_body, traf_body_at) = traf.ok_or(Mp4BoxError::MissingBox("traf"))?;
    let t = parse_traf_table(traf_body, traf_body_at, moof_len, mdat_len)?;
    Ok(MoofTable {
        seq_offset,
        tfdt: t.tfdt,
        tfdt_offset: t.tfdt_offset,
        tfdt_wide: t.tfdt_wide,
        frames: t.frames,
        ticks: t.ticks,
        first_sample_sync: t.first_sample_sync,
    })
}

struct TrafTable {
    tfdt: u64,
    tfdt_offset: u32,
    tfdt_wide: bool,
    frames: u64,
    ticks: u64,
    first_sample_sync: bool,
}

fn parse_traf_table(
    traf: &[u8],
    traf_body_at: usize,
    moof_len: u64,
    mdat_len: u64,
) -> Result<TrafTable, Mp4BoxError> {
    let mut tfhd = None;
    let mut tfdt = None;
    let mut children = Children::new(traf);
    while let Some(child) = children.next_child()? {
        let head = usize::try_from(child.header.header_len()).map_err(|_| Mp4BoxError::Overflow)?;
        match &child.header.fourcc() {
            b"tfhd" => {
                if tfhd.is_some() {
                    return Err(Mp4BoxError::DuplicateBox("tfhd"));
                }
                tfhd = Some(parse_tfhd_table(child.body)?);
            }
            b"tfdt" => {
                if tfdt.is_some() {
                    return Err(Mp4BoxError::DuplicateBox("tfdt"));
                }
                let (value, wide) = parse_tfdt(child.body)?;
                // version and flags (4) precede the value.
                let at = offset_u32(&[traf_body_at, child.start, head, 4])?;
                tfdt = Some((value, at, wide));
            }
            _ => {}
        }
    }
    let tfhd = tfhd.ok_or(Mp4BoxError::MissingBox("tfhd"))?;
    let (tfdt, tfdt_offset, tfdt_wide) = tfdt.ok_or(Mp4BoxError::MissingBox("tfdt"))?;
    let mut frames = 0u64;
    let mut ticks = 0u64;
    let mut first_flags: Option<Option<u32>> = None;
    // Sample data must lie in the mdat payload that follows the moof (ADR 0005 section 9). A run
    // with a data offset starts there (relative to the moof start, `default-base-is-moof`); a run
    // without one starts where the previous run ended, and for the first run that is the base data
    // offset, the first byte of the moof (ISO 14496-12 8.8.8), so it fails the `data_lo` check.
    let data_lo = moof_len
        .checked_add(HEADER_LEN)
        .ok_or(Mp4BoxError::Overflow)?;
    let data_hi = moof_len
        .checked_add(mdat_len)
        .ok_or(Mp4BoxError::Overflow)?;
    let mut cursor = 0u64;
    let mut children = Children::new(traf);
    while let Some(child) = children.next_child()? {
        if &child.header.fourcc() != b"trun" {
            continue;
        }
        let stats = parse_trun(child.body, tfhd.duration)?;
        let (data_offset, run_len) = trun_extent(child.body, tfhd.size)?;
        let start = match data_offset {
            Some(o) => u64::try_from(o).map_err(|_| Mp4BoxError::SampleDataOutsideMdat)?,
            None => cursor,
        };
        let end = start
            .checked_add(run_len)
            .ok_or(Mp4BoxError::SampleDataOutsideMdat)?;
        // A run with no sample bytes (no samples, or only zero-size samples) and no offset holds
        // no data: nothing to place.
        if run_len > 0 || data_offset.is_some() {
            if start < data_lo || end > data_hi {
                return Err(Mp4BoxError::SampleDataOutsideMdat);
            }
            cursor = end;
        }
        if first_flags.is_none() && stats.frames > 0 {
            first_flags = Some(trun_first_flags(child.body, tfhd.flags)?);
        }
        frames = frames
            .checked_add(stats.frames)
            .ok_or(Mp4BoxError::Overflow)?;
        ticks = ticks
            .checked_add(stats.ticks)
            .ok_or(Mp4BoxError::Overflow)?;
    }
    let first_sample_sync = matches!(first_flags, Some(Some(f)) if f & SAMPLE_IS_NON_SYNC == 0);
    Ok(TrafTable {
        tfdt,
        tfdt_offset,
        tfdt_wide,
        frames,
        ticks,
        first_sample_sync,
    })
}

struct TfhdTable {
    duration: Option<u32>,
    size: Option<u32>,
    flags: Option<u32>,
}

fn parse_tfhd_table(payload: &[u8]) -> Result<TfhdTable, Mp4BoxError> {
    let mut r = Reader::new(payload, "tfhd");
    let flags = r.u32()? & 0x00ff_ffff;
    r.skip(4)?; // track_id
    if flags & TFHD_BASE_DATA_OFFSET != 0 {
        // Offsets would be relative to a file position that a copy does not keep.
        return Err(Mp4BoxError::InvalidField("tfhd"));
    }
    if flags & TFHD_SAMPLE_DESC_INDEX != 0 {
        r.skip(4)?;
    }
    let default_duration = if flags & TFHD_DEFAULT_DURATION != 0 {
        Some(r.u32()?)
    } else {
        None
    };
    let default_size = if flags & TFHD_DEFAULT_SIZE != 0 {
        Some(r.u32()?)
    } else {
        None
    };
    let default_flags = if flags & TFHD_DEFAULT_FLAGS != 0 {
        Some(r.u32()?)
    } else {
        None
    };
    Ok(TfhdTable {
        duration: default_duration,
        size: default_size,
        flags: default_flags,
    })
}

/// The value and whether it is 64 bits wide.
fn parse_tfdt(payload: &[u8]) -> Result<(u64, bool), Mp4BoxError> {
    let mut r = Reader::new(payload, "tfdt");
    match r.u32()? >> 24 {
        0 => Ok((u64::from(r.u32()?), false)),
        1 => {
            let hi = u64::from(r.u32()?);
            let lo = u64::from(r.u32()?);
            Ok(((hi << 32) | lo, true))
        }
        _ => Err(Mp4BoxError::InvalidField("tfdt")),
    }
}

/// A `trun`'s data offset (relative to the `moof`, if it has one) and the total size of its
/// samples, from the per-sample sizes or else the `tfhd` default. Bounded by the `trun` payload.
fn trun_extent(
    payload: &[u8],
    default_size: Option<u32>,
) -> Result<(Option<i32>, u64), Mp4BoxError> {
    let mut r = Reader::new(payload, "trun");
    let flags = r.u32()? & 0x00ff_ffff;
    let count = u64::from(r.u32()?);
    let data_offset = if flags & TRUN_DATA_OFFSET != 0 {
        Some(i32::from_be_bytes(r.u32()?.to_be_bytes()))
    } else {
        None
    };
    if flags & TRUN_FIRST_SAMPLE_FLAGS != 0 {
        r.skip(4)?;
    }
    if count == 0 {
        return Ok((data_offset, 0));
    }
    if flags & TRUN_SAMPLE_SIZE == 0 {
        let size = default_size.ok_or(Mp4BoxError::MissingSampleSize)?;
        let total = count
            .checked_mul(u64::from(size))
            .ok_or(Mp4BoxError::SampleDataOutsideMdat)?;
        return Ok((data_offset, total));
    }
    let present = [
        TRUN_SAMPLE_DURATION,
        TRUN_SAMPLE_SIZE,
        TRUN_SAMPLE_FLAGS,
        TRUN_SAMPLE_CTO,
    ];
    let entry_size = present
        .iter()
        .filter(|f| flags & **f != 0)
        .count()
        .checked_mul(4)
        .ok_or(Mp4BoxError::Overflow)?;
    // The size field follows the duration field, if there is one.
    let size_at = if flags & TRUN_SAMPLE_DURATION != 0 {
        4
    } else {
        0
    };
    let mut total = 0u64;
    let mut seen = 0u64;
    for entry in r.rest().chunks_exact(entry_size) {
        if seen >= count {
            break;
        }
        total = total
            .checked_add(u64::from(u32_at(entry, size_at, "trun")?))
            .ok_or(Mp4BoxError::SampleDataOutsideMdat)?;
        seen = seen.checked_add(1).ok_or(Mp4BoxError::Overflow)?;
    }
    // `parse_trun` has already checked that `count` entries fit the payload (`SampleTableTooLarge`),
    // so `seen == count` here.
    Ok((data_offset, total))
}

/// The flags word of the first sample of a `trun` with at least one sample, if one is given.
fn trun_first_flags(payload: &[u8], default: Option<u32>) -> Result<Option<u32>, Mp4BoxError> {
    let mut r = Reader::new(payload, "trun");
    let flags = r.u32()? & 0x00ff_ffff;
    r.skip(4)?; // sample_count
    if flags & TRUN_DATA_OFFSET != 0 {
        r.skip(4)?;
    }
    if flags & TRUN_FIRST_SAMPLE_FLAGS != 0 {
        return Ok(Some(r.u32()?));
    }
    if flags & TRUN_SAMPLE_FLAGS != 0 {
        if flags & TRUN_SAMPLE_DURATION != 0 {
            r.skip(4)?;
        }
        if flags & TRUN_SAMPLE_SIZE != 0 {
            r.skip(4)?;
        }
        return Ok(Some(r.u32()?));
    }
    Ok(default)
}

/// Where the two duration fields of an init segment are (ADR 0008 section 10, header).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InitFields {
    /// The `mvhd` timescale.
    pub mvhd_timescale: u32,
    /// Offset of the `mvhd` duration field.
    pub mvhd_duration_offset: usize,
    /// Whether the `mvhd` duration is 64 bits wide (version 1); else 32 bits.
    pub mvhd_duration_wide: bool,
    /// Offset and width (`true` is 64 bits) of the `mehd` fragment duration, if there is a `mehd`.
    pub mehd_duration: Option<(usize, bool)>,
}

/// Locate `moov/mvhd` and `moov/mvex/mehd` in an init segment (`ftyp` + `moov`).
///
/// # Errors
/// A typed [`Mp4BoxError`] if the bytes are not a walkable init segment with exactly one `moov`
/// holding exactly one `mvhd` (and at most one `mvex` holding at most one `mehd`).
pub fn init_fields(init: &[u8]) -> Result<InitFields, Mp4BoxError> {
    let mut moov = None;
    let mut top = Children::new(init);
    while let Some(child) = top.next_child()? {
        if &child.header.fourcc() == b"moov" {
            if moov.is_some() {
                return Err(Mp4BoxError::DuplicateBox("moov"));
            }
            let head =
                usize::try_from(child.header.header_len()).map_err(|_| Mp4BoxError::Overflow)?;
            moov = Some((
                child.body,
                child.start.checked_add(head).ok_or(Mp4BoxError::Overflow)?,
            ));
        }
    }
    let (body, body_at) = moov.ok_or(Mp4BoxError::MissingBox("moov"))?;
    let mut movie_header = None;
    let mut ext_header = None;
    let mut children = Children::new(body);
    while let Some(child) = children.next_child()? {
        let head = usize::try_from(child.header.header_len()).map_err(|_| Mp4BoxError::Overflow)?;
        let at = body_at
            .checked_add(child.start)
            .and_then(|n| n.checked_add(head))
            .ok_or(Mp4BoxError::Overflow)?;
        match &child.header.fourcc() {
            b"mvhd" => {
                if movie_header.is_some() {
                    return Err(Mp4BoxError::DuplicateBox("mvhd"));
                }
                movie_header = Some(parse_mvhd(child.body, at)?);
            }
            b"mvex" => {
                let mut kids = Children::new(child.body);
                while let Some(kid) = kids.next_child()? {
                    if &kid.header.fourcc() != b"mehd" {
                        continue;
                    }
                    if ext_header.is_some() {
                        return Err(Mp4BoxError::DuplicateBox("mehd"));
                    }
                    let kid_head = usize::try_from(kid.header.header_len())
                        .map_err(|_| Mp4BoxError::Overflow)?;
                    let kat = at
                        .checked_add(kid.start)
                        .and_then(|n| n.checked_add(kid_head))
                        .ok_or(Mp4BoxError::Overflow)?;
                    ext_header = Some(parse_mehd(kid.body, kat)?);
                }
            }
            _ => {}
        }
    }
    let (mvhd_timescale, mvhd_duration_offset, mvhd_duration_wide) =
        movie_header.ok_or(Mp4BoxError::MissingBox("mvhd"))?;
    Ok(InitFields {
        mvhd_timescale,
        mvhd_duration_offset,
        mvhd_duration_wide,
        mehd_duration: ext_header,
    })
}

/// `(timescale, duration offset, wide)`; `at` is the offset of the payload.
fn parse_mvhd(payload: &[u8], at: usize) -> Result<(u32, usize, bool), Mp4BoxError> {
    let mut r = Reader::new(payload, "mvhd");
    let (skip, wide) = match r.u32()? >> 24 {
        0 => (8usize, false),
        1 => (16usize, true),
        _ => return Err(Mp4BoxError::InvalidField("mvhd")),
    };
    r.skip(skip)?;
    let timescale = r.u32()?;
    let field = 4usize
        .checked_add(skip)
        .and_then(|n| n.checked_add(4))
        .ok_or(Mp4BoxError::Overflow)?;
    let width = if wide { 8 } else { 4 };
    if payload.len() < field.checked_add(width).ok_or(Mp4BoxError::Overflow)? {
        return Err(Mp4BoxError::TruncatedBox("mvhd"));
    }
    Ok((
        timescale,
        at.checked_add(field).ok_or(Mp4BoxError::Overflow)?,
        wide,
    ))
}

/// `(duration offset, wide)`; `at` is the offset of the payload.
fn parse_mehd(payload: &[u8], at: usize) -> Result<(usize, bool), Mp4BoxError> {
    let mut r = Reader::new(payload, "mehd");
    let wide = match r.u32()? >> 24 {
        0 => false,
        1 => true,
        _ => return Err(Mp4BoxError::InvalidField("mehd")),
    };
    let width = if wide { 8 } else { 4 };
    if payload.len() < 4usize.checked_add(width).ok_or(Mp4BoxError::Overflow)? {
        return Err(Mp4BoxError::TruncatedBox("mehd"));
    }
    Ok((at.checked_add(4).ok_or(Mp4BoxError::Overflow)?, wide))
}
