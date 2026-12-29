//! The recorded files of one camera as the live video they once were.
//!
//! The recorder writes one fragment per GOP. The analysis takes one per picture, with the time at which it arrived:
//! from a whole GOP it would see steps of seconds and take each for a gap. So every GOP is cut into its pictures here.
//! The bytes of the pictures are not changed.
//!
//! What cannot be played is told as a [`Hole`], never left out silently. Files are opened read-only.

use std::fs::File;
use std::os::unix::fs::FileExt as _;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use wardenlens_core::live::LiveFragment;
use wardenlens_core::mp4box::{
    ByteSource, FragmentEntry, FragmentTable, Mp4BoxError, SourceError, fragment_table,
    parse_header,
};
use wardenlens_fsutil::open_regular_nofollow;
use wardenlens_mp4::{Fragment, Sample, TIMESCALE};

use super::input::Segment;

/// A longer step than this between two pictures is a gap, as for the analysis (ADR 0017 section 2, "gap").
const LONGEST_STEP_MS: i64 = 1000;
/// The longest file the storage takes. Says how much is lost with a file that cannot be read.
const LONGEST_FILE_MS: i64 = 600_000;
/// The recorder ends a GOP at 16 MiB.
const MAX_GOP_BYTES: u64 = 32 * 1024 * 1024;
const TICKS_PER_MS: i64 = 90;

/// Video that is not played, from `from` to `to` (wall clock, milliseconds).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Hole {
    pub(super) from: i64,
    pub(super) to: i64,
    pub(super) why: &'static str,
}

/// One GOP, or a hole. In the order of time, but for video that is shown twice.
#[derive(Debug)]
pub(super) enum Piece {
    Gop(Gop),
    Hole(Hole),
}

#[derive(Debug)]
pub(super) struct Gop {
    /// It does not continue the GOP before it.
    pub(super) is_new: bool,
    pub(super) init: Vec<u8>,
    /// Each with its arrival time.
    pub(super) pictures: Vec<(i64, LiveFragment)>,
}

impl Gop {
    /// When its first picture arrived.
    pub(super) fn start(&self) -> i64 {
        self.pictures.first().map_or(0, |(at, _)| *at)
    }

    pub(super) fn starts_with_keyframe(&self) -> bool {
        self.pictures
            .first()
            .is_some_and(|(_, first)| first.is_sync)
    }
}

/// Reads the files and gives their pieces to `send` until it says no.
pub(super) fn play(segments: &[Segment], stop: &AtomicBool, send: impl FnMut(Piece) -> bool) {
    let mut player = Player {
        send,
        end: None,
        latest: i64::MIN,
        ticks: 0,
        avcc: Vec::new(),
        is_new: true,
    };
    let nexts = segments.iter().skip(1).map(|next| Some(next.start));
    for (segment, next) in segments.iter().zip(nexts.chain([None])) {
        // How long the last file is, only the file knows.
        let next = next.unwrap_or(segment.start);
        let next = next.min(segment.start.saturating_add(LONGEST_FILE_MS));
        if stop.load(Ordering::Relaxed) || !player.file(segment, next) {
            return;
        }
    }
}

struct Player<F> {
    send: F,
    /// Up to where the video is known: played, or told as a hole.
    end: Option<i64>,
    /// The latest arrival time.
    latest: i64,
    /// The media time of the next picture. It only goes on.
    ticks: u64,
    avcc: Vec<u8>,
    is_new: bool,
}

impl<F: FnMut(Piece) -> bool> Player<F> {
    /// Tells a hole up to `to`; what follows does not continue what was before.
    fn hole(&mut self, from: i64, to: i64, why: &'static str) -> bool {
        self.is_new = true;
        let to = to.max(from);
        self.end = Some(to);
        (self.send)(Piece::Hole(Hole { from, to, why }))
    }

