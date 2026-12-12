//! Recorded video for the browser tests (task #309, ADR 0011 section 4): a camera's recordings in the fake world, the
//! listing and the segment files the real `wardenlens-api` recordings and clip routes read, and a log of the requests
//! the server saw, so a test can check what range the page asked the clip route for.
//!
//! Every segment is the committed synthetic fixture (`fixtures/testpattern-320x180.mp4`: 2 s, two 1 s fragments, each
//! starting on a keyframe) cut into the shape the recorder writes (the init segment, then each `moof` and `mdat`), so
//! the clip route's planner and the browser's decoder both see real, valid media. No site footage.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use wardenlens_core::camera::CameraId;
use wardenlens_core::recording::SegmentRecord;
use wardenlens_core::storage::{
    IndexedSegment, MemoryHandle, MemorySegmentFiles, OpenedSegment, SegmentCursor, SegmentFiles,
    SegmentId, SegmentListError, SegmentOpenError, SegmentPage, Tier,
};
use wardenlens_core::time::{Timestamp, UnixMs};

use crate::error::Error;
use crate::live::{FIXTURE_MP4, Fixture};

/// The media duration of one recorded segment: the fixture's two seconds.
pub const SEGMENT_MS: i64 = 2000;

/// A stretch of recording with no gap: `segments` back-to-back segments of [`SEGMENT_MS`], the first one starting
/// `ago_ms` before the world's start (`START_UNIX_MS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    /// How long before the start of the world the first segment starts, milliseconds.
    pub ago_ms: i64,
    /// How many segments follow each other.
    pub segments: u32,
}

/// The recordings of a world.
#[derive(Clone)]
pub(crate) struct Recordings {
    rows: Arc<Mutex<Vec<IndexedSegment>>>,
    files: Arc<MemorySegmentFiles>,
    next_id: Arc<Mutex<u64>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Recordings {
    pub(crate) fn new() -> Self {
        Self {
            rows: Arc::new(Mutex::new(Vec::new())),
            files: Arc::new(MemorySegmentFiles::new()),
            next_id: Arc::new(Mutex::new(1)),
        }
    }

    /// What every segment holds: the fixture's init segment and fragments, without its trailing `mfra`.
    pub(crate) fn segment_file() -> Result<Vec<u8>, Error> {
        let fixture = Fixture::parse(FIXTURE_MP4)?;
        let mut file = fixture.init.to_vec();
        for fragment in &fixture.fragments {
            file.extend_from_slice(fragment);
        }
        Ok(file)
    }

    /// Adds `run` for `camera` on the hot tier, relative to `now_ms`.
    pub(crate) fn add_run(&self, camera: &CameraId, now_ms: i64, run: Run) -> Result<(), Error> {
        self.add_run_on(camera, now_ms, run, Tier::Hot)
    }

    /// Adds `run` for `camera` on `tier`, relative to `now_ms`: the rows and the files are on that tier.
    pub(crate) fn add_run_on(
        &self,
        camera: &CameraId,
        now_ms: i64,
        run: Run,
        tier: Tier,
    ) -> Result<(), Error> {
        let bad = |what: &str| Error::World(format!("a recorded run: {what}"));
        let file = Self::segment_file()?;
        let first = now_ms
            .checked_sub(run.ago_ms)
            .ok_or_else(|| bad("the start overflows"))?;
        for i in 0..run.segments {
            let offset = SEGMENT_MS
                .checked_mul(i64::from(i))
                .ok_or_else(|| bad("the run is too long"))?;
            let start = first
                .checked_add(offset)
                .and_then(|ms| UnixMs::new(ms).ok())
                .ok_or_else(|| bad("a start is outside the recorder's range"))?;
            let id = {
                let mut next = lock(&self.next_id);
                let id = SegmentId::new(*next);
                *next = next.saturating_add(1);
                id
            };
            let bytes = u64::try_from(file.len()).map_err(|_| bad("the file is too large"))?;
            let record = SegmentRecord::new(
                camera.clone(),
                start,
                u64::try_from(SEGMENT_MS).map_err(|_| bad("the duration"))?,
                bytes,
                20,
            );
            self.files.insert(id, tier, &file);
            lock(&self.rows).push(IndexedSegment::new(id, tier, record));
        }
        Ok(())
    }

    /// The listing the real route asks for: the segments of `camera` with `started_at < to && ended_at > from`, ordered
    /// by `(started_at, id)`, `limit` at a time. The cursor is the position of the next row.
    pub(crate) fn list(
        &self,
        camera: &CameraId,
        from: Timestamp,
        to: Timestamp,
        limit: usize,
        cursor: Option<&SegmentCursor>,
    ) -> Result<SegmentPage, SegmentListError> {
        let skip = match cursor {
            None => 0,
            Some(c) => c
                .as_token()
                .parse::<usize>()
                .map_err(|_| SegmentListError::InvalidCursor)?,
        };
        let mut matching: Vec<IndexedSegment> = lock(&self.rows)
            .iter()
            .filter(|s| {
                s.record.camera == *camera
                    && Timestamp::from(s.record.started_at_ms) < to
                    && s.record.ended_at_ms() > from
            })
            .cloned()
            .collect();
        matching.sort_by_key(|s| (s.record.started_at_ms, s.id));
        let page: Vec<IndexedSegment> = matching.iter().skip(skip).take(limit).cloned().collect();
        let taken = skip.saturating_add(page.len());
        let next = (taken < matching.len()).then(|| SegmentCursor::from_token(taken.to_string()));
        Ok(SegmentPage::new(page, next))
    }

    /// Whether the archive volume answers: while it does not, opening a segment of the archive tier is the real route's `503`
    /// (the listing, which reads the index, is not affected).
    pub(crate) fn set_archive_available(&self, available: bool) {
        self.files.set_archive_available(available);
    }

    pub(crate) fn files(&self) -> SharedFiles {
        SharedFiles(Arc::clone(&self.files))
    }
}

/// The world's segment files, shared with the router.
pub(crate) struct SharedFiles(Arc<MemorySegmentFiles>);

impl SegmentFiles for SharedFiles {
    type Handle = MemoryHandle;

