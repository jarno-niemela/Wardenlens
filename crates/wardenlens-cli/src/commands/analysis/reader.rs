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
    ByteSource, FragmentEntry, FragmentTable, MAX_FILE_LEN, MAX_FRAGMENTS, Mp4BoxError,
    SourceError, fragment_table, parse_header,
};
use wardenlens_fsutil::open_regular_nofollow;
use wardenlens_mp4::{Fragment, Sample, TIMESCALE};

use super::input::Segment;

/// A longer step than this between two pictures is a gap, as for the analysis (ADR 0017 section 2, "gap").
pub(super) const LONGEST_STEP_MS: i64 = 1000;
/// The longest file the storage takes. Says how much is lost with a file that cannot be read.
pub(super) const LONGEST_FILE_MS: i64 = 600_000;
/// The recorder ends a GOP at 16 MiB.
const MAX_GOP_BYTES: u64 = 32 * 1024 * 1024;
const TICKS_PER_MS: i64 = 90;
/// How long a picture before a gap is taken to be shown at most: one frame of the analysis.
const SHOWN_TICKS: u32 = 18_000;
/// More boxes than the table takes: a `moof` and an `mdat` per fragment, and a few others.
const MOST_BOXES: u64 = MAX_FRAGMENTS * 3;

/// Why video is not played.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cause {
    /// No file has it.
    Gap,
    MissingFile,
    UnreadableFile,
    DamagedFile,
    CutOffFile,
    TooLargeFile,
    UnsupportedCodec,
    UnsupportedTimescale,
    /// The rest of a GOP after a gap: it cannot be decoded without its beginning.
    NoKeyframe,
    /// The rest of a GOP that begins in video which was played already.
    Overlap,
    DecoderFailed,
}

impl Cause {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Gap => "gap",
            Self::MissingFile => "missing_file",
            Self::UnreadableFile => "unreadable_file",
            Self::DamagedFile => "damaged_file",
            Self::CutOffFile => "cut_off_file",
            Self::TooLargeFile => "too_large_file",
            Self::UnsupportedCodec => "unsupported_codec",
            Self::UnsupportedTimescale => "unsupported_timescale",
            Self::NoKeyframe => "no_keyframe",
            Self::Overlap => "overlap",
            Self::DecoderFailed => "decoder_failed",
        }
    }
}

/// Video that is not played, from `from` to `to` (wall clock, milliseconds).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Hole {
    pub(super) from: i64,
    pub(super) to: i64,
    pub(super) why: Cause,
}

impl Hole {
    pub(super) const fn ms(&self) -> i64 {
        self.to.saturating_sub(self.from)
    }
}

/// The video of a camera in the order of time. Each piece begins where the one before it ended, but for [`Gop::step`].
#[derive(Debug)]
pub(super) enum Piece {
    Gop(Gop),
    Hole(Hole),
    /// So many milliseconds were in an earlier file too and are left out. They take no time.
    Twice(i64),
}

/// A GOP, or its part before a gap.
#[derive(Debug)]
pub(super) struct Gop {
    /// It does not continue the GOP before it.
    pub(super) is_new: bool,
    pub(super) init: Vec<u8>,
    /// Each with its arrival time.
    pub(super) pictures: Vec<(i64, LiveFragment)>,
    /// How much later it begins than the piece before it ended; earlier if negative. At most [`LONGEST_STEP_MS`] either
    /// way: files do not begin on the millisecond.
    pub(super) step: i64,
    /// How long it is.
    pub(super) ms: i64,
    /// The end of its last picture.
    pub(super) end: i64,
}

impl Gop {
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
        at: segments.first().map_or(0, |first| first.start),
        earlier: i64::MIN,
        latest: None,
        arrival: i64::MIN,
        ticks: 0,
        avcc: Vec::new(),
        is_new: true,
    };
    let nexts = segments.iter().skip(1).map(|next| Some(next.start));
    for (segment, next) in segments.iter().zip(nexts.chain([None])) {
        if stop.load(Ordering::Relaxed) || !player.file(segment, next) {
            return;
        }
    }
}