    /// Plays one file. `next` is where the next one starts. Returns whether to go on.
    fn file(&mut self, segment: &Segment, next: i64) -> bool {
        let opened = open_regular_nofollow(&segment.path).map_err(|e| {
            if e.is_not_found() {
                "missing_file"
            } else {
                "unreadable_file"
            }
        });
        let read = opened.and_then(|(file, _)| Recording::open(file));
        let recording = match read {
            Ok(recording) => recording,
            Err(why) => {
                warn(&segment.path, why);
                let from = self.end.map_or(segment.start, |end| end.max(segment.start));
                return self.hole(from, next, why);
            }
        };
        if recording.table.avcc != self.avcc {
            self.avcc.clone_from(&recording.table.avcc);
            self.is_new = true;
        }
        let first = recording.table.fragments.first().map_or(0, |f| f.tfdt);
        for entry in &recording.table.fragments {
            let start = segment.start.saturating_add(to_ms(entry.tfdt, first));
            let ticks = entry.tfdt.saturating_add(entry.duration_ticks);
            let end = segment.start.saturating_add(to_ms(ticks, first));
            if let Some(known) = self.end {
                if start.saturating_add(LONGEST_STEP_MS) < known {
                    // Two files show the same time; the earlier one counts.
                    if !self.hole(start, end.min(known), "shown_twice") {
                        return false;
                    }
                    self.end = Some(known);
                    continue;
                }
                if start.saturating_sub(known) > LONGEST_STEP_MS && !self.hole(known, start, "gap")
                {
                    return false;
                }
            }
            if self.is_new && !entry.first_sample_sync {
                if !self.hole(start, end, "no_keyframe") {
                    return false;
                }
                continue;
            }
            match self.gop(&recording, entry, start) {
                Ok(true) => self.end = Some(end),
                Ok(false) => return false,
                Err(why) => {
                    warn(&segment.path, why);
                    if !self.hole(start, end, why) {
                        return false;
                    }
                }
            }
        }
        if recording.is_cut_off {
            warn(&segment.path, CUT_OFF);
            let end = self.end.unwrap_or(segment.start);
            return self.hole(end, next, CUT_OFF);
        }
        true
    }

    fn gop(
        &mut self,
        recording: &Recording,
        entry: &FragmentEntry,
        start: i64,
    ) -> Result<bool, &'static str> {
        let bytes = recording.gop(entry)?;
        let mut pictures = Vec::new();
        let mut at = 0_u64;
        for sample in samples(&bytes, entry).ok_or(DAMAGED)? {
            let mut fragment = Vec::with_capacity(sample.data.len().saturating_add(128));
            Fragment::write(1, self.ticks, &[sample], &mut fragment).map_err(|_| DAMAGED)?;
            // A file can start up to a second before the last one ended. An arrival never goes back.
            self.latest = self.latest.max(start.saturating_add(to_ms(at, 0)));
            let (ticks, duration) = (self.ticks, sample.duration);
            let fragment = LiveFragment::new(0, ticks, duration, sample.is_sync, fragment.into());
            pictures.push((self.latest, fragment));
            at = at.saturating_add(duration.into());
            self.ticks = ticks.saturating_add(duration.into());
        }
        let is_new = std::mem::take(&mut self.is_new);
        Ok((self.send)(Piece::Gop(Gop {
            is_new,
            init: recording.init.clone(),
            pictures,
        })))
    }
}

const DAMAGED: &str = "damaged_file";
const CUT_OFF: &str = "cut_off_file";

/// The path goes to the log of the user who named it, never into the report.
fn warn(path: &Path, why: &'static str) {
    tracing::warn!(path = %path.display(), why, "cannot play all of a file");
}

fn to_ms(ticks: u64, since: u64) -> i64 {
    let ticks = i64::try_from(ticks.saturating_sub(since)).unwrap_or(i64::MAX);
    ticks / TICKS_PER_MS
}

struct Recording {
    file: File,
    init: Vec<u8>,
    table: FragmentTable,
    is_cut_off: bool,
}