    fn open_segment(&self, id: SegmentId) -> Result<OpenedSegment<MemoryHandle>, SegmentOpenError> {
        self.0.open_segment(id)
    }
}

// ---- the request log ----------------------------------------------------------------------------------------------

/// One request the server saw.
#[derive(Debug, Clone)]
struct Logged {
    /// `path?query`.
    target: String,
    /// The request carried an `X-Wardenlens-Csrf` header (its value is never kept).
    csrf: bool,
}

/// The requests the server saw, as `path?query` and whether each carried the CSRF header, in order.
#[derive(Clone, Default)]
pub(crate) struct RequestLog {
    log: Arc<Mutex<Vec<Logged>>>,
    /// Woken by every push, so a test can wait on the log without sleeping.
    pushed: Arc<tokio::sync::Notify>,
}

impl RequestLog {
    pub(crate) fn push(&self, path_and_query: &str, csrf: bool) {
        lock(&self.log).push(Logged {
            target: path_and_query.to_owned(),
            csrf,
        });
        // Every pending wait must re-check: `notify_one` would wake only one of two waits. A waiter enables its `Notified`
        // before counting, so a push between its count and its await is not lost.
        self.pushed.notify_waiters();
    }

    pub(crate) fn all(&self) -> Vec<String> {
        lock(&self.log).iter().map(|r| r.target.clone()).collect()
    }

    /// Every request as `(path?query, carried the CSRF header)`, in order.
    pub(crate) fn all_with_csrf(&self) -> Vec<(String, bool)> {
        lock(&self.log)
            .iter()
            .map(|r| (r.target.clone(), r.csrf))
            .collect()
    }

    /// Resolves once at least `n` requests whose `path?query` starts with `prefix` have been seen.
    pub(crate) async fn wait_for_count(&self, prefix: &str, n: usize) {
        loop {
            let notified = self.pushed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let seen = lock(&self.log)
                .iter()
                .filter(|r| r.target.starts_with(prefix))
                .count();
            if seen >= n {
                return;
            }
            notified.await;
        }
    }