/// The stretches of wall clock that a file has video of, as its table says: in order, and apart by more than a step between two
/// pictures. A file that cannot be read can have had all the time up to `next`, where the next one starts, and one that is cut off all
/// after its last GOP.
pub(super) fn stretches(segment: &Segment, next: Option<i64>) -> Vec<(i64, i64)> {
    let recording = open_regular_nofollow(&segment.path).ok();
    let recording = recording.and_then(|(file, _)| Recording::open(file).ok());
    let has_lost = recording.as_ref().is_none_or(|it| it.is_cut_off);
    let entries = recording.map_or(Vec::new(), |it| it.table.fragments);
    let entries = entries.as_slice();
    let base = first_ticks(entries);
    let longest = segment.start.saturating_add(LONGEST_FILE_MS);
    let on_the_wall = |ticks: u64| segment.start.saturating_add(to_ms(ticks, base));
    let gops = entries.iter().map(|entry| {
        let end = on_the_wall(entry.tfdt.saturating_add(entry.duration_ticks));
        (on_the_wall(entry.tfdt), end.min(longest))
    });
    let mut gops: Vec<_> = gops.collect();
    if has_lost {
        let end = gops.iter().map(|(_, end)| *end).max();
        let end = end.unwrap_or(segment.start);
        let until = next.unwrap_or(i64::MAX).min(longest);
        gops.push((end, until.max(end)));
    }
    gops.sort_unstable();
    let mut apart: Vec<(i64, i64)> = Vec::new();
    for (from, to) in gops {
        match apart.last_mut() {
            Some((_, last)) if from.saturating_sub(*last) <= LONGEST_STEP_MS => {
                *last = to.max(*last);
            }
            _ => apart.push((from, to)),
        }
    }
    apart
}

/// Where a GOP lies on the wall clock.
struct Place {
    start: i64,
    end: i64,
    /// Where the next GOP or file begins, or the longest file ends. No gap leads past it.
    limit: i64,
    /// The same without the next GOP.
    file_limit: i64,
}

impl Place {
    /// Files overlap a little, so a second past the limit is allowed.
    const fn is_past(&self, at: i64) -> bool {
        at > self.limit.saturating_add(LONGEST_STEP_MS)
    }

    const fn is_past_the_file(&self, at: i64) -> bool {
        at > self.file_limit.saturating_add(LONGEST_STEP_MS)
    }
}

/// The media time at which a file starts. If the first GOP is later than the second, its time is wrong.
fn first_ticks(entries: &[FragmentEntry]) -> u64 {
    match entries {
        [first, second, ..] if first.tfdt > second.tfdt => {
            second.tfdt.saturating_sub(first.duration_ticks)
        }
        [first, ..] => first.tfdt,
        [] => 0,
    }
}

struct Player<F> {
    send: F,
    /// Every millisecond up to here is in a piece. The only place that moves it forward is a piece.
    at: i64,
    /// How far the files before this one have reached.
    earlier: i64,
    /// The arrival of the last picture, if that is what lies before `at`.
    latest: Option<i64>,
    /// The latest arrival of all. It never goes back.
    arrival: i64,
    /// The media time of the next picture. It only goes on.
    ticks: u64,
    avcc: Vec<u8>,
    is_new: bool,
}

impl<F: FnMut(Piece) -> bool> Player<F> {
    /// Whether video from `start` on comes after a gap: as for the analysis, counted from the beginning of the last
    /// picture.
    fn is_gap(&self, start: i64) -> bool {
        let is_step = |latest: i64| start.saturating_sub(latest) > LONGEST_STEP_MS;
        self.latest.map_or(start > self.at, is_step)
    }

    /// Everything from `at` to `to` is lost; what follows does not continue what was before.
    fn hole(&mut self, to: i64, why: Cause) -> bool {
        let (from, to) = (self.at, to.max(self.at));
        self.is_new = true;
        self.at = to;
        self.latest = None;
        (self.send)(Piece::Hole(Hole { from, to, why }))
    }

    /// Where a GOP that would lie at `place` up to `end` ends if it follows what was before: its own time is wrong.
    fn instead(&self, place: &Place, end: i64) -> i64 {
        let ms = end.saturating_sub(place.start);
        self.at.saturating_add(ms).min(place.limit)
    }

    /// What lies between `start` and `to` is lost, and what lies before `start` if it is a gap.
    fn lose(&mut self, start: i64, to: i64, why: Cause) -> bool {
        (!self.is_gap(start) || self.hole(start, Cause::Gap)) && self.hole(to, why)
    }