impl Recording {
    fn open(file: File) -> Result<Self, &'static str> {
        let len = file.metadata().map_err(|_| "unreadable_file")?.len();
        let mut source = Whole { file: &file, len };
        source.len = whole_boxes(&mut source).map_err(|_| "unreadable_file")?;
        // Without one whole box it is no recording.
        let is_cut_off = source.len > 0 && source.len < len;
        let table = fragment_table(&mut source, None).map_err(|e| match e {
            Mp4BoxError::Source(_) => "unreadable_file",
            Mp4BoxError::MissingBox("avcC") => "unsupported_codec",
            _ if is_cut_off => CUT_OFF,
            _ => DAMAGED,
        })?;
        if table.timescale != TIMESCALE {
            return Err("unsupported_timescale");
        }
        // The table has checked that this is at most 1 MiB.
        let mut init = vec![0; usize::try_from(table.init_len).map_err(|_| DAMAGED)?];
        file.read_exact_at(&mut init, 0)
            .map_err(|_| "unreadable_file")?;
        Ok(Self {
            file,
            init,
            table,
            is_cut_off,
        })
    }

    fn gop(&self, entry: &FragmentEntry) -> Result<Vec<u8>, &'static str> {
        let len = entry.total_len().ok().filter(|len| *len <= MAX_GOP_BYTES);
        let len = len.and_then(|len| usize::try_from(len).ok());
        let mut bytes = vec![0; len.ok_or(DAMAGED)?];
        self.file
            .read_exact_at(&mut bytes, entry.offset)
            .map_err(|_| "unreadable_file")?;
        Ok(bytes)
    }
}

/// The file up to `len`.
struct Whole<'a> {
    file: &'a File,
    len: u64,
}

impl ByteSource for Whole<'_> {
    fn byte_len(&self) -> u64 {
        self.len
    }

    fn read_exact_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), SourceError> {
        self.file
            .read_exact_at(buf, offset)
            .map_err(|_| SourceError)
    }
}

/// Up to where the file has whole boxes, a `moof` only with its `mdat`. A recording that was cut off ends inside one.
fn whole_boxes(source: &mut Whole<'_>) -> Result<u64, SourceError> {
    let (mut at, mut end) = (0_u64, 0);
    loop {
        let left = source.len.saturating_sub(at);
        let mut head = [0; 8];
        if left < 8 {
            return Ok(end);
        }
        source.read_exact_at(at, &mut head)?;
        match parse_header(&head, left) {
            Ok(header) => {
                at = at.saturating_add(header.size());
                if &header.fourcc() != b"moof" {
                    end = at;
                }
            }
            Err(Mp4BoxError::ExceedsParent { .. }) => return Ok(end),
            // Not cut off but wrong: the table says how.
            Err(_) => return Ok(source.len),
        }
    }
}

/// The pictures of a GOP. `None` unless its sample table is the one the recorder writes: length and duration of each,
/// and no order of display.
fn samples<'a>(gop: &'a [u8], entry: &FragmentEntry) -> Option<Vec<Sample<'a>>> {
    const FLAGS: u32 = 0x701;
    const IS_NON_SYNC: u32 = 0x0001_0000;
    let word = |bytes: &[u8]| Some(u32::from_be_bytes(*bytes.first_chunk()?));
    let (moof, mdat) = gop.split_at_checked(usize::try_from(entry.moof_len).ok()?)?;
    let after_tfdt = entry
        .tfdt_offset
        .checked_add(if entry.tfdt_wide { 8 } else { 4 })?;
    let trun = moof.get(usize::try_from(after_tfdt).ok()?..)?;
    let header = parse_header(trun, u64::try_from(trun.len()).ok()?).ok()?;
    let table = trun.get(8..usize::try_from(header.size()).ok()?)?;
    let (is_trun, flags) = (&header.fourcc() == b"trun", word(table)?);
    let count = word(table.get(4..)?)?;
    let first = word(table.get(8..)?)?;
    let is_ours = is_trun
        && flags & 0x00ff_ffff == FLAGS
        && u64::from(count) == entry.sample_count
        && u64::from(first) == entry.moof_len.checked_add(8)?;
    let (rows, _) = table.get(12..)?.as_chunks::<12>();
    let mut data = mdat.get(8..)?;
    if !is_ours || rows.len() != usize::try_from(count).ok()? {
        return None;
    }
    let mut samples = Vec::with_capacity(rows.len());
    for [d0, d1, d2, d3, size @ .., f0, f1, f2, f3] in rows {
        let (own, rest) = data.split_at_checked(usize::try_from(word(size)?).ok()?)?;
        data = rest;
        samples.push(Sample {
            data: own,
            duration: u32::from_be_bytes([*d0, *d1, *d2, *d3]),
            is_sync: u32::from_be_bytes([*f0, *f1, *f2, *f3]) & IS_NON_SYNC == 0,
        });
    }
    Some(samples)
}