    /// Resolves once at least `n` requests whose path (the part before any `?`) is exactly `path` have been seen.
    pub(crate) async fn wait_for_path_count(&self, path: &str, n: usize) {
        loop {
            let notified = self.pushed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let seen = lock(&self.log)
                .iter()
                .filter(|r| r.target.split('?').next() == Some(path))
                .count();
            if seen >= n {
                return;
            }
            notified.await;
        }
    }
}

/// What one request to the clip route asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipRequest {
    /// The camera id of the path.
    pub camera: String,
    /// `from`, UTC Unix milliseconds.
    pub from_ms: i64,
    /// `to`, UTC Unix milliseconds.
    pub to_ms: i64,
    /// `download=1` was sent.
    pub download: bool,
}

/// Decodes `%XX` escapes; `None` for a bad escape or text that is not UTF-8.
pub(crate) fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        if b == b'%' {
            let hex = text.get(i.checked_add(1)?..i.checked_add(3)?)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i = i.checked_add(3)?;
        } else {
            out.push(b);
            i = i.checked_add(1)?;
        }
    }
    String::from_utf8(out).ok()
}

/// Days from 1970-01-01 to a civil date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> Option<i64> {
    let y = if m <= 2 { y.checked_sub(1)? } else { y };
    let era = y.div_euclid(400);
    let yoe = y.checked_sub(era.checked_mul(400)?)?;
    let mp = m.checked_add(9)?.rem_euclid(12);
    let doy = 153_i64
        .checked_mul(mp)?
        .checked_add(2)?
        .div_euclid(5)
        .checked_add(d)?
        .checked_sub(1)?;
    let doe = yoe
        .checked_mul(365)?
        .checked_add(yoe.div_euclid(4))?
        .checked_sub(yoe.div_euclid(100))?
        .checked_add(doy)?;
    era.checked_mul(146_097)?
        .checked_add(doe)?
        .checked_sub(719_468)
}

/// Reads exactly `YYYY-MM-DDTHH:MM:SS.mmmZ`, the text the page writes, into UTC Unix milliseconds.
pub fn parse_utc_ms(text: &str) -> Option<i64> {
    if text.len() != 24 || !text.is_ascii() {
        return None;
    }
    let b = text.as_bytes();
    let punct = [
        (4, b'-'),
        (7, b'-'),
        (10, b'T'),
        (13, b':'),
        (16, b':'),
        (19, b'.'),
        (23, b'Z'),
    ];
    if punct.iter().any(|&(at, c)| b.get(at) != Some(&c)) {
        return None;
    }
    let num = |from: usize, to: usize| -> Option<i64> {
        let digits = text.get(from..to)?;
        digits
            .bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| digits.parse().ok())?
    };
    let (month, day, hour, minute, second) = (
        num(5, 7)?,
        num(8, 10)?,
        num(11, 13)?,
        num(14, 16)?,
        num(17, 19)?,
    );
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    let days = days_from_civil(num(0, 4)?, month, day)?;
    let secs = days
        .checked_mul(86_400)?
        .checked_add(hour.checked_mul(3600)?)?
        .checked_add(minute.checked_mul(60)?)?
        .checked_add(second)?;
    secs.checked_mul(1000)?.checked_add(num(20, 23)?)
}

impl ClipRequest {
    /// Reads a logged `path?query` of the clip route: `/api/v1/cameras/<id>/clip?from=..&to=..[&download=1]`. `None` for
    /// any other path, an unknown or repeated key, or a time the page would not write.
    #[must_use]
    pub fn parse(path_and_query: &str) -> Option<Self> {
        let (path, query) = path_and_query.split_once('?')?;
        let camera = path
            .strip_prefix("/api/v1/cameras/")?
            .strip_suffix("/clip")?
            .to_owned();
        let (mut from, mut to, mut download) = (None, None, None);
        for pair in query.split('&') {
            let (key, value) = pair.split_once('=')?;
            let slot = match key {
                "from" => &mut from,
                "to" => &mut to,
                "download" => &mut download,
                _ => return None,
            };
            if slot.replace(percent_decode(value)?).is_some() {
                return None;
            }
        }
        Some(Self {
            camera,
            from_ms: parse_utc_ms(&from?)?,
            to_ms: parse_utc_ms(&to?)?,
            download: match download.as_deref() {
                None => false,
                Some("1") => true,
                Some(_) => return None,
            },
        })
    }
}

#[cfg(test)]
#[path = "recordings_tests.rs"]
mod tests;