    /// Plays one file. `next` is where the next one starts. Returns whether to go on.
    fn file(&mut self, segment: &Segment, next: Option<i64>) -> bool {
        let longest = segment.start.saturating_add(LONGEST_FILE_MS);
        // How long a last file is, only the file knows.
        let guess = next.map_or(segment.start, |next| next.min(longest));
        let opened = open_regular_nofollow(&segment.path).map_err(|e| {
            if e.is_not_found() {
                Cause::MissingFile
            } else {
                Cause::UnreadableFile
            }
        });
        let recording = match opened.and_then(|(file, _)| Recording::open(file)) {
            Ok(recording) => recording,
            Err(why) => {
                warn(&segment.path, why);
                return self.lose(segment.start, guess, why);
            }
        };
        if recording.table.avcc != self.avcc {
            self.avcc.clone_from(&recording.table.avcc);
            self.is_new = true;
        }
        self.earlier = self.at;
        let entries = &recording.table.fragments;
        let base = first_ticks(entries);
        let on_the_wall = |ticks: u64| segment.start.saturating_add(to_ms(ticks, base));
        let nexts = entries.iter().skip(1).map(|next| on_the_wall(next.tfdt));
        // Up to where this file has shown its video.
        let mut own = segment.start;
        let file_limit = next.unwrap_or(i64::MAX).min(longest);
        for (entry, following) in entries.iter().zip(nexts.chain([i64::MAX])) {
            let is_back = |start: i64| start.saturating_add(LONGEST_STEP_MS) < own;
            // If the following GOP turns the time back, that one is wrong and says nothing about this one.
            let following = if is_back(following) {
                i64::MAX
            } else {
                following
            };
            let place = Place {
                start: on_the_wall(entry.tfdt),
                end: on_the_wall(entry.tfdt.saturating_add(entry.duration_ticks)),
                limit: file_limit.min(following),
                file_limit,
            };
            let goes_on = if is_back(place.start)
                || (self.is_gap(place.start) && place.is_past(place.start))
            {
                // If a wrong time were taken for true, all good video up to it would be left out.
                self.damaged(&segment.path, self.instead(&place, place.end))
            } else {
                own = place.end.min(place.limit).max(own);
                let played = self.gop(&segment.path, &recording, entry, &place);
                played.unwrap_or_else(|why| {
                    warn(&segment.path, why);
                    self.lose(place.start, place.end.min(place.limit), why)
                })
            };
            if !goes_on {
                return false;
            }
        }
        if recording.is_cut_off {
            warn(&segment.path, Cause::CutOffFile);
            return self.hole(guess, Cause::CutOffFile);
        }
        true
    }

    /// A wrong time or duration in the file costs everything up to `to`.
    fn damaged(&mut self, path: &Path, to: i64) -> bool {
        warn(path, Cause::DamagedFile);
        self.hole(to, Cause::DamagedFile)
    }

    /// Plays one GOP, or tells why it is not played. An error if nothing was told yet.
    fn gop(
        &mut self,
        path: &Path,
        recording: &Recording,
        entry: &FragmentEntry,
        place: &Place,
    ) -> Result<bool, Cause> {
        let bytes = recording.gop(entry)?;
        let samples = samples(&bytes, entry).ok_or(Cause::DamagedFile)?;
        let is_long = |sample: &Sample<'_>| to_ms(sample.duration.into(), 0) > LONGEST_STEP_MS;
        // The time after a long picture is a gap, so it ends where the next video begins.
        let end = if samples.iter().any(is_long) {
            place.end.min(place.limit)
        } else {
            place.end
        };
        if place.start.saturating_add(LONGEST_STEP_MS) < self.at {
            if place.start.saturating_add(LONGEST_STEP_MS) >= self.earlier {
                // The time of the GOP before it in this file is wrong and has taken the place of this one.
                return Ok(self.damaged(path, end));
            }
            // Two files show the same time; the earlier one counts.
            self.is_new = true;
            let twice = end.min(self.at).saturating_sub(place.start);
            return Ok((self.send)(Piece::Twice(twice))
                && (end <= self.at || self.hole(end, Cause::Overlap)));
        }
        if self.is_gap(place.start) {
            if place.is_past_the_file(end) {
                // Its time is a little too late: it would take the place of the first GOP of the next file.
                return Ok(self.damaged(path, self.instead(place, end)));
            }
            if !self.hole(place.start, Cause::Gap) {
                return Ok(false);
            }
        }
        let mut pictures = Vec::with_capacity(samples.len());
        let (mut from, mut ticks) = (place.start, 0_u64);
        for mut sample in samples {
            let at = place.start.saturating_add(to_ms(ticks, 0));
            ticks = ticks.saturating_add(sample.duration.into());
            if self.is_new && pictures.is_empty() && !sample.is_sync {
                return Ok(self.hole(end, Cause::NoKeyframe));
            }
            // The recorder writes a time without video as a long picture.
            let is_long = is_long(&sample);
            if is_long {
                let left = place.limit.saturating_sub(at).max(1);
                let left = u32::try_from(left.saturating_mul(TICKS_PER_MS)).unwrap_or(u32::MAX);
                sample.duration = left.min(SHOWN_TICKS);
            }
            let shown = sample.duration;
            pictures.push(self.picture(at, &sample)?);
            if is_long {
                let until = at.saturating_add(to_ms(shown.into(), 0));
                let next = place.start.saturating_add(to_ms(ticks, 0));
                if !self.played(recording, from, until, std::mem::take(&mut pictures)) {
                    return Ok(false);
                }
                if place.is_past(next) {
                    // The duration is wrong, and with it the time of all that follows.
                    return Ok(self.damaged(path, place.limit));
                }
                if !self.hole(next.min(place.limit), Cause::Gap) {
                    return Ok(false);
                }
                from = next;
            }
        }
        Ok(pictures.is_empty() || self.played(recording, from, end, pictures))
    }

    /// The fragment of one picture, and its arrival.
    fn picture(&mut self, at: i64, sample: &Sample<'_>) -> Result<(i64, LiveFragment), Cause> {
        let mut bytes = Vec::with_capacity(sample.data.len().saturating_add(128));
        Fragment::write(1, self.ticks, &[*sample], &mut bytes).map_err(|_| Cause::DamagedFile)?;
        let (ticks, duration) = (self.ticks, sample.duration);
        self.ticks = ticks.saturating_add(duration.into());
        self.arrival = self.arrival.max(at);
        let fragment = LiveFragment::new(0, ticks, duration, sample.is_sync, bytes.into());
        Ok((self.arrival, fragment))
    }

    fn played(
        &mut self,
        recording: &Recording,
        from: i64,
        end: i64,
        pictures: Vec<(i64, LiveFragment)>,
    ) -> bool {
        let step = from.saturating_sub(self.at);
        self.at = end;
        self.latest = Some(self.arrival);
        (self.send)(Piece::Gop(Gop {
            is_new: std::mem::take(&mut self.is_new),
            init: recording.init.clone(),
            pictures,
            step,
            ms: end.saturating_sub(from),
            end,
        }))
    }
}

/// The path goes to the log of the user who named it, never into the report. It is escaped: a name can hold the codes
/// that control a terminal.
fn warn(path: &Path, why: Cause) {
    tracing::warn!(?path, why = why.as_str(), "cannot play all of a file");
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
    fn open(file: File) -> Result<Self, Cause> {
        let len = file.metadata().map_err(|_| Cause::UnreadableFile)?.len();
        // The table would say so too, but only after a look at each box.
        if len > MAX_FILE_LEN {
            return Err(Cause::TooLargeFile);
        }
        let mut source = Whole { file: &file, len };
        source.len = whole_boxes(&mut source).map_err(|_| Cause::UnreadableFile)?;
        // Without one whole box it is no recording.
        let is_cut_off = source.len > 0 && source.len < len;
        let table = fragment_table(&mut source, None).map_err(|e| match e {
            Mp4BoxError::Source(_) => Cause::UnreadableFile,
            Mp4BoxError::MissingBox("avcC") => Cause::UnsupportedCodec,
            _ if is_cut_off => Cause::CutOffFile,
            _ => Cause::DamagedFile,
        })?;
        if table.timescale != TIMESCALE {
            return Err(Cause::UnsupportedTimescale);
        }
        // The table has checked that this is at most 1 MiB.
        let mut init = vec![0; usize::try_from(table.init_len).map_err(|_| Cause::DamagedFile)?];
        file.read_exact_at(&mut init, 0)
            .map_err(|_| Cause::UnreadableFile)?;
        Ok(Self {
            file,
            init,
            table,
            is_cut_off,
        })
    }

    fn gop(&self, entry: &FragmentEntry) -> Result<Vec<u8>, Cause> {
        let len = entry.total_len().ok().filter(|len| *len <= MAX_GOP_BYTES);
        let len = len.and_then(|len| usize::try_from(len).ok());
        let mut bytes = vec![0; len.ok_or(Cause::DamagedFile)?];
        self.file
            .read_exact_at(&mut bytes, entry.offset)
            .map_err(|_| Cause::UnreadableFile)?;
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
    for _ in 0..MOST_BOXES {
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
    Ok(source.len)
}

/// The pictures of a GOP. `None` unless its sample table is the one the recorder writes, with the length and duration of
/// each and no order of display, and unless the pictures are all that the GOP holds.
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
    if &header.fourcc() != b"trun" || word(table)? & 0x00ff_ffff != FLAGS {
        return None;
    }
    // After the flags, the count and the place of the data.
    let (rows, _) = table.get(12..)?.as_chunks::<12>();
    let mut data = mdat.get(8..)?;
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
    data.is_empty().then_some(samples)
}
